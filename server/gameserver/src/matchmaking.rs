use anyhow::ensure;
use ring::{digest, hmac};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::build::Build;
use crate::eventlog::hex;
use crate::protocol;
use crate::serializer::{Id, IdTable, Writer};

pub struct SessionToken(String);

pub struct Context {
    key: hmac::Key,
    binding: String,
    build: &'static str,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock").as_secs()
}

pub fn configured_key() -> anyhow::Result<[u8; 32]> {
    let text = std::env::var("XD_MATCHMAKING_KEY")
        .map_err(|_| anyhow::anyhow!("missing internal matchmaking key; start the server BAT"))?;
    ensure!(text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()), "invalid internal matchmaking key");
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)?;
    }
    Ok(key)
}

fn lease(reader: &mut protocol::Reader) -> anyhow::Result<String> {
    let length = usize::try_from(reader.varint()?)?;
    ensure!(length <= 0x8000, "join grant length exceeds the native limit");
    let token = std::str::from_utf8(reader.bytes(length)?)?.to_owned();
    ensure!(reader.varint()? > 0, "expired join grant");
    ensure!(reader.varint()? <= u32::MAX as u64 && reader.varint()? <= u32::MAX as u64, "invalid join grant flags");
    Ok(token)
}

impl Context {
    fn new(key: &[u8], build: &'static str, authentication: &str) -> Self {
        Self { key: hmac::Key::new(hmac::HMAC_SHA256, key),
            binding: hex(digest::digest(&digest::SHA256, authentication.as_bytes()).as_ref()), build }
    }

    pub fn for_join(build: &'static Build, body: &[u8]) -> anyhow::Result<(Self, bool)> {
        let mut reader = protocol::Reader::new(body);
        let authentication = lease(&mut reader)?;
        ensure!(!authentication.is_empty() && authentication.len() <= 1023, "invalid join authentication");
        let ticket = lease(&mut reader)?;
        let context = Self::new(&configured_key()?, build.app_build_id, &authentication);
        let practice = ticket.starts_with("xdr.practice.");
        if practice {
            ensure!(context.verify(&ticket, "practice", now()), "invalid practice assignment");
        }
        Ok((context, practice))
    }

    fn sign(&self, purpose: &str, expiry: u64, nonce: &[u8; 16]) -> String {
        let payload = format!("xdr.{purpose}.{}.{expiry}.{}.{}", self.build, hex(nonce), self.binding);
        let signature = hmac::sign(&self.key, payload.as_bytes());
        format!("{payload}.{}", hex(signature.as_ref()))
    }

    fn verify(&self, ticket: &str, purpose: &str, time: u64) -> bool {
        let parts: Vec<&str> = ticket.split('.').collect();
        if parts.len() != 7 || parts[0] != "xdr" || parts[1] != purpose || parts[2] != self.build
            || parts[3].len() != 10 || !parts[3].bytes().all(|b| b.is_ascii_digit())
            || parts[4].len() != 32 || parts[5] != self.binding || parts[6].len() != 64
            || !parts[4].bytes().chain(parts[6].bytes()).all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let Ok(expiry) = parts[3].parse::<u64>() else { return false };
        if expiry <= time || expiry > time + 3600 { return false }
        let mut signature = [0u8; 32];
        for (i, byte) in signature.iter_mut().enumerate() {
            let Ok(value) = u8::from_str_radix(&parts[6][i * 2..i * 2 + 2], 16) else { return false };
            *byte = value;
        }
        hmac::verify(&self.key, parts[..6].join(".").as_bytes(), &signature).is_ok()
    }

    pub fn issue(&self) -> anyhow::Result<SessionToken> {
        let mut nonce = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| anyhow::anyhow!("no secure random source for matchmaking token"))?;
        Ok(SessionToken(self.sign("mm", now() + 3600, &nonce)))
    }
}

impl SessionToken {
    #[cfg(test)]
    pub fn fixed(text: &str) -> Self { Self(text.to_owned()) }

    pub fn response(&self, build: &Build, request: &[u8], ids: &IdTable) -> anyhow::Result<Vec<u8>> {
        ensure!(request.is_empty(), "matchmaking-token request must have an empty body");
        let mut writer = Writer::with_ids(ids);
        writer.string(&self.0);
        // The native lease adds this duration to its own clock when reading the token.
        writer.u64(3600);
        writer.uint(0);
        writer.uint(0);
        writer.id(Id::NULL);
        Ok(protocol::message(build.events.matchmaking_token, &writer.into_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{BETA, SEASON_2};
    use crate::protocol::Reader;

    #[test]
    fn native_token_lease_is_framed_for_each_build() {
        let token = SessionToken("revival-practice-probe".to_owned());
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        // Independently decoded from the native serializers and accepted by the beta client.
        let expected = b"\x16revival-practice-probe\x90\x1c\0\0\0";
        for (build, delimiter) in [(&BETA, 550), (&SEASON_2, 546)] {
            let message = protocol::parse_message(&token.response(build, &[], &ids).unwrap()).unwrap();
            assert_eq!(message.opcode, delimiter);
            assert!(!message.control);
            assert_eq!(message.body, expected);
            let mut reader = Reader::new(&message.body);
            let length = reader.varint().unwrap() as usize;
            assert_eq!(reader.bytes(length).unwrap(), b"revival-practice-probe");
            assert_eq!(reader.varint().unwrap(), 3600);
            assert_eq!(reader.varint().unwrap(), 0);
            assert_eq!(reader.varint().unwrap(), 0);
            assert_eq!(reader.varint().unwrap(), 0);
            reader.finish().unwrap();
            assert!(token.response(build, &[0], &ids).is_err());
        }
    }

    #[test]
    fn proxy_and_game_server_share_the_ticket_format() {
        let context = Context::new(&[0x11; 32], BETA.app_build_id, "test-authentication");
        let ticket = "xdr.mm.main_1963.1791593600.22222222222222222222222222222222.b113f917e82e1132bbeace48ec28ec4ab027dd6444c7e336d3ce0d9e694c4c5c.a0303d7cc954526fbaf161b1e9e3fed5679bdbac7d22ec893a89d09f1f78a200";
        assert_eq!(context.sign("mm", 1791593600, &[0x22; 16]), ticket);
        assert!(context.verify(ticket, "mm", 1791590000));
    }

    #[test]
    fn connections_get_distinct_nonempty_tokens() {
        let context = Context::new(&[0x11; 32], BETA.app_build_id, "test-authentication");
        let first = context.issue().unwrap();
        let second = context.issue().unwrap();
        assert!(context.verify(&first.0, "mm", now()));
        assert_ne!(first.0, second.0);
        assert!(!context.verify(&first.0, "practice", now()));
        assert!(!Context::new(&[0x11; 32], SEASON_2.app_build_id, "test-authentication").verify(&first.0, "mm", now()));
        assert!(!Context::new(&[0x11; 32], BETA.app_build_id, "other-authentication").verify(&first.0, "mm", now()));
    }
}
