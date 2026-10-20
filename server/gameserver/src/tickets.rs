//! Tickets shared with the proxy (server/proxy/src/match-tickets.cjs):
//! `xdr.<purpose>.<appBuildId>.<expiry>.<nonce>.<binding>.<hmac>`. The binding is the
//! SHA-256 of the client's login authentication; the HMAC-SHA256 key is XD_MATCHMAKING_KEY.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, ensure};
use ring::{digest, hmac};

use crate::build::Build;
use crate::wire::{Id, IdTable, Reader, Writer, hex};

const LIFETIME_SECONDS: u64 = 3600;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock").as_secs()
}

/// A verified game-server join.
pub struct Admission {
    key: hmac::Key,
    binding: String,
    build: &'static str,
    /// The proxy assigned this connection to a Practice instance.
    pub practice: bool,
}

/// A native lease: token string, remaining seconds, two flag words.
fn lease(reader: &mut Reader) -> anyhow::Result<String> {
    let token = reader.string(0x8000).context("invalid join grant")?.to_owned();
    ensure!(reader.varint()? > 0, "expired join grant");
    reader.uint().context("invalid join grant flags")?;
    reader.uint().context("invalid join grant flags")?;
    Ok(token)
}

impl Admission {
    fn new(key: &[u8], build: &'static str, authentication: &str) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, key),
            binding: hex::encode(digest::digest(&digest::SHA256, authentication.as_bytes()).as_ref()),
            build,
            practice: false,
        }
    }

    /// The join request starts with the login authentication lease and the server
    /// ticket lease. Practice tickets must verify; any other ticket joins the configured
    /// world, as with the original server-list join.
    pub fn verify(build: &'static Build, join: &[u8], key: &[u8; 32]) -> anyhow::Result<Self> {
        let mut reader = Reader::new(join);
        let authentication = lease(&mut reader)?;
        ensure!(!authentication.is_empty() && authentication.len() <= 1023, "invalid join authentication");
        let ticket = lease(&mut reader)?;
        let mut admission = Self::new(key, &build.app_build_id, &authentication);
        admission.practice = ticket.starts_with("xdr.practice.");
        if admission.practice {
            ensure!(admission.verify_ticket(&ticket, "practice", now()), "invalid practice assignment");
        }
        Ok(admission)
    }

    pub fn issue_matchmaking_token(&self) -> anyhow::Result<MatchmakingToken> {
        let mut nonce = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| anyhow::anyhow!("no secure random source for matchmaking token"))?;
        Ok(MatchmakingToken(self.sign("mm", now() + LIFETIME_SECONDS, &nonce)))
    }

    fn sign(&self, purpose: &str, expiry: u64, nonce: &[u8; 16]) -> String {
        let payload = format!("xdr.{purpose}.{}.{expiry}.{}.{}", self.build, hex::encode(nonce), self.binding);
        let signature = hmac::sign(&self.key, payload.as_bytes());
        format!("{payload}.{}", hex::encode(signature.as_ref()))
    }

    fn verify_ticket(&self, ticket: &str, purpose: &str, time: u64) -> bool {
        let parts: Vec<&str> = ticket.split('.').collect();
        let hex_digits = |text: &str, length: usize| text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit());
        if parts.len() != 7 || parts[0] != "xdr" || parts[1] != purpose || parts[2] != self.build
            || parts[3].len() != 10 || !parts[3].bytes().all(|b| b.is_ascii_digit())
            || !hex_digits(parts[4], 32) || parts[5] != self.binding || !hex_digits(parts[6], 64) {
            return false;
        }
        let Ok(expiry) = parts[3].parse::<u64>() else { return false };
        if expiry <= time || expiry > time + LIFETIME_SECONDS {
            return false;
        }
        let Ok(signature) = hex::decode(parts[6]) else { return false };
        hmac::verify(&self.key, parts[..6].join(".").as_bytes(), &signature).is_ok()
    }
}

/// The token a client presents to the proxy's pvp_match service.
pub struct MatchmakingToken(String);

impl MatchmakingToken {
    #[cfg(test)]
    pub fn fixed(text: &str) -> Self {
        Self(text.to_owned())
    }

    /// Answers the client's (empty) token request; also sent unrequested at bootstrap.
    pub fn event(&self, build: &Build, request: &[u8], ids: &IdTable) -> anyhow::Result<Vec<u8>> {
        ensure!(request.is_empty(), "matchmaking-token request must have an empty body");
        let mut w = Writer::with_ids(ids);
        w.string(&self.0);
        // The native lease adds this duration to its own clock when reading the token.
        w.u64(LIFETIME_SECONDS);
        w.uint(0);
        w.uint(0);
        w.id(Id::NULL);
        Ok(w.into_message(build.events.matchmaking_token))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::wire::Message;

    #[test]
    fn token_event_uses_the_native_lease_for_each_build() {
        let token = MatchmakingToken::fixed("revival-practice-probe");
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        // Independently decoded from the native serializers and accepted by the Season 3 client.
        let expected = b"\x16revival-practice-probe\x90\x1c\0\0\0";
        for (build, delimiter) in [(season3(), 550), (season2(), 546)] {
            let message = Message::parse(&token.event(build, &[], &ids).unwrap()).unwrap();
            assert_eq!(message.opcode, delimiter);
            assert!(!message.control);
            assert_eq!(message.body, expected);
            assert!(token.event(build, &[0], &ids).is_err());
        }
    }

    #[test]
    fn proxy_and_game_server_share_the_ticket_format() {
        let admission = Admission::new(&[0x11; 32], &season3().app_build_id, "test-authentication");
        let ticket = "xdr.mm.main_1963.1791593600.22222222222222222222222222222222.b113f917e82e1132bbeace48ec28ec4ab027dd6444c7e336d3ce0d9e694c4c5c.a0303d7cc954526fbaf161b1e9e3fed5679bdbac7d22ec893a89d09f1f78a200";
        assert_eq!(admission.sign("mm", 1791593600, &[0x22; 16]), ticket);
        assert!(admission.verify_ticket(ticket, "mm", 1791590000));
        assert!(!admission.verify_ticket(ticket, "mm", 1791593600), "expired");
        assert!(!admission.verify_ticket(ticket, "mm", 1791580000), "too far in the future");
    }

    #[test]
    fn tokens_are_distinct_and_bound_to_purpose_build_and_login() {
        let admission = Admission::new(&[0x11; 32], &season3().app_build_id, "test-authentication");
        let first = admission.issue_matchmaking_token().unwrap();
        let second = admission.issue_matchmaking_token().unwrap();
        assert!(admission.verify_ticket(&first.0, "mm", now()));
        assert_ne!(first.0, second.0);
        assert!(!admission.verify_ticket(&first.0, "practice", now()));
        assert!(!Admission::new(&[0x11; 32], &season2().app_build_id, "test-authentication").verify_ticket(&first.0, "mm", now()));
        assert!(!Admission::new(&[0x11; 32], &season3().app_build_id, "other-authentication").verify_ticket(&first.0, "mm", now()));
    }

    fn join(authentication: &str, ticket: &str) -> Vec<u8> {
        let mut w = Writer::default();
        for token in [authentication, ticket] {
            w.string(token);
            w.u64(3600);
            w.uint(0);
            w.uint(0);
        }
        w.into_bytes()
    }

    #[test]
    fn joins_verify_practice_assignments_only() {
        let key = [0x11; 32];
        let plain = Admission::verify(season2(), &join("login", "revival-local-gameserver-ticket"), &key).unwrap();
        assert!(!plain.practice);
        let practice = Admission::new(&key, &season2().app_build_id, "login").sign("practice", now() + 60, &[3; 16]);
        assert!(Admission::verify(season2(), &join("login", &practice), &key).unwrap().practice);
        assert!(Admission::verify(season2(), &join("other-login", &practice), &key).is_err());
        assert!(Admission::verify(season3(), &join("login", &practice), &key).is_err());
        assert!(Admission::verify(season2(), &join("", "ticket"), &key).is_err());
    }
}
