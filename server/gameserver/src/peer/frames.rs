//! Datagrams between players' PCs and to the server's relay (server/proxy/src/p2p/frames.cjs):
//! `probe` 0x21 path(8) kind(1) role(1) transaction(8) mac(16), `data` 0x22 path(8) payload,
//! `bind` 0x23 path(8) role(1) counter(8) mac(16) and the relay's answer `bound` 0x24 path(8) role(1).
//! The MAC is the first 16 bytes of HMAC-SHA256 over everything before it, keyed per path.

use ring::hmac;

pub const PROBE: u8 = 0x21;
pub const DATA: u8 = 0x22;
pub const BIND: u8 = 0x23;
pub const BOUND: u8 = 0x24;
pub const HEADER: usize = 9;
const MAC: usize = 16;
const SIGNED_PROBE: usize = HEADER + 10;

pub type PathId = [u8; 8];

/// Which end of a path a PC is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host = 0,
    Member = 1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Ping = 1,
    Pong = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub kind: Kind,
    pub role: Role,
    pub transaction: u64,
}

pub struct PathKey(hmac::Key);

impl PathKey {
    pub fn new(key: &[u8; 32]) -> Self { Self(hmac::Key::new(hmac::HMAC_SHA256, key)) }

    fn sign(&self, mut frame: Vec<u8>) -> Vec<u8> {
        let tag = hmac::sign(&self.0, &frame);
        frame.extend_from_slice(&tag.as_ref()[..MAC]);
        frame
    }

    fn signed(&self, frame: &[u8], length: usize) -> bool {
        // The comparison need not be constant-time against a guess per packet on a 128-bit tag, but it is cheap.
        frame.len() == length + MAC && hmac::sign(&self.0, &frame[..length]).as_ref()[..MAC].iter()
            .zip(&frame[length..]).fold(0, |difference, (a, b)| difference | (a ^ b)) == 0
    }

    pub fn probe(&self, path: &PathId, probe: Probe) -> Vec<u8> {
        let mut frame = header(PROBE, path, SIGNED_PROBE + MAC);
        frame.extend_from_slice(&[probe.kind as u8, probe.role as u8]);
        frame.extend_from_slice(&probe.transaction.to_be_bytes());
        self.sign(frame)
    }

    pub fn read_probe(&self, frame: &[u8]) -> Option<Probe> {
        if frame.first() != Some(&PROBE) || !self.signed(frame, SIGNED_PROBE) { return None; }
        let kind = match frame[HEADER] { 1 => Kind::Ping, 2 => Kind::Pong, _ => return None };
        let role = match frame[HEADER + 1] { 0 => Role::Host, 1 => Role::Member, _ => return None };
        let transaction = u64::from_be_bytes(frame[HEADER + 2..SIGNED_PROBE].try_into().ok()?);
        Some(Probe { kind, role, transaction })
    }

    pub fn bind(&self, path: &PathId, role: Role, counter: u64) -> Vec<u8> {
        let mut frame = header(BIND, path, HEADER + 9 + MAC);
        frame.push(role as u8);
        frame.extend_from_slice(&counter.to_be_bytes());
        self.sign(frame)
    }
}

fn header(kind: u8, path: &PathId, capacity: usize) -> Vec<u8> {
    let mut frame = Vec::with_capacity(capacity);
    frame.push(kind);
    frame.extend_from_slice(path);
    frame
}

/// Game traffic or, through the relay, a probe.
pub fn data(path: &PathId, payload: &[u8]) -> Vec<u8> {
    let mut frame = header(DATA, path, HEADER + payload.len());
    frame.extend_from_slice(payload);
    frame
}

/// A frame's kind and path; None for STUN messages and anything else.
pub fn path_of(frame: &[u8]) -> Option<(u8, PathId)> {
    let kind = *frame.first()?;
    (matches!(kind, PROBE | DATA | BOUND) && frame.len() >= HEADER).then(|| (kind, frame[1..HEADER].try_into().expect("8 bytes")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::hex;

    #[test]
    fn probes_are_signed_per_path() {
        let key = PathKey::new(&[7; 32]);
        let probe = Probe { kind: Kind::Ping, role: Role::Member, transaction: 0x0102_0304_0506_0708 };
        let frame = key.probe(&[1; 8], probe);
        assert_eq!(path_of(&frame), Some((PROBE, [1; 8])));
        assert_eq!(key.read_probe(&frame), Some(probe));
        assert_eq!(PathKey::new(&[8; 32]).read_probe(&frame), None);
        for index in 0..frame.len() {
            let mut changed = frame.clone();
            changed[index] ^= 1;
            assert_eq!(key.read_probe(&changed), None, "byte {index}");
        }
        assert_eq!(key.read_probe(&frame[..frame.len() - 1]), None);
    }

    /// The same frame as proxy/test/p2p.test.cjs builds.
    #[test]
    fn the_relay_shares_the_bind_format() {
        let frame = PathKey::new(&[0x22; 32]).bind(&[0x11; 8], Role::Member, 5);
        assert_eq!(hex::encode(&frame[..18]), "231111111111111111010000000000000005");
        let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, &[0x22; 32]), &frame[..18]);
        assert_eq!(frame[18..], tag.as_ref()[..16]);
    }

    #[test]
    fn data_keeps_its_payload_behind_the_path() {
        let frame = data(&[3; 8], b"quic");
        assert_eq!(path_of(&frame), Some((DATA, [3; 8])));
        assert_eq!(&frame[HEADER..], b"quic");
        assert_eq!(path_of(&[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42, 0, 0]), None, "STUN");
        assert_eq!(path_of(&[]), None);
    }
}
