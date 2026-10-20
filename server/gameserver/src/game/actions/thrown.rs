//! Thrown-item input: predicted flight path and impact. Neither request alone
//! authorizes a world object. S2 registries 14/15 correspond to S3 registries 13/14.

use super::{Echo, Field, Recorder};
use crate::build::Season;
use crate::wire::{Id, IdTable, Reader};
use anyhow::ensure;

#[derive(Debug, Clone, PartialEq)]
pub struct ThrowRequest {
    pub item: Id,
    pub object_ids: [Id; 2],
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    pub started_at: i64,
    /// Time of the containing input record; the native projectile clock has another epoch.
    pub input_clock: i64,
    pub fuse_ms: i64,
    pub end: TrajectoryEnd,
    pub variant: u8,
    pub counter: u8,
    pub path_points: usize,
    pub echo: Echo,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrajectoryEnd {
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub normal: [f32; 3],
    pub elapsed_ms: i64,
}

impl ThrowRequest {
    pub fn read(r: &mut Reader, player: Id, input_clock: i64, season: Season) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, season);
        let sequence = f.base(player)?;
        ensure!(f.id()? == player, "throw request targets a different player");
        let item = f.id()?;
        let object_ids = [f.id()?, f.id()?];
        ensure!(object_ids[1] != Id::NULL && object_ids[0] != object_ids[1]
            && object_ids.iter().all(|&id| id == Id::NULL || id != item && id.high != player.high),
            "invalid thrown-item object IDs or reserved server namespace");
        let origin = f.vec3()?;
        let direction = f.vec3()?;
        let started_at = f.long()?;
        let fuse_ms = f.long()?;
        f.long()?;
        let variant = f.byte()?;
        let counter = f.byte()?;
        f.boolean()?;
        let path_points = f.count()? as usize;
        ensure!(path_points != 0, "empty thrown-item trajectory");
        let mut end = None;
        let mut previous_time = 0;
        for _ in 0..path_points {
            let position = f.vec3()?;
            let direction = f.vec3()?;
            let elapsed_ms = f.long()?;
            ensure!(elapsed_ms >= previous_time, "trajectory times are negative or out of order");
            previous_time = elapsed_ms;
            f.float()?;
            if season == Season::Season3 { f.boolean()?; }
            ensure!(f.uint()? <= u64::from(u32::MAX), "trajectory flags exceed 32 bits");
            f.id()?;
            f.id()?;
            f.boolean()?;
            f.boolean()?;
            let normal = f.vec3()?;
            end = Some(TrajectoryEnd { position, direction, normal, elapsed_ms });
        }
        let vectors = match season { Season::Season2 => 2, Season::Season3 => 3 };
        for _ in 0..vectors { f.vec3()?; }
        Ok(Self { item, object_ids, origin, direction, started_at, input_clock, fuse_ms, end: end.expect("nonempty trajectory"), variant, counter, path_points,
            echo: Echo { sequence, fields: f.fields } })
    }

    /// The original handler derives the projectile configuration from this owned weapon.
    pub fn matches_frag(&self, item_type: Id) -> bool {
        item_type == Id { low: 0x5C421F5C5FCDF460, high: 0x0002D876115C6466 }
            && self.object_ids[0] != Id::NULL
            && self.variant == 0
            && (0..=3500).contains(&self.fuse_ms)
    }

    /// Native event 547: remote-agent projectile replication. The local owner skips
    /// 1848140, so this event alone cannot start its grenade's explosion skill.
    pub fn confirmation(&self, ids: &IdTable, season: Season, clock: u64) -> Vec<u8> {
        let mut echo = self.echo.clone().at_clock(clock);
        if season == Season::Season3 { echo.fields.push(Field::Long(0)); }
        echo.fields.push(Field::Bool(false));
        let delimiter = match season { Season::Season2 => 543, Season::Season3 => 547 };
        echo.message_for(delimiter, ids, season)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::{input, world::LOCAL_PLAYER};
    use crate::wire::Message;

    #[test]
    fn throw_confirmation_matches_the_full_original_event_encoder() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let request = input::decode_season3_batch(&frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&request.echo.ids());
        assert_eq!(request.confirmation(&ids, Season::Season3, 0), fixture!("season3-frag-throw-confirmation"));
    }

    #[test]
    fn season2_throw_preserves_its_clock_and_matches_the_original_confirmation() {
        let frame = Message::parse(&fixture!("season2-barrier-throw-input")).unwrap();
        let batch = input::decode_season2(&frame.body, LOCAL_PLAYER).unwrap();
        let request = &batch.throws[0];
        assert_eq!((request.input_clock, request.started_at, request.fuse_ms), (1988, 10_000, -1));
        assert_eq!((request.variant, request.counter, request.path_points), (0, 1, 2));
        assert_eq!(request.end.position, [3., 2., 4.]);
        assert_eq!(request.end.elapsed_ms, 100);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&request.echo.ids());
        assert_eq!(request.confirmation(&ids, Season::Season2, 900), fixture!("season2-barrier-throw-confirmation"));
        for end in 0..frame.body.len() {
            assert!(input::decode_season2(&frame.body[..end], LOCAL_PLAYER).is_err());
        }
        let frame = Message::parse(&fixture!("season2-barrier-impact-input")).unwrap();
        let impact = input::decode_season2(&frame.body, LOCAL_PLAYER).unwrap().impacts.remove(0);
        assert_eq!(impact.object, request.object_ids[1]);
        assert_eq!(impact.position, request.end.position);
        assert_eq!((impact.started_at, impact.impact_at), (10_000, 10_100));
        for end in 0..frame.body.len() {
            assert!(input::decode_season2(&frame.body[..end], LOCAL_PLAYER).is_err());
        }
    }

    #[test]
    fn a_barrier_trajectory_decodes_but_does_not_authorize_a_frag() {
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let request = input::decode_season3_batch(&frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert_eq!((request.fuse_ms, request.counter, request.path_points), (-1, 1, 2));
        assert_eq!(request.object_ids[0], Id::NULL);
        assert!(!request.matches_frag(Id { low: 0x5C421F5C5FCDF460, high: 0x0002D876115C6466 }));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&request.echo.ids());
        assert_eq!(Message::parse(&request.confirmation(&ids, Season::Season3, 0)).unwrap().body, fixture!("season3-barrier-throw-confirmation"));
    }

    #[test]
    fn client_objects_cannot_claim_the_server_instance_namespace() {
        use crate::wire::Writer;
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let request = input::decode_season3_batch(&frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut original = Writer::default();
        original.raw_id(request.object_ids[0]);
        let original = original.into_bytes();
        let at = frame.body.windows(original.len()).position(|bytes| bytes == original).unwrap();
        let mut forged = Writer::default();
        forged.raw_id(Id { low: 0x300, high: LOCAL_PLAYER.high });
        let mut body = frame.body;
        body.splice(at..at + original.len(), forged.into_bytes());
        assert!(input::decode_season3_batch(&body, LOCAL_PLAYER, None).is_err());
    }

    #[test]
    fn rejects_a_negative_trajectory_point_time() {
        use crate::wire::Writer;
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let request = input::decode_season3_batch(&frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut marker = Writer::default();
        for value in request.end.position.into_iter().chain(request.end.direction) { marker.float(value); }
        let marker = marker.into_bytes();
        let at = frame.body.windows(marker.len()).position(|bytes| bytes == marker).unwrap() + marker.len();
        let mut body = frame.body;
        body[at] |= 1; // Negative sign in the captured ZigZag timestamp.
        assert!(input::decode_season3_batch(&body, LOCAL_PLAYER, None).is_err());
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImpactRequest {
    pub object: Id,
    pub other: Id,
    pub position: [f32; 3],
    pub started_at: i64,
    pub impact_at: i64,
    pub echo: Echo,
}

impl ImpactRequest {
    pub fn read(r: &mut Reader, player: Id, season: Season) -> anyhow::Result<Self> {
        let mut f = Recorder::new(r, season);
        let sequence = f.base(player)?;
        if season == Season::Season3 {
            ensure!(f.id()? == player, "impact request targets a different player");
        }
        let object = f.id()?;
        let other = f.id()?;
        if season == Season::Season2 { f.id()?; }
        let position = f.vec3()?;
        let vectors = match season { Season::Season2 => 2, Season::Season3 => 3 };
        for _ in 0..vectors { f.vec3()?; }
        let started_at = f.long()?;
        let impact_at = f.long()?;
        f.byte()?;
        for _ in 0..4 { f.boolean()?; }
        f.byte()?;
        Ok(Self { object, other, position, started_at, impact_at, echo: Echo { sequence, fields: f.fields } })
    }
}
