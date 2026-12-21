//! The part of STUN (RFC 8489) that tells a PC its public address.

use std::net::{Ipv4Addr, SocketAddr};

const COOKIE: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
pub type Transaction = [u8; 12];

pub fn request(transaction: &Transaction) -> [u8; 20] {
    let mut message = [0; 20];
    message[1] = 1;
    message[4..8].copy_from_slice(&COOKIE);
    message[8..].copy_from_slice(transaction);
    message
}

/// A binding answer's transaction and the public IPv4 address it names.
pub fn answer(message: &[u8]) -> Option<(Transaction, SocketAddr)> {
    if message.len() < 20 || message[..2] != [1, 1] || message[4..8] != COOKIE { return None; }
    let length = usize::from(u16::from_be_bytes([message[2], message[3]]));
    let mut attributes = message[20..].get(..length)?;
    let mut plain = None;
    while attributes.len() >= 4 {
        let kind = u16::from_be_bytes([attributes[0], attributes[1]]);
        let length = usize::from(u16::from_be_bytes([attributes[2], attributes[3]]));
        let value = attributes[4..].get(..length)?;
        if let (0x0001 | 0x0020, [_, 1, port_high, port_low, octets @ ..]) = (kind, value)
            && let Ok(mut octets) = <[u8; 4]>::try_from(octets) {
            let mut port = [*port_high, *port_low];
            if kind == 0x0020 {
                for (byte, mask) in port.iter_mut().zip(COOKIE) { *byte ^= mask; }
                for (byte, mask) in octets.iter_mut().zip(COOKIE) { *byte ^= mask; }
            }
            let address = SocketAddr::from((Ipv4Addr::from(octets), u16::from_be_bytes(port)));
            if kind == 0x0020 { return Some((message[8..20].try_into().ok()?, address)); }
            plain = Some(address);
        }
        attributes = attributes.get(4 + length.next_multiple_of(4)..).unwrap_or(&[]);
    }
    Some((message[8..20].try_into().ok()?, plain?))
}

/// What kind of router stands between this PC and the internet, as the server ranks hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nat {
    /// No translation: the public address is this PC's own.
    Open,
    /// One public port for every destination, so other players can be told where to send.
    Cone,
    /// A different public port per destination.
    Symmetric,
    /// Only one server answered.
    Unknown,
    /// No UDP at all.
    Blocked,
}

impl Nat {
    pub fn name(self) -> &'static str {
        match self {
            Nat::Open => "open",
            Nat::Cone => "cone",
            Nat::Symmetric => "symmetric",
            Nat::Unknown => "unknown",
            Nat::Blocked => "blocked",
        }
    }

    /// `seen` holds the address each server saw; servers behind one tunnel may disagree about the IP, not the port.
    pub fn classify(seen: &[SocketAddr], local: &[SocketAddr]) -> Self {
        let Some(first) = seen.first() else { return Nat::Blocked };
        if seen.iter().any(|address| address.port() != first.port()) { return Nat::Symmetric; }
        if seen.iter().any(|address| local.contains(address)) { return Nat::Open; }
        if seen.len() > 1 { Nat::Cone } else { Nat::Unknown }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::hex;

    #[test]
    fn requests_and_answers_follow_the_rfc() {
        let transaction = *b"\xb7\xe7\xa7\x01\xbc\x34\xd6\x86\xfa\x87\xdf\xae";
        assert_eq!(hex::encode(&request(&transaction)), "000100002112a442b7e7a701bc34d686fa87dfae");
        // RFC 5769 section 2.2, the sample IPv4 response.
        let sample = hex::decode(concat!("0101003c2112a442b7e7a701bc34d686fa87dfae8022000b7465737420766563746f7220",
            "002000080001a147e112a643000800142b91f599fd9e90c38c7489f92af9ba53f06be7d780280004c07d4c96")).unwrap();
        assert_eq!(answer(&sample), Some((transaction, "192.0.2.1:32853".parse().unwrap())));
        // An old server's MAPPED-ADDRESS.
        let plain = hex::decode("0101000c2112a442b7e7a701bc34d686fa87dfae00010008000180557f000001").unwrap();
        assert_eq!(answer(&plain), Some((transaction, "127.0.0.1:32853".parse().unwrap())));
        assert_eq!(answer(&sample[..40]), None);
        assert_eq!(answer(&request(&transaction)), None);
    }

    #[test]
    fn routers_are_told_apart_by_the_ports_they_show() {
        let address = |text: &str| text.parse::<SocketAddr>().unwrap();
        let local = [address("192.168.1.4:5000")];
        for (seen, nat) in [(vec![], Nat::Blocked), (vec!["203.0.113.5:5000"], Nat::Unknown),
            (vec!["203.0.113.5:5000", "203.0.113.5:5000"], Nat::Cone), (vec!["203.0.113.5:5000", "203.0.113.5:5001"], Nat::Symmetric),
            (vec!["192.168.1.4:5000", "192.168.1.4:5000"], Nat::Open), (vec!["10.0.0.1:5000", "10.0.0.1:5000", "203.0.113.5:5000"], Nat::Cone)] {
            let seen: Vec<_> = seen.into_iter().map(address).collect();
            assert_eq!(Nat::classify(&seen, &local), nat, "{seen:?}");
        }
    }
}
