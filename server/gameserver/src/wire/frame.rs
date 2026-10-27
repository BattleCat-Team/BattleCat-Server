//! Framing: varint(payload_length << 1 | control), then varint(opcode) and the body.

use anyhow::{Context, ensure};

use super::{Reader, varint};

pub const MAX_FRAME_BYTES: usize = 1 << 20;

pub fn message(opcode: u16, body: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(3 + body.len());
    varint(u64::from(opcode), &mut payload);
    payload.extend_from_slice(body);
    let mut out = Vec::with_capacity(payload.len() + 3);
    varint((payload.len() as u64) << 1, &mut out);
    out.extend_from_slice(&payload);
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub opcode: u16,
    pub control: bool,
    pub body: Vec<u8>,
}

impl Message {
    pub fn parse(frame: &[u8]) -> anyhow::Result<Self> {
        let mut reader = Reader::new(frame);
        let header = reader.varint()?;
        let payload = reader.bytes(usize::try_from(header >> 1)?)?;
        reader.finish()?;
        let mut payload = Reader::new(payload);
        let opcode = u16::try_from(payload.varint()?).context("opcode exceeds 16 bits")?;
        Ok(Message { opcode, control: header & 1 != 0, body: payload.rest().to_vec() })
    }
}

#[derive(Default)]
pub struct FrameReader {
    buffer: Vec<u8>,
    start: usize,
}

impl FrameReader {
    pub fn push(&mut self, data: &[u8]) {
        if self.start != 0 {
            self.buffer.drain(..self.start);
            self.start = 0;
        }
        self.buffer.extend_from_slice(data);
    }

    /// The next complete frame, or None until more data arrives. A malformed header
    /// cannot be resynchronised; the stream must be abandoned.
    pub fn next_frame(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        let pending = &self.buffer[self.start..];
        let mut header = 0u64;
        let mut header_len = 0;
        for (index, byte) in pending.iter().enumerate().take(10) {
            ensure!(index != 9 || *byte <= 1, "message header overflow");
            header |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                header_len = index + 1;
                break;
            }
        }
        if header_len == 0 {
            ensure!(pending.len() < 10, "overlong message header");
            return Ok(None);
        }
        let total = header_len + usize::try_from(header >> 1)?;
        ensure!(total <= MAX_FRAME_BYTES, "message exceeds {MAX_FRAME_BYTES} bytes");
        if pending.len() < total {
            return Ok(None);
        }
        let frame = pending[..total].to_vec();
        self.start += total;
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_frames_and_overflowing_headers_are_rejected_before_their_body_arrives() {
        let mut oversized = Vec::new();
        varint(((MAX_FRAME_BYTES + 1) as u64) << 1, &mut oversized);
        for bytes in [oversized, [vec![0xff; 9], vec![2]].concat(), [vec![0xff; 9], vec![1]].concat()] {
            let mut frames = FrameReader::default();
            frames.push(&bytes);
            assert!(frames.next_frame().is_err());
        }
    }

    #[test]
    fn frames_split_across_and_within_chunks() {
        let wire = [message(3, &[0x8b, 0xe8, 0x08]), message(0, &[1])].concat();
        let mut reader = FrameReader::default();
        reader.push(&wire[..3]);
        assert_eq!(reader.next_frame().unwrap(), None);
        reader.push(&wire[3..]);
        assert_eq!(Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap().opcode, 3);
        assert_eq!(Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap().body, [1]);
        assert_eq!(reader.next_frame().unwrap(), None);
        reader.push(&wire);
        assert!(reader.next_frame().unwrap().is_some());
    }

    #[test]
    fn empty_frames_complete_without_consuming_the_next() {
        let wire = [message(26, &[]), message(438, &[])].concat();
        let mut reader = FrameReader::default();
        for byte in &wire {
            reader.push(&[*byte]);
        }
        assert_eq!(Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap().opcode, 26);
        assert_eq!(Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap().opcode, 438);
    }

    #[test]
    fn malformed_frames_are_rejected() {
        assert!(Message::parse(&[0x08, 0x03]).is_err(), "truncated");
        assert!(Message::parse(&[0x02, 0x03, 0x00]).is_err(), "trailing");
        let mut reader = FrameReader::default();
        reader.push(&[0x80; 10]);
        assert!(reader.next_frame().is_err());
    }

    #[test]
    fn control_bit_is_reported() {
        let parsed = Message::parse(&[0x03, 0x05]).unwrap();
        assert!(parsed.control);
        assert_eq!((parsed.opcode, parsed.body.len()), (5, 0));
    }
}
