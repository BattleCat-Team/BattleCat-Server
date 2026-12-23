//! Stream 1 handshake: proof-of-work challenge, solution and verdict, the server's
//! protocol version, then the client's join request and the join result.

use anyhow::{Context, ensure};
use serde_json::json;

use crate::build::Build;
use crate::eventlog::EventLog;
use crate::wire::{FrameReader, Message, Reader, hex, message, varint};

const GAME_STREAM_TYPE: u16 = 1;
const POW_DIFFICULTY: u32 = 1;

mod opcode {
    pub const PROOF_OF_WORK: u16 = 1;
    pub const PROOF_OF_WORK_RESULT: u16 = 0;
    pub const SERVER_PROTOCOL: u16 = 3;
    pub const CONNECT_GAME_SERVER: u16 = 0;
}

/// What the client's patch understands, from the tag it puts in the solution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Support {
    /// Compressed runtime streams.
    pub bcz4: bool,
    /// Movement in datagrams (`netcode`).
    pub packets: bool,
}

/// The server-opened game stream (Keel stream type 1).
pub struct GameStream {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    frames: FrameReader,
    _skipped: super::KeepOpen,
    log: EventLog,
    conn: usize,
}

impl GameStream {
    pub async fn open(connection: &quinn::Connection, log: EventLog) -> anyhow::Result<Self> {
        let conn = connection.stable_id();
        let stream = super::open_typed_bi(connection, GAME_STREAM_TYPE).await?;
        log.event("game-stream-opened", json!({"conn": conn, "streamId": u64::from(stream.send.id()),
            "type": GAME_STREAM_TYPE}));
        let (send, recv, skipped) = stream.into_parts();
        Ok(Self { send, recv, frames: FrameReader::default(), _skipped: skipped, log, conn })
    }

    pub async fn accept_join(&mut self, build: &Build) -> anyhow::Result<(Vec<u8>, Support)> {
        tokio::time::timeout(std::time::Duration::from_secs(15), self.accept_join_inner(build))
            .await
            .map_err(|_| anyhow::anyhow!("join handshake timed out"))?
    }

    async fn accept_join_inner(&mut self, build: &Build) -> anyhow::Result<(Vec<u8>, Support)> {
        let mut challenge = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut challenge)
            .map_err(|_| anyhow::anyhow!("no secure random source"))?;
        self.send(&proof_of_work_challenge(POW_DIFFICULTY, &challenge), "pow-challenge").await?;

        let reply = self.receive().await?;
        ensure!(reply.opcode == opcode::PROOF_OF_WORK, "expected the PoW solution, got opcode {}", reply.opcode);
        let (tag, solution) = parse_proof_of_work_solution(&reply.body)?;
        let packets = tag == crate::netcode::CLIENT_TAG;
        let support = Support { bcz4: packets || tag == 0x42, packets };
        let valid = verify_proof_of_work(POW_DIFFICULTY, &challenge, &solution);
        self.log.event("pow-solution", json!({"conn": self.conn, "tag": tag, "bcz4": support.bcz4, "packets": support.packets, "solution": hex::encode(&solution),
            "valid": valid}));
        self.send(&proof_of_work_result(valid), "pow-result").await?;
        ensure!(valid, "client PoW solution rejected");

        self.send(&server_protocol(build.protocol_version), "server-protocol").await?;

        let join = self.receive().await?;
        ensure!(join.opcode == opcode::CONNECT_GAME_SERVER,
            "expected the game-server join request, got opcode {}", join.opcode);
        self.log.event("join-request", json!({"conn": self.conn, "bytes": join.body.len()}));
        Ok((join.body, support))
    }

    pub async fn complete_join(&mut self) -> anyhow::Result<()> {
        self.send(&connect_game_server_result(false), "join-result").await
    }

    pub async fn drain(mut self) -> anyhow::Result<()> {
        loop {
            self.receive().await?;
        }
    }

    async fn send(&mut self, frame: &[u8], what: &str) -> anyhow::Result<()> {
        self.send.write_all(frame).await.with_context(|| format!("send {what}"))?;
        self.log.event("sent", json!({"conn": self.conn, "message": what, "hex": hex::encode(frame)}));
        Ok(())
    }

    async fn receive(&mut self) -> anyhow::Result<Message> {
        loop {
            if let Some(frame) = self.frames.next_frame()? {
                let message = Message::parse(&frame);
                self.log.event("received", json!({"conn": self.conn, "bytes": frame.len(),
                    "opcode": message.as_ref().ok().map(|m| m.opcode),
                    "control": message.as_ref().ok().map(|m| m.control)}));
                return message;
            }
            let chunk = self.recv.read_chunk(64 * 1024, true).await?.context("game stream finished by the client")?;
            self.frames.push(&chunk.bytes);
        }
    }
}

/// Difficulty, then at most 32 challenge bytes.
fn proof_of_work_challenge(difficulty: u32, challenge: &[u8]) -> Vec<u8> {
    assert!(challenge.len() <= 32, "native parser accepts at most 32 challenge bytes");
    let mut body = Vec::with_capacity(2 + challenge.len());
    varint(u64::from(difficulty), &mut body);
    varint(challenge.len() as u64, &mut body);
    body.extend_from_slice(challenge);
    message(opcode::PROOF_OF_WORK, &body)
}

/// A uint tag (normally zero), then the solution bytes.
fn parse_proof_of_work_solution(body: &[u8]) -> anyhow::Result<(u64, Vec<u8>)> {
    let mut reader = Reader::new(body);
    let tag = reader.varint()?;
    let length = usize::try_from(reader.varint()?)?;
    ensure!(length <= 32, "PoW solution longer than 32 bytes");
    let solution = reader.bytes(length)?.to_vec();
    reader.finish()?;
    Ok((tag, solution))
}

/// SHA-256(challenge || solution) must start with `difficulty` zero bits.
fn verify_proof_of_work(difficulty: u32, challenge: &[u8], solution: &[u8]) -> bool {
    let digest = ring::digest::digest(&ring::digest::SHA256, &[challenge, solution].concat());
    let mut zero_bits = 0u32;
    for byte in digest.as_ref() {
        if *byte == 0 {
            zero_bits += 8;
            continue;
        }
        zero_bits += byte.leading_zeros();
        break;
    }
    zero_bits >= difficulty
}

fn proof_of_work_result(accepted: bool) -> Vec<u8> {
    message(opcode::PROOF_OF_WORK_RESULT, &[u8::from(accepted)])
}

/// The client disconnects unless this matches its build's protocol version.
fn server_protocol(version: u32) -> Vec<u8> {
    let mut body = Vec::new();
    varint(u64::from(version), &mut body);
    message(opcode::SERVER_PROTOCOL, &body)
}

/// 16 opaque bytes, then `full`; false completes the join.
fn connect_game_server_result(full: bool) -> Vec<u8> {
    let mut body = [0u8; 17];
    body[16] = u8::from(full);
    message(opcode::CONNECT_GAME_SERVER, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_protocol_layout() {
        assert_eq!(server_protocol(144_395), [0x08, 0x03, 0x8b, 0xe8, 0x08]);
        assert_eq!(server_protocol(138_251), [0x08, 0x03, 0x8b, 0xb8, 0x08]);
    }

    #[test]
    fn proof_of_work_messages() {
        let parsed = Message::parse(&proof_of_work_challenge(1, &[0xaa; 32])).unwrap();
        assert_eq!(parsed.opcode, opcode::PROOF_OF_WORK);
        assert_eq!(&parsed.body[..2], [1, 32]);
        let reply = Message::parse(&message(1, &[0, 4, 1, 2, 3, 4])).unwrap();
        assert_eq!(parse_proof_of_work_solution(&reply.body).unwrap(), (0, vec![1, 2, 3, 4]));
        assert!(parse_proof_of_work_solution(&[0, 33]).is_err());
        assert_eq!(proof_of_work_result(true), [0x04, 0x00, 0x01]);
    }

    #[test]
    fn proof_of_work_verification() {
        let challenge = [7u8; 32];
        let solution = (0u32..).map(u32::to_le_bytes).find(|s| verify_proof_of_work(8, &challenge, s)).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &[&challenge[..], &solution[..]].concat());
        assert_eq!(digest.as_ref()[0], 0);
        assert!(verify_proof_of_work(0, &challenge, &[0, 0, 0, 0]));
    }

    #[test]
    fn join_result_completes_the_connection() {
        let parsed = Message::parse(&connect_game_server_result(false)).unwrap();
        assert_eq!((parsed.opcode, parsed.body.len(), parsed.body[16]), (opcode::CONNECT_GAME_SERVER, 17, 0));
    }
}
