//! Streaming LZ4 codec with a 64 KiB sliding dictionary for Keel runtime streams.
//!
//! Wire format:
//! - Stream prefix: 4-byte magic `b"BCZ4"`.
//! - Repeated chunks:
//!   - `header: u16` (LE): bit 15 (`0x8000`) = LZ4-compressed, bits 0..14 = `raw_len` (1..=32767).
//!   - If compressed: `comp_len: u16` (LE) followed by `comp_len` bytes of standard LZ4 block data
//!     whose match offsets may reference up to 65,535 bytes of preceding uncompressed stream history.
//!   - If uncompressed: `raw_len` literal bytes (still appended to the sliding dictionary).

use anyhow::{Context, bail, ensure};

pub const MAGIC: [u8; 4] = *b"BCZ4";
const MAX_CHUNK: usize = 32767;
const DICT_SIZE: usize = 65536;
const HASH_BITS: usize = 12;
const HASH_SIZE: usize = 1 << HASH_BITS;
const MIN_MATCH: usize = 4;

fn hash4(buf: &[u8], pos: usize) -> usize {
    let v = u32::from_le_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]);
    ((v.wrapping_mul(2654435761)) >> (32 - HASH_BITS)) as usize
}

/// Sliding-dictionary LZ4 stream encoder.
pub struct StreamEncoder {
    /// Contiguous history + current input buffer; trimmed back to at most `DICT_SIZE` bytes after each chunk.
    window: Vec<u8>,
    /// Absolute stream offset of `window[0]`.
    base: usize,
    /// Hash table mapping 4-byte hash -> absolute stream position (+1 so 0 means empty).
    table: [usize; HASH_SIZE],
}

impl Default for StreamEncoder {
    fn default() -> Self {
        Self { window: Vec::with_capacity(DICT_SIZE + MAX_CHUNK), base: 0, table: [0; HASH_SIZE] }
    }
}

impl StreamEncoder {
    /// Encodes `input` into one or more framed chunks appended to `out`.
    pub fn encode(&mut self, input: &[u8], out: &mut Vec<u8>) {
        let mut comp = Vec::new();
        for chunk in input.chunks(MAX_CHUNK) {
            if chunk.is_empty() { continue; }
            self.encode_chunk(chunk, &mut comp, out);
        }
    }

    fn encode_chunk(&mut self, chunk: &[u8], comp: &mut Vec<u8>, out: &mut Vec<u8>) {
        let start = self.window.len();
        self.window.extend_from_slice(chunk);
        let end = self.window.len();
        comp.clear();

        let use_lz4 = chunk.len() >= 16 && self.compress_block(start, end, comp) && comp.len() + 2 < chunk.len();
        if use_lz4 {
            let header = 0x8000u16 | (chunk.len() as u16);
            out.extend_from_slice(&header.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u16).to_le_bytes());
            out.extend_from_slice(comp);
        } else {
            let header = chunk.len() as u16;
            out.extend_from_slice(&header.to_le_bytes());
            out.extend_from_slice(chunk);
        }

        // Slide window to keep at most DICT_SIZE bytes of history.
        if self.window.len() > DICT_SIZE {
            let drop = self.window.len() - DICT_SIZE;
            self.window.drain(..drop);
            self.base += drop;
        }
    }

    fn compress_block(&mut self, start: usize, end: usize, out: &mut Vec<u8>) -> bool {
        let mflimit = end.saturating_sub(12);
        let match_limit = end.saturating_sub(5);
        let mut anchor = start;
        let mut ip = start;

        while ip <= mflimit {
            let h = hash4(&self.window, ip);
            let abs_ip = self.base + ip;
            let cand_plus1 = self.table[h];
            self.table[h] = abs_ip + 1;

            if cand_plus1 == 0 {
                ip += 1;
                continue;
            }
            let cand_abs = cand_plus1 - 1;
            let dist = abs_ip.saturating_sub(cand_abs);
            if dist == 0 || dist > 65535 || cand_abs < self.base {
                ip += 1;
                continue;
            }
            let cand = cand_abs - self.base;
            if self.window[cand..cand + 4] != self.window[ip..ip + 4] {
                ip += 1;
                continue;
            }

            // Found a match of at least 4 bytes.
            let mut match_len = MIN_MATCH;
            while ip + match_len < match_limit && self.window[cand + match_len] == self.window[ip + match_len] {
                match_len += 1;
            }

            let lit_len = ip - anchor;
            let token_pos = out.len();
            let lit_code = lit_len.min(15) as u8;
            let ml_code = (match_len - MIN_MATCH).min(15) as u8;
            out.push((lit_code << 4) | ml_code);
            if lit_len >= 15 {
                let mut rem = lit_len - 15;
                while rem >= 255 { out.push(255); rem -= 255; }
                out.push(rem as u8);
            }
            out.extend_from_slice(&self.window[anchor..ip]);
            out.extend_from_slice(&(dist as u16).to_le_bytes());
            if match_len - MIN_MATCH >= 15 {
                let mut rem = match_len - MIN_MATCH - 15;
                while rem >= 255 { out.push(255); rem -= 255; }
                out.push(rem as u8);
            }
            let _ = token_pos;

            ip += match_len;
            anchor = ip;
            if ip <= mflimit {
                let h_prev = hash4(&self.window, ip - 2);
                self.table[h_prev] = (self.base + ip - 2) + 1;
            }
        }

        // Trailing literals (always required in LZ4 block format).
        let lit_len = end - anchor;
        let lit_code = lit_len.min(15) as u8;
        out.push(lit_code << 4);
        if lit_len >= 15 {
            let mut rem = lit_len - 15;
            while rem >= 255 { out.push(255); rem -= 255; }
            out.push(rem as u8);
        }
        out.extend_from_slice(&self.window[anchor..end]);
        out.len() <= MAX_CHUNK
    }
}

/// Sliding-dictionary LZ4 stream decoder.
#[derive(Default)]
pub struct StreamDecoder {
    in_buf: Vec<u8>,
    in_pos: usize,
    /// Uncompressed history (at most DICT_SIZE bytes).
    dict: Vec<u8>,
    /// Whether an empty chunk starts a control message; otherwise it is an error.
    takes_controls: bool,
    /// Control messages decoded by the last call, each with its place in the output.
    pub controls: Vec<(usize, Vec<u8>)>,
}

/// A control message for the patched client, between the chunks of a stream: an empty chunk, then the length.
pub fn control(message: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&u16::try_from(message.len()).expect("a short control message").to_le_bytes());
    out.extend_from_slice(message);
}

impl StreamDecoder {
    pub fn with_controls(takes_controls: bool) -> Self { Self { takes_controls, ..Self::default() } }

    pub fn push(&mut self, data: &[u8]) {
        if self.in_pos != 0 {
            self.in_buf.drain(..self.in_pos);
            self.in_pos = 0;
        }
        self.in_buf.extend_from_slice(data);
    }

    /// Decodes all complete chunks currently buffered into `out`.
    pub fn decode_into(&mut self, out: &mut Vec<u8>) -> anyhow::Result<()> {
        loop {
            let avail = self.in_buf.len() - self.in_pos;
            if avail < 2 { break; }
            let header = u16::from_le_bytes([self.in_buf[self.in_pos], self.in_buf[self.in_pos + 1]]);
            let compressed = (header & 0x8000) != 0;
            let raw_len = (header & 0x7fff) as usize;
            if header == 0 && self.takes_controls {
                if avail < 4 { break; }
                let length = usize::from(u16::from_le_bytes([self.in_buf[self.in_pos + 2], self.in_buf[self.in_pos + 3]]));
                if avail < 4 + length { break; }
                self.controls.push((out.len(), self.in_buf[self.in_pos + 4..self.in_pos + 4 + length].to_vec()));
                self.in_pos += 4 + length;
                continue;
            }
            ensure!(raw_len > 0, "empty BCZ4 chunk");

            if compressed {
                if avail < 4 { break; }
                let comp_len = u16::from_le_bytes([self.in_buf[self.in_pos + 2], self.in_buf[self.in_pos + 3]]) as usize;
                ensure!(comp_len > 0 && comp_len <= MAX_CHUNK, "invalid BCZ4 compressed length {comp_len}");
                if avail < 4 + comp_len { break; }
                let src = &self.in_buf[self.in_pos + 4..self.in_pos + 4 + comp_len];
                let out_start = out.len();
                decompress_block(src, raw_len, &self.dict, out)?;
                self.append_dict(&out[out_start..]);
                self.in_pos += 4 + comp_len;
            } else {
                if avail < 2 + raw_len { break; }
                let out_start = out.len();
                out.extend_from_slice(&self.in_buf[self.in_pos + 2..self.in_pos + 2 + raw_len]);
                self.append_dict(&out[out_start..]);
                self.in_pos += 2 + raw_len;
            }
        }
        Ok(())
    }

    fn append_dict(&mut self, data: &[u8]) {
        if data.len() >= DICT_SIZE {
            self.dict.clear();
            self.dict.extend_from_slice(&data[data.len() - DICT_SIZE..]);
        } else {
            self.dict.extend_from_slice(data);
            if self.dict.len() > DICT_SIZE {
                let drop = self.dict.len() - DICT_SIZE;
                self.dict.drain(..drop);
            }
        }
    }
}

fn decompress_block(src: &[u8], raw_len: usize, dict: &[u8], out: &mut Vec<u8>) -> anyhow::Result<()> {
    let start_len = out.len();
    let target_len = start_len + raw_len;
    let mut ip = 0usize;

    while ip < src.len() {
        let token = src[ip];
        ip += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let extra = *src.get(ip).context("truncated LZ4 literal length")?;
                ip += 1;
                lit_len += extra as usize;
                if extra != 255 { break; }
            }
        }
        ensure!(ip + lit_len <= src.len(), "truncated LZ4 literals");
        ensure!(out.len() + lit_len <= target_len, "LZ4 literal overflow");
        out.extend_from_slice(&src[ip..ip + lit_len]);
        ip += lit_len;

        if ip == src.len() {
            break;
        }

        ensure!(ip + 2 <= src.len(), "truncated LZ4 offset");
        let offset = u16::from_le_bytes([src[ip], src[ip + 1]]) as usize;
        ip += 2;
        ensure!(offset > 0, "zero LZ4 match offset");

        let mut match_len = (token & 0x0f) as usize + MIN_MATCH;
        if (token & 0x0f) == 15 {
            loop {
                let extra = *src.get(ip).context("truncated LZ4 match length")?;
                ip += 1;
                match_len += extra as usize;
                if extra != 255 { break; }
            }
        }
        ensure!(out.len() + match_len <= target_len, "LZ4 match overflow");

        let produced = out.len() - start_len;
        ensure!(offset <= produced + dict.len(), "LZ4 offset {offset} exceeds history {}", produced + dict.len());
        for _ in 0..match_len {
            let cur_produced = out.len() - start_len;
            let byte = if offset <= cur_produced {
                out[out.len() - offset]
            } else {
                let dict_back = offset - cur_produced;
                dict[dict.len() - dict_back]
            };
            out.push(byte);
        }
    }

    if out.len() != target_len {
        bail!("LZ4 decoded {} bytes, expected {raw_len}", out.len() - start_len);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_small_large_and_cross_chunk_history() {
        let mut enc = StreamEncoder::default();
        let mut dec = StreamDecoder::default();
        let mut wire = Vec::new();
        let mut expected = Vec::new();

        // Repeated pattern across multiple chunks + >64KB wrap-around + tiny incompressible chunk.
        let pattern = b"SkillScriptDeployInfoDataType:00000000000000000000000000000000:Transform:";
        for i in 0..250usize {
            let mut msg = Vec::new();
            msg.extend_from_slice(pattern);
            msg.extend_from_slice(&(i as u32).to_le_bytes());
            if i % 7 == 0 { msg.extend_from_slice(b"extra"); }
            enc.encode(&msg, &mut wire);
            expected.extend_from_slice(&msg);
        }
        // Tiny chunk
        enc.encode(b"hi", &mut wire);
        expected.extend_from_slice(b"hi");
        // Large >32KB chunk
        let big: Vec<u8> = (0..40_000).map(|i| ((i * 7 + (i >> 8)) & 0xff) as u8).collect();
        enc.encode(&big, &mut wire);
        expected.extend_from_slice(&big);

        assert!(wire.len() < expected.len() / 2, "expected >50% compression, got {} vs {}", wire.len(), expected.len());

        // Feed 1..17 byte fragments to test arbitrary stream splitting.
        let mut decoded = Vec::new();
        let mut pos = 0;
        let mut step = 1;
        while pos < wire.len() {
            let end = (pos + step).min(wire.len());
            dec.push(&wire[pos..end]);
            dec.decode_into(&mut decoded).unwrap();
            pos = end;
            step = (step % 17) + 1;
        }
        assert_eq!(decoded, expected);
    }
}
