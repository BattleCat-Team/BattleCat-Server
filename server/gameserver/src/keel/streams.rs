/// Keel stream ID: initiator bit 0, direction bit 1, unreliable bit 2, priority bits 3..4,
/// flow bit 5, stream type in bits 8 and above.
pub fn stream_id(stream_type: u16, server_initiated: bool) -> u64 {
    (u64::from(stream_type) << 8) | u64::from(server_initiated)
}

/// A server-opened bidirectional stream of one Keel type. QUIC opens stream IDs in
/// order, so the lower IDs opened on the way are kept: dropping them would send
/// finish/stop frames the client does not expect.
pub struct TypedStream {
    pub send: quinn::SendStream,
    pub recv: quinn::RecvStream,
    skipped: KeepOpen,
}

/// Streams that must stay open for as long as their typed stream is in use.
pub struct KeepOpen(#[allow(dead_code)] Vec<(quinn::SendStream, quinn::RecvStream)>);

impl TypedStream {
    pub fn into_parts(self) -> (quinn::SendStream, quinn::RecvStream, KeepOpen) {
        (self.send, self.recv, self.skipped)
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
            return Ok(TypedStream { send, recv, skipped: KeepOpen(skipped) });
        }
        skipped.push((send, recv));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn typed_stream_ids() {
        assert_eq!(super::stream_id(1, true), 0x101, "the server's game stream");
        assert_eq!(super::stream_id(0, false), 0, "the client's connection stream");
    }
}
