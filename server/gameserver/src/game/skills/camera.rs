//! `ValidateCameraInfo` (Stolas' deploy graph, node 32600): the owner's client sends its camera transform and
//! waits for the server's answer before the graph spawns the drone and starts the HUD duration (S3 event 378).
//!
//! The layout follows the other validate delegates (event 390): the node header, a packed byte with the header
//! flag (bit 0, false) and the result (bit 1), then the camera's 4x4 matrix, row-major with the position in the
//! last row. The answer repeats the request with the result set.

use anyhow::ensure;

use crate::wire::{Id, IdTable, Reader, Writer};

#[derive(Debug, Clone, PartialEq)]
pub struct CameraInfo {
    pub instance: Id,
    pub node: i32,
    pub transform: [f32; 16],
}

impl CameraInfo {
    pub fn parse(body: &[u8], player: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.int()? == 1, "unsupported validation actor count");
        ensure!(r.raw_id()? == player, "camera validation names a different player");
        let instance = r.raw_id()?;
        let node = r.int()?;
        ensure!(!r.boolean()? && !r.boolean()?, "unsupported validation flags");
        let mut transform = [0.; 16];
        for value in &mut transform { *value = r.f32()?; }
        ensure!(transform.iter().all(|value| value.is_finite()), "non-finite camera transform");
        r.finish()?;
        Ok(Self { instance, node, transform })
    }

    pub fn position(&self) -> [f32; 3] { [self.transform[12], self.transform[13], self.transform[14]] }

    /// The instance must be announced to the client first.
    pub fn reply(&self, event: u16, actor: Id, valid: bool, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(1);
        w.id(actor);
        w.id(self.instance);
        w.int(self.node);
        w.boolean(false);
        w.boolean(valid);
        for value in self.transform { w.float(value); }
        w.into_message(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn the_captured_stolas_request_carries_the_camera_matrix() {
        let message = Message::parse(&fixture!("season3-stolas-camera-input")).unwrap();
        assert_eq!(Some(message.opcode), crate::build::season3().events.validate_camera);
        let info = CameraInfo::parse(&message.body, LOCAL_PLAYER).unwrap();
        assert_eq!((info.instance, info.node), (Id { low: 0x135, high: 0x1_0000_0000 }, 32600));
        assert_eq!(info.position(), [-1836.3844, -4.94086, 746.8435]);
        for end in 0..message.body.len() { assert!(CameraInfo::parse(&message.body[..end], LOCAL_PLAYER).is_err()); }
        assert!(CameraInfo::parse(&message.body, Id { low: 2, ..LOCAL_PLAYER }).is_err());
    }

    #[test]
    fn the_answer_repeats_the_request_with_the_result() {
        let message = Message::parse(&fixture!("season3-stolas-camera-input")).unwrap();
        let info = CameraInfo::parse(&message.body, LOCAL_PLAYER).unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, info.instance]);
        let reply = Message::parse(&info.reply(378, LOCAL_PLAYER, true, &ids)).unwrap();
        let mut r = Reader::new(&reply.body);
        assert_eq!(r.int().unwrap(), 1);
        assert_eq!(r.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
        assert_eq!(r.uint().unwrap(), ids.index(info.instance).unwrap());
        assert_eq!(r.int().unwrap(), 32600);
        assert!(!r.boolean().unwrap() && r.boolean().unwrap());
        for value in info.transform { assert_eq!(r.f32().unwrap(), value); }
        r.finish().unwrap();
    }
}
