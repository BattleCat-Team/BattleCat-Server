//! The game stream uses plain Snowdrop messages, without Keel's u16 framing.

use serde_json::json;

use crate::build::Build;
use crate::eventlog::{EventLog, hex};
use crate::session;

/// Stream ID: initiator bit 0, direction bit 1, unreliable bit 2, priority bits 3..4,
/// flow bit 5, type in bits 8 and above.
pub fn stream_id(stream_type: u16, server_initiated: bool) -> u64 {
    (u64::from(stream_type) << 8) | u64::from(server_initiated)
}

/// Open and retain lower IDs first; dropping them sends finish/stop frames to the peer.
pub struct TypedStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
    _skipped: Vec<(quinn::SendStream, quinn::RecvStream)>,
}

pub struct KeepOpen(#[allow(dead_code)] Vec<(quinn::SendStream, quinn::RecvStream)>);

impl TypedStream {
    pub fn into_parts(self) -> (quinn::SendStream, quinn::RecvStream, KeepOpen) {
        (self.send, self.recv, KeepOpen(self._skipped))
    }
}

pub async fn open_typed_bi(connection: &quinn::Connection, stream_type: u16) -> anyhow::Result<TypedStream> {
    let target = stream_id(stream_type, true);
    let mut skipped = Vec::new();
    loop {
        let (send, recv) = connection.open_bi().await?;
        let id = u64::from(send.id());
        anyhow::ensure!(id <= target, "stream {id} passed the Keel stream ID {target}");
        if id == target {
            return Ok(TypedStream { send, recv, _skipped: skipped });
        }
        skipped.push((send, recv));
    }
}

const MAX_LOGGED_BYTES: usize = 16 * 1024;

pub async fn handle_incoming(incoming: quinn::Incoming, build: &'static Build, log: EventLog) {
    let remote = incoming.remote_address().to_string();
    let connection = match incoming.await {
        Ok(connection) => connection,
        Err(error) => {
            log.event("handshake-failed", json!({"remote": remote, "error": error.to_string()}));
            return;
        }
    };
    let id = connection.stable_id();
    let alpn = connection
        .handshake_data()
        .and_then(|data| data.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .and_then(|data| data.protocol)
        .map(|protocol| String::from_utf8_lossy(&protocol).into_owned());
    log.event("connected", json!({"conn": id, "remote": remote, "alpn": alpn, "build": build.name,
        "maxDatagram": connection.max_datagram_size()}));
    tokio::spawn(session::run(connection.clone(), build, log.clone()));

    loop {
        tokio::select! {
            stream = connection.accept_bi() => match stream {
                Ok((send, recv)) => {
                    log.event("stream-opened", json!({"conn": id, "stream": u64::from(recv.id()), "kind": "bi"}));
                    tokio::spawn(record_stream(id, recv, Some(send), log.clone()));
                }
                Err(error) => { closed(&log, id, error); break; }
            },
            stream = connection.accept_uni() => match stream {
                Ok(recv) => {
                    log.event("stream-opened", json!({"conn": id, "stream": u64::from(recv.id()), "kind": "uni"}));
                    tokio::spawn(record_stream(id, recv, None, log.clone()));
                }
                Err(error) => { closed(&log, id, error); break; }
            },
            datagram = connection.read_datagram() => match datagram {
                Ok(bytes) => log.event("datagram", json!({"conn": id, "bytes": bytes.len(),
                    "hex": hex(&bytes[..bytes.len().min(MAX_LOGGED_BYTES)])})),
                Err(error) => { closed(&log, id, error); break; }
            },
        }
    }
}

fn closed(log: &EventLog, id: usize, error: quinn::ConnectionError) {
    log.event("closed", json!({"conn": id, "reason": error.to_string()}));
}

/// Keep a bidirectional stream's send half alive while logging its receive half.
async fn record_stream(id: usize, mut recv: quinn::RecvStream, send: Option<quinn::SendStream>, log: EventLog) {
    let stream = u64::from(recv.id());
    let mut total = 0usize;
    loop {
        match recv.read_chunk(MAX_LOGGED_BYTES, true).await {
            Ok(Some(chunk)) => {
                total += chunk.bytes.len();
                log.event("stream-data", json!({"conn": id, "stream": stream, "offset": chunk.offset,
                    "bytes": chunk.bytes.len(), "hex": hex(&chunk.bytes)}));
            }
            Ok(None) => {
                log.event("stream-finished", json!({"conn": id, "stream": stream, "total": total}));
                break;
            }
            Err(error) => {
                log.event("stream-error", json!({"conn": id, "stream": stream, "total": total, "error": error.to_string()}));
                break;
            }
        }
    }
    drop(send);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_stream_id() {
        assert_eq!(stream_id(1, true), 0x101);
        assert_eq!(stream_id(0, false), 0, "the client's connection stream");
    }
}
