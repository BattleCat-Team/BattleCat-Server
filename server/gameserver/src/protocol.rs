//! Snowdrop framing: varint(payload_len << 1 | control), then varint(opcode) and body.

use anyhow::{Context, bail, ensure};

pub mod opcode {
    pub const PROOF_OF_WORK: u16 = 1;
    pub const PROOF_OF_WORK_RESULT: u16 = 0;
    pub const SERVER_PROTOCOL: u16 = 3;

    pub const CONNECT_GAME_SERVER: u16 = 0;
}

pub fn varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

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

pub struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    pub fn varint(&mut self) -> anyhow::Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.data.get(self.offset).context("truncated varint")?;
            self.offset += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("overlong varint")
    }

    pub fn bytes(&mut self, length: usize) -> anyhow::Result<&'a [u8]> {
        let end = self.offset.checked_add(length).filter(|&end| end <= self.data.len()).context("truncated bytes")?;
        let out = &self.data[self.offset..end];
        self.offset = end;
        Ok(out)
    }

    pub fn f32(&mut self) -> anyhow::Result<f32> {
        let bytes = self.bytes(4)?;
        Ok(f32::from_le_bytes(bytes.try_into().expect("4 bytes")))
    }

    pub fn finish(&self) -> anyhow::Result<()> {
        ensure!(self.offset == self.data.len(), "{} trailing bytes", self.data.len() - self.offset);
        Ok(())
    }
}

#[derive(Default)]
pub struct MessageReader {
    buffer: Vec<u8>,
}

impl MessageReader {
    pub fn push(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
    }

    pub fn next_raw(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        let mut header = 0u64;
        let mut header_len = 0;
        for (index, byte) in self.buffer.iter().enumerate().take(10) {
            header |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                header_len = index + 1;
                break;
            }
        }
        if header_len == 0 {
            ensure!(self.buffer.len() < 10, "overlong message header");
            return Ok(None);
        }
        let total = header_len + usize::try_from(header >> 1)?;
        if self.buffer.len() < total {
            return Ok(None);
        }
        Ok(Some(self.buffer.drain(..total).collect()))
    }
}

pub fn parse_message(data: &[u8]) -> anyhow::Result<Message> {
    let mut reader = Reader::new(data);
    let header = reader.varint()?;
    let payload = reader.bytes(usize::try_from(header >> 1)?)?;
    reader.finish()?;
    let mut payload_reader = Reader::new(payload);
    let opcode = u16::try_from(payload_reader.varint()?).context("opcode exceeds 16 bits")?;
    Ok(Message { opcode, control: header & 1 != 0, body: payload[payload_reader.offset..].to_vec() })
}

/// PoW challenge: difficulty, then at most 32 challenge bytes.
pub fn proof_of_work_challenge(difficulty: u32, challenge: &[u8]) -> Vec<u8> {
    assert!(challenge.len() <= 32, "native parser accepts at most 32 challenge bytes");
    let mut body = Vec::with_capacity(2 + challenge.len());
    varint(u64::from(difficulty), &mut body);
    varint(challenge.len() as u64, &mut body);
    body.extend_from_slice(challenge);
    message(opcode::PROOF_OF_WORK, &body)
}

/// PoW solution: uint (normally zero), then solution bytes.
pub fn parse_proof_of_work_solution(body: &[u8]) -> anyhow::Result<(u64, Vec<u8>)> {
    let mut reader = Reader::new(body);
    let tag = reader.varint()?;
    let length = usize::try_from(reader.varint()?)?;
    ensure!(length <= 32, "PoW solution longer than 32 bytes");
    let solution = reader.bytes(length)?.to_vec();
    reader.finish()?;
    Ok((tag, solution))
}

pub fn proof_of_work_result(accepted: bool) -> Vec<u8> {
    message(opcode::PROOF_OF_WORK_RESULT, &[u8::from(accepted)])
}

pub fn server_protocol(version: u32) -> Vec<u8> {
    let mut body = Vec::new();
    varint(u64::from(version), &mut body);
    message(opcode::SERVER_PROTOCOL, &body)
}

/// Join result: 16 opaque bytes, then full; false completes the connection.
pub fn connect_game_server_result(full: bool) -> Vec<u8> {
    let mut body = [0u8; 17];
    body[16] = u8::from(full);
    message(opcode::CONNECT_GAME_SERVER, &body)
}

/// SHA-256(challenge || solution) must start with difficulty zero bits.
pub fn verify_proof_of_work(difficulty: u32, challenge: &[u8], solution: &[u8]) -> bool {
    let mut input = Vec::with_capacity(challenge.len() + solution.len());
    input.extend_from_slice(challenge);
    input.extend_from_slice(solution);
    let digest = ring::digest::digest(&ring::digest::SHA256, &input);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_matches_snowdrop_reader() {
        let mut out = Vec::new();
        varint(144_395, &mut out);
        assert_eq!(out, [0x8b, 0xe8, 0x08]);
        out.clear();
        varint(0, &mut out);
        assert_eq!(out, [0]);
    }

    #[test]
    fn server_protocol_message_layout() {
        assert_eq!(server_protocol(144_395), [0x08, 0x03, 0x8b, 0xe8, 0x08]);
        assert_eq!(server_protocol(138_251), [0x08, 0x03, 0x8b, 0xb8, 0x08]);
    }

    #[test]
    fn proof_of_work_messages() {
        let challenge = [0xaa; 32];
        let encoded = proof_of_work_challenge(1, &challenge);
        let parsed = parse_message(&encoded).unwrap();
        assert_eq!(parsed.opcode, opcode::PROOF_OF_WORK);
        assert_eq!(&parsed.body[..2], [1, 32]);
        let reply = parse_message(&message(1, &[0, 4, 1, 2, 3, 4])).unwrap();
        assert_eq!(parse_proof_of_work_solution(&reply.body).unwrap(), (0, vec![1, 2, 3, 4]));
        assert_eq!(proof_of_work_result(true), [0x04, 0x00, 0x01]);
    }

    #[test]
    fn proof_of_work_verification() {
        let challenge = [7u8; 32];
        let solution = (0u32..).map(|n| n.to_le_bytes()).find(|s| verify_proof_of_work(8, &challenge, s)).unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &[&challenge[..], &solution[..]].concat());
        assert_eq!(digest.as_ref()[0], 0);
        assert!(verify_proof_of_work(0, &challenge, &[0, 0, 0, 0]));
    }

    #[test]
    fn message_reader_splits_stream() {
        let mut reader = MessageReader::default();
        let wire = [server_protocol(144_395), proof_of_work_result(true)].concat();
        reader.push(&wire[..3]);
        assert_eq!(reader.next_raw().unwrap(), None);
        reader.push(&wire[3..]);
        assert_eq!(parse_message(&reader.next_raw().unwrap().unwrap()).unwrap().opcode, opcode::SERVER_PROTOCOL);
        assert_eq!(parse_message(&reader.next_raw().unwrap().unwrap()).unwrap().opcode, opcode::PROOF_OF_WORK_RESULT);
        assert_eq!(reader.next_raw().unwrap(), None);
    }

    #[test]
    fn parse_rejects_malformed_messages() {
        assert!(parse_message(&[0x08, 0x03]).is_err(), "truncated");
        assert!(parse_message(&[0x02, 0x03, 0x00]).is_err(), "trailing");
    }
}
