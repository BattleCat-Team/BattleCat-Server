/// Keel stream ID: initiator bit 0, direction bit 1, unreliable bit 2, priority bits 3..4,
/// flow bit 5, stream type in bits 8 and above.
pub fn stream_id(stream_type: u16, server_initiated: bool) -> u64 {
    (u64::from(stream_type) << 8) | u64::from(server_initiated)
}

/// Keel's flags for a stream whose messages travel in datagrams. It only allows those as whole messages (the flow bit).
const UNRELIABLE: u64 = 4 | 32;

/// The ID of a server-opened stream whose messages travel in datagrams.
pub fn unreliable_stream_id(stream_type: u16) -> u64 { stream_id(stream_type, true) | UNRELIABLE }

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
    open_bi(connection, stream_id(stream_type, true)).await
}

/// Opens the QUIC stream the client creates its unreliable stream from; the messages themselves go in datagrams.
pub async fn open_unreliable(connection: &quinn::Connection, stream_type: u16) -> anyhow::Result<TypedStream> {
    open_bi(connection, unreliable_stream_id(stream_type)).await
}

/// A message on an unreliable stream: the stream ID, a number above all earlier ones of the connection, the message.
pub fn datagram(stream_type: u16, number: u64, message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 10);
    for value in [unreliable_stream_id(stream_type), number] {
        match value {
            ..0x40 => out.push(value as u8),
            ..0x4000 => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
            ..0x4000_0000 => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
            _ => out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes()),
        }
    }
    out.extend_from_slice(message);
    out
}

/// The message in a datagram for the unreliable stream of this type.
pub fn datagram_payload(datagram: &[u8], stream_type: u16) -> Option<&[u8]> {
    let number = |bytes: &[u8]| {
        let length = 1usize << (bytes.first()? >> 6);
        let value = bytes.get(..length)?.iter().fold(0u64, |value, byte| value << 8 | u64::from(*byte));
        Some((value & (u64::MAX >> (66 - 8 * length)), length))
    };
    let (stream, length) = number(datagram)?;
    let rest = &datagram[length..];
    let (_, length) = number(rest)?;
    (stream == unreliable_stream_id(stream_type)).then_some(&rest[length..])
}

async fn open_bi(connection: &quinn::Connection, target: u64) -> anyhow::Result<TypedStream> {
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
        assert_eq!(super::unreliable_stream_id(5), 0x525);
    }

    #[test]
    fn datagrams_name_their_stream_and_number() {
        for number in [1, 63, 64, 16383, 16384, 1 << 30, 1 << 40] {
            let datagram = super::datagram(5, number, &[7, 8]);
            assert_eq!(super::datagram_payload(&datagram, 5), Some(&[7u8, 8][..]));
            assert_eq!(super::datagram_payload(&datagram, 4), None);
        }
        // As the client sends them (recorded on stream type 4).
        assert_eq!(super::datagram_payload(&[0x44, 0x25, 0x01, 0x5a, 0x02], 4), Some(&[0x5a, 0x02][..]));
    }
}
