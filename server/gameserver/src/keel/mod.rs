//! Keel: Ubisoft's game-server protocol over QUIC. Stream 1 carries the handshake
//! (see handshake), runtime streams 2..4 carry events. Game streams use plain Snowdrop
//! frames without Keel's u16 framing.

pub mod address_check;
mod endpoint;
pub mod handshake;
mod streams;
mod x448;

use std::sync::Arc;

use serde_json::json;

use crate::Server;
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::wire::hex;

pub use endpoint::{ALPN, server_endpoint};
pub use streams::{KeepOpen, datagram, datagram_payload, open_typed_bi, open_unreliable};

const MAX_LOGGED_BYTES: usize = 16 * 1024;

/// Completes the QUIC handshake, starts the game session and records anything else the
/// client opens on its own (no client-initiated stream is part of the known protocol).
pub async fn serve_connection(incoming: quinn::Incoming, build: &'static Build, server: Arc<Server>) {
    let log = &server.log;
    let remote = incoming.remote_address().to_string();
    let proven = incoming.remote_address_validated();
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
    log.event("connected", json!({"conn": id, "remote": remote, "alpn": alpn, "build": build.name, "addressChecked": proven,
        "maxDatagram": connection.max_datagram_size()}));
    // The session takes the datagrams once it uses them.
    let (datagrams, received) = tokio::sync::mpsc::channel(1024);
    tokio::spawn(crate::session::run(connection.clone(), received, build, server.clone()));

    loop {
        tokio::select! {
            stream = connection.accept_bi() => match stream {
                Ok((send, recv)) => {
                    log.event("stream-opened", json!({"conn": id, "stream": u64::from(recv.id()), "kind": "bi"}));
                    tokio::spawn(record_stream(id, recv, Some(send), log.clone()));
                }
                Err(error) => { closed(log, id, error); break; }
            },
            stream = connection.accept_uni() => match stream {
                Ok(recv) => {
                    log.event("stream-opened", json!({"conn": id, "stream": u64::from(recv.id()), "kind": "uni"}));
                    tokio::spawn(record_stream(id, recv, None, log.clone()));
                }
                Err(error) => { closed(log, id, error); break; }
            },
            datagram = connection.read_datagram() => match datagram {
                // A full queue loses a datagram, as the network may.
                Ok(bytes) => if let Err(tokio::sync::mpsc::error::TrySendError::Closed(bytes)) = datagrams.try_send(bytes.to_vec()) {
                    log.event("datagram", json!({"conn": id, "bytes": bytes.len(),
                        "hex": hex::encode(&bytes[..bytes.len().min(MAX_LOGGED_BYTES)])}));
                },
                Err(error) => { closed(log, id, error); break; }
            },
        }
    }
}

fn closed(log: &EventLog, id: usize, error: quinn::ConnectionError) {
    log.event("closed", json!({"conn": id, "reason": error.to_string()}));
}

/// Keeps a bidirectional stream's send half alive while logging its receive half.
async fn record_stream(id: usize, mut recv: quinn::RecvStream, send: Option<quinn::SendStream>, log: EventLog) {
    let stream = u64::from(recv.id());
    let mut total = 0usize;
    loop {
        match recv.read_chunk(MAX_LOGGED_BYTES, true).await {
            Ok(Some(chunk)) => {
                total += chunk.bytes.len();
                log.event("stream-data", json!({"conn": id, "stream": stream, "offset": chunk.offset,
                    "bytes": chunk.bytes.len(), "hex": hex::encode(&chunk.bytes)}));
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
