//! Tickets shared with the proxy (server/proxy/src/tickets.cjs):
//! `xdr.<purpose>.<appBuildId>.<expiry>.<nonce>.<binding>.<profile>.<name>.<hmac>`. The binding is
//! the SHA-256 of the client's login authentication; profile and name (hex UTF-8) identify the
//! player the proxy verified and stay empty in matchmaking tokens; the HMAC-SHA256 key is
//! XD_MATCHMAKING_KEY.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, ensure};
use ring::{digest, hmac};

use crate::build::Build;
use crate::wire::{Id, IdTable, Reader, Writer, hex};

const LIFETIME_SECONDS: u64 = 3600;
/// Player names are at most 64 UTF-8 bytes (server/backend/src/auth/service.js).
const MAX_NAME_BYTES: usize = 64;

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("system clock").as_secs()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub profile: String,
    pub name: String,
}

pub struct Admission {
    key: hmac::Key,
    binding: String,
    build: &'static str,
    authentication: String,
    /// The proxy assigned this connection to a Practice instance.
    pub practice: bool,
    /// The match instance named inside the signed ticket, independently checked against the proxy.
    pub match_id: Option<Id>,
    pub player: Player,
}

/// A native lease: token string, remaining seconds, two flag words.
fn lease(reader: &mut Reader) -> anyhow::Result<String> {
    let token = reader.string(0x8000).context("invalid join grant")?.to_owned();
    ensure!(reader.varint()? > 0, "expired join grant");
    reader.uint().context("invalid join grant flags")?;
    reader.uint().context("invalid join grant flags")?;
    Ok(token)
}

/// A ticket's purpose and player after its signature verified.
struct Verified<'a> {
    purpose: &'a str,
    player: Option<Player>,
}

pub fn profile_id(text: &str) -> bool {
    text.is_empty() || (text.len() == 36 && text.bytes().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
    }))
}

impl Admission {
    #[cfg(test)]
    pub fn new(key: &[u8], build: &'static str, authentication: &str) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, key),
            binding: hex::encode(digest::digest(&digest::SHA256, authentication.as_bytes()).as_ref()),
            build,
            authentication: authentication.to_owned(),
            practice: false,
            match_id: None,
            player: Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "Test player".into() },
        }
    }

    /// A server bot's identity. Its tokens are signed with a key of its own that no proxy accepts.
    pub fn bot(build: &'static str, player: Player) -> Self {
        use ring::rand::SecureRandom;
        let mut key = [0; 32];
        ring::rand::SystemRandom::new().fill(&mut key).expect("the system random source");
        Self { key: hmac::Key::new(hmac::HMAC_SHA256, &key), binding: String::new(), build, authentication: String::new(),
            practice: false, match_id: None, player }
    }

    pub fn authentication(&self) -> &str { &self.authentication }

    /// Both leases are required; only a signed menu or Practice grant can enter a world.
    pub fn verify(build: &'static Build, join: &[u8], key: &[u8; 32]) -> anyhow::Result<Self> {
        let mut reader = Reader::new(join);
        let authentication = lease(&mut reader)?;
        ensure!(!authentication.is_empty() && authentication.len() <= 1023 && authentication.bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')), "invalid join authentication");
        let ticket = lease(&mut reader)?;
        let key = hmac::Key::new(hmac::HMAC_SHA256, key);
        let binding = hex::encode(digest::digest(&digest::SHA256, authentication.as_bytes()).as_ref());
        let verified = Self::check_ticket(&key, &build.app_build_id, &binding, &ticket, now()).context("invalid join ticket")?;
        let match_id = match verified.purpose.strip_prefix("match-") {
            Some(id) => {
                ensure!(id.len() == 36 && profile_id(id), "invalid signed match ID");
                let id = Id::from_guid(&id.replace('-', ""))?;
                ensure!(id != Id::NULL, "empty signed match ID");
                Some(id)
            }
            None => {
                ensure!(matches!(verified.purpose, "menu" | "practice"), "a {} ticket cannot join", verified.purpose);
                None
            }
        };
        let player = verified.player.context("the join ticket has no player")?;
        ensure!(!player.name.is_empty() && !player.name.chars().any(char::is_control), "invalid join player name");
        Ok(Self { key, binding, build: &build.app_build_id, authentication, practice: verified.purpose == "practice", match_id, player })
    }

    pub fn issue_matchmaking_token(&self) -> anyhow::Result<MatchmakingToken> {
        let mut nonce = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut nonce)
            .map_err(|_| anyhow::anyhow!("no secure random source for matchmaking token"))?;
        Ok(MatchmakingToken(self.sign("mm", now() + LIFETIME_SECONDS, &nonce)))
    }

    /// Signs a ticket without a player: the game server issues only matchmaking tokens.
    fn sign(&self, purpose: &str, expiry: u64, nonce: &[u8; 16]) -> String {
        let payload = format!("xdr.{purpose}.{}.{expiry}.{}.{}..", self.build, hex::encode(nonce), self.binding);
        let signature = hmac::sign(&self.key, payload.as_bytes());
        format!("{payload}.{}", hex::encode(signature.as_ref()))
    }

    #[cfg(test)]
    fn verify_ticket<'a>(&self, ticket: &'a str, time: u64) -> Option<Verified<'a>> {
        Self::check_ticket(&self.key, self.build, &self.binding, ticket, time)
    }

    fn check_ticket<'a>(key: &hmac::Key, build: &str, binding: &str, ticket: &'a str, time: u64) -> Option<Verified<'a>> {
        let parts: Vec<&str> = ticket.split('.').collect();
        let hex_digits = |text: &str, length: usize| text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit());
        if parts.len() != 9 || parts[0] != "xdr" || parts[2] != build
            || parts[3].len() != 10 || !parts[3].bytes().all(|b| b.is_ascii_digit())
            || !hex_digits(parts[4], 32) || parts[5] != binding || !profile_id(parts[6])
            || parts[7].len() > 2 * MAX_NAME_BYTES || !hex_digits(parts[7], parts[7].len()) || !hex_digits(parts[8], 64) {
            return None;
        }
        let expiry = parts[3].parse::<u64>().ok()?;
        if expiry <= time || expiry > time + LIFETIME_SECONDS {
            return None;
        }
        let signature = hex::decode(parts[8]).ok()?;
        hmac::verify(key, parts[..8].join(".").as_bytes(), &signature).ok()?;
        let name = String::from_utf8(hex::decode(parts[7]).ok()?).ok()?;
        let player = (!parts[6].is_empty()).then(|| Player { profile: parts[6].to_owned(), name });
        Some(Verified { purpose: parts[1], player })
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
        let ticket = "xdr.mm.main_1963.1791593600.22222222222222222222222222222222.b113f917e82e1132bbeace48ec28ec4ab027dd6444c7e336d3ce0d9e694c4c5c...0514e0256967f8f04d73b423d8b7ff6ba5d85e59c8441d0ea63e0edd18621c02";
        assert_eq!(admission.sign("mm", 1791593600, &[0x22; 16]), ticket);
        let verified = admission.verify_ticket(ticket, 1791590000).unwrap();
        assert_eq!((verified.purpose, verified.player), ("mm", None));
        assert!(admission.verify_ticket(ticket, 1791593600).is_none(), "expired");
        assert!(admission.verify_ticket(ticket, 1791580000).is_none(), "too far in the future");
        // Issued by the proxy's issueTicket for a player named "Älpha".
        let menu = "xdr.menu.s02_65.1791593600.33333333333333333333333333333333.b113f917e82e1132bbeace48ec28ec4ab027dd6444c7e336d3ce0d9e694c4c5c.0f8e5c1a-2b3c-4d5e-8f90-123456789abc.c3846c706861.2c03adc09d3f6e85fbfb1b28a71d9b5f213f8eb9ee33e0a3bd8bfd9dc616de69";
        let season2_admission = Admission::new(&[0x11; 32], &season2().app_build_id, "test-authentication");
        let verified = season2_admission.verify_ticket(menu, 1791590000).unwrap();
        assert_eq!(verified.purpose, "menu");
        assert_eq!(verified.player, Some(Player { profile: "0f8e5c1a-2b3c-4d5e-8f90-123456789abc".into(), name: "Älpha".into() }));
        let renamed = menu.replace(".c3846c706861.", ".416c706861.");
        assert!(season2_admission.verify_ticket(&renamed, 1791590000).is_none(), "the name is signed");
    }

    #[test]
    fn tokens_are_distinct_and_bound_to_purpose_build_and_login() {
        let admission = Admission::new(&[0x11; 32], &season3().app_build_id, "test-authentication");
        let first = admission.issue_matchmaking_token().unwrap();
        let second = admission.issue_matchmaking_token().unwrap();
        assert_eq!(admission.verify_ticket(&first.0, now()).unwrap().purpose, "mm");
        assert_ne!(first.0, second.0);
        assert!(Admission::new(&[0x11; 32], &season2().app_build_id, "test-authentication").verify_ticket(&first.0, now()).is_none());
        assert!(Admission::new(&[0x11; 32], &season3().app_build_id, "other-authentication").verify_ticket(&first.0, now()).is_none());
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

    /// A proxy ticket as tickets.cjs issues it.
    fn proxy_ticket(purpose: &str, build: &'static Build, authentication: &str, player: &Player) -> String {
        let issuer = Admission::new(&[0x11; 32], &build.app_build_id, authentication);
        let payload = format!("xdr.{purpose}.{}.{}.{}.{}.{}.{}", build.app_build_id, now() + 60, "03".repeat(16), issuer.binding,
            player.profile, hex::encode(player.name.as_bytes()));
        format!("{payload}.{}", hex::encode(hmac::sign(&issuer.key, payload.as_bytes()).as_ref()))
    }

    #[test]
    fn match_joins_verify_the_signed_instance_and_reject_malformed_destinations() {
        let player = Player { profile: "12345678-1234-5678-9012-345678901299".into(), name: "Player".into() };
        for build in [season2(), season3()] {
            let purpose = "match-00000000-0000-0000-0000-000000000001";
            let ticket = proxy_ticket(purpose, build, "login", &player);
            let admitted = Admission::verify(build, &join("login", &ticket), &[0x11; 32]).unwrap();
            assert_eq!(admitted.match_id, Some(Id { low: 0, high: 1 }));
            assert!(!admitted.practice);
            assert!(Admission::verify(build, &join("login", &ticket.replace("000000000001", "000000000002")), &[0x11; 32]).is_err());
            for purpose in ["match-bad", "match-00000000-0000-0000-0000-000000000000", "mm", "match"] {
                let ticket = proxy_ticket(purpose, build, "login", &player);
                assert!(Admission::verify(build, &join("login", &ticket), &[0x11; 32]).is_err());
            }
        }
    }

    #[test]
    fn joins_verify_proxy_tickets_and_take_their_player() {
        let key = [0x11; 32];
        for ticket in ["", "revival-local-gameserver-ticket", "not-a-ticket"] {
            assert!(Admission::verify(season2(), &join("login", ticket), &key).is_err(), "unsigned joins must fail");
        }
        let player = Player { profile: "12345678-1234-5678-9012-345678901299".into(), name: "Local test".into() };
        for (purpose, practice) in [("practice", true), ("menu", false)] {
            let ticket = proxy_ticket(purpose, season2(), "login", &player);
            let admission = Admission::verify(season2(), &join("login", &ticket), &key).unwrap();
            assert_eq!((admission.practice, &admission.player), (practice, &player));
            assert!(Admission::verify(season2(), &join("other-login", &ticket), &key).is_err());
            assert!(Admission::verify(season3(), &join("login", &ticket), &key).is_err());
        }
        let matchmaking = Admission::new(&key, &season2().app_build_id, "login").issue_matchmaking_token().unwrap();
        assert!(Admission::verify(season2(), &join("login", &matchmaking.0), &key).is_err(), "matchmaking tokens cannot join");
        assert!(Admission::verify(season2(), &join("login", "xdr.menu.forged"), &key).is_err());
        assert!(Admission::verify(season2(), &join("", "ticket"), &key).is_err());
        for build in [season2(), season3()] {
            for player in [Player { profile: "".into(), name: "Player".into() },
                Player { profile: player.profile.clone(), name: "".into() },
                Player { profile: player.profile.clone(), name: "Player\nInjected".into() }] {
                let ticket = proxy_ticket("menu", build, "login", &player);
                assert!(Admission::verify(build, &join("login", &ticket), &key).is_err());
            }
            let ticket = proxy_ticket("menu", build, "login\nInjected", &player);
            assert!(Admission::verify(build, &join("login\nInjected", &ticket), &key).is_err());
        }
    }
}
