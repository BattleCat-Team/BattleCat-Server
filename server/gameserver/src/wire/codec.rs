//! Field codec of the native serializers. Integers are varints (signed ones ZigZag), f32 is
//! little endian, strings are length-prefixed. Booleans are bit-packed: a bool starts a new
//! byte only after eight bools, even when other fields come in between. Raw IDs are high
//! then low varints; with a session ID table, IDs are written as table indices.

use anyhow::{Context, bail, ensure};

use super::{Id, IdTable};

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

pub struct Writer<'a> {
    buf: Vec<u8>,
    bool_byte: usize,
    bool_bit: u8,
    ids: Option<&'a IdTable>,
}

impl Default for Writer<'_> {
    fn default() -> Self {
        Self { buf: Vec::new(), bool_byte: 0, bool_bit: 8, ids: None }
    }
}

impl<'a> Writer<'a> {
    pub fn with_ids(ids: &'a IdTable) -> Self {
        Self { ids: Some(ids), ..Self::default() }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn len(&self) -> usize { self.buf.len() }

    pub fn into_message(self, opcode: u16) -> Vec<u8> {
        super::message(opcode, &self.buf)
    }

    pub fn uint(&mut self, value: u32) {
        varint(u64::from(value), &mut self.buf);
    }

    pub fn int(&mut self, value: i32) {
        self.uint(((value << 1) ^ (value >> 31)) as u32);
    }

    pub fn u16(&mut self, value: u16) {
        self.uint(u32::from(value));
    }

    pub fn u64(&mut self, value: u64) {
        varint(value, &mut self.buf);
    }

    pub fn i64(&mut self, value: i64) {
        self.u64(((value << 1) ^ (value >> 63)) as u64);
    }

    pub fn float(&mut self, value: f32) {
        assert!(value.is_finite(), "the client rejects non-finite floats");
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    /// Panics for an ID missing from the table: it must have been announced first.
    pub fn id(&mut self, id: Id) {
        #[cfg(test)]
        if id.high >= RECORDED { return self.u64(id.low); }
        match self.ids {
            Some(table) => {
                let index = table.index(id).unwrap_or_else(|| panic!("{id:?} is not in the ID table"));
                self.uint(index);
            }
            None => self.raw_id(id),
        }
    }

    pub fn raw_id(&mut self, id: Id) {
        self.u64(id.high);
        self.u64(id.low);
    }

    pub fn boolean(&mut self, value: bool) {
        if self.bool_bit >= 8 {
            self.bool_byte = self.buf.len();
            self.buf.push(u8::from(value));
            self.bool_bit = 1;
            return;
        }
        if value {
            self.buf[self.bool_byte] |= 1 << self.bool_bit;
        }
        self.bool_bit += 1;
    }

    pub fn byte(&mut self, value: u8) {
        self.buf.push(value);
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn string(&mut self, text: &str) {
        self.uint(u32::try_from(text.len()).expect("string length"));
        self.buf.extend_from_slice(text.as_bytes());
    }

    /// An empty collection (or an empty optional struct): a zero count.
    pub fn empty(&mut self) {
        self.uint(0);
    }

    pub fn empties(&mut self, count: usize) {
        for _ in 0..count {
            self.empty();
        }
    }
}

/// Mirrors Writer. Every accessor fails on truncated or out-of-range input.
pub struct Reader<'a> {
    data: &'a [u8],
    offset: usize,
    bool_byte: u8,
    bool_bit: u8,
    /// Reads what a server wrote about this soldier: IDs are indexes there, and stay so when written again.
    #[cfg(test)]
    pub recorded: Option<u32>,
}

#[cfg(test)]
pub const RECORDED: u64 = u64::MAX - 1;

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0, bool_byte: 0, bool_bit: 8, #[cfg(test)] recorded: None }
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

    pub fn uint(&mut self) -> anyhow::Result<u32> {
        Ok(u32::try_from(self.varint()?)?)
    }

    pub fn u16(&mut self) -> anyhow::Result<u16> {
        Ok(u16::try_from(self.varint()?)?)
    }

    pub fn int(&mut self) -> anyhow::Result<i32> {
        let encoded = self.uint()?;
        Ok(((encoded >> 1) as i32) ^ -((encoded & 1) as i32))
    }

    /// A ZigZag int that must fit in 16 bits.
    pub fn i16(&mut self) -> anyhow::Result<i16> {
        Ok(i16::try_from(self.int()?)?)
    }

    pub fn u64(&mut self) -> anyhow::Result<u64> {
        self.varint()
    }

    pub fn i64(&mut self) -> anyhow::Result<i64> {
        let encoded = self.varint()?;
        Ok(((encoded >> 1) as i64) ^ -((encoded & 1) as i64))
    }

    pub fn byte(&mut self) -> anyhow::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn bytes(&mut self, length: usize) -> anyhow::Result<&'a [u8]> {
        let end = self.offset.checked_add(length).filter(|&end| end <= self.data.len()).context("truncated bytes")?;
        let out = &self.data[self.offset..end];
        self.offset = end;
        Ok(out)
    }

    pub fn f32(&mut self) -> anyhow::Result<f32> {
        Ok(f32::from_le_bytes(self.bytes(4)?.try_into().expect("4 bytes")))
    }

    pub fn finite_vec3(&mut self) -> anyhow::Result<[f32; 3]> {
        let vector = [self.f32()?, self.f32()?, self.f32()?];
        ensure!(vector.iter().all(|value| value.is_finite()), "non-finite vector");
        Ok(vector)
    }

    pub fn boolean(&mut self) -> anyhow::Result<bool> {
        if self.bool_bit == 8 {
            self.bool_byte = self.byte()?;
            self.bool_bit = 0;
        }
        let value = self.bool_byte & (1 << self.bool_bit) != 0;
        self.bool_bit += 1;
        Ok(value)
    }

    pub fn raw_id(&mut self) -> anyhow::Result<Id> {
        #[cfg(test)]
        if let Some(soldier) = self.recorded {
            let low = self.varint()?;
            return Ok(Id { high: RECORDED + u64::from(low == u64::from(soldier)), low });
        }
        let high = self.varint()?;
        Ok(Id { high, low: self.varint()? })
    }

    pub fn string(&mut self, max_length: usize) -> anyhow::Result<&'a str> {
        let length = usize::try_from(self.varint()?)?;
        ensure!(length <= max_length, "string longer than {max_length} bytes");
        Ok(std::str::from_utf8(self.bytes(length)?)?)
    }

    /// Bytes read so far.
    pub fn position(&self) -> usize {
        self.offset
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let rest = &self.data[self.offset..];
        self.offset = self.data.len();
        rest
    }

    pub fn finish(&self) -> anyhow::Result<()> {
        ensure!(self.offset == self.data.len(), "{} trailing bytes", self.data.len() - self.offset);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_matches_the_native_reader() {
        let mut out = Vec::new();
        varint(144_395, &mut out);
        assert_eq!(out, [0x8b, 0xe8, 0x08]);
        out.clear();
        varint(0, &mut out);
        assert_eq!(out, [0]);
        assert!(Reader::new(&[0xff; 10]).varint().is_err());
    }

    #[test]
    fn zigzag_ints_round_trip() {
        let mut writer = Writer::default();
        for value in [0, 1, -1, -2, 12, 31, i32::MIN, i32::MAX] {
            writer.int(value);
        }
        let bytes = writer.into_bytes();
        assert_eq!(&bytes[..6], [0, 2, 1, 3, 24, 62]);
        let mut reader = Reader::new(&bytes);
        for value in [0, 1, -1, -2, 12, 31, i32::MIN, i32::MAX] {
            assert_eq!(reader.int().unwrap(), value);
        }
        reader.finish().unwrap();
        assert!(Reader::new(&[0x80, 0x80, 0x80, 0x80, 0x10]).int().is_err(), "exceeds 32 bits");
        assert!(Reader::new(&[0x80, 0x80, 0x04]).i16().is_err(), "exceeds 16 bits");
    }

    #[test]
    fn signed_clocks_use_64_bit_zigzag() {
        let mut writer = Writer::default();
        for value in [0, -1, 5439, i64::MIN, i64::MAX] {
            writer.i64(value);
        }
        let bytes = writer.into_bytes();
        let mut reader = Reader::new(&bytes);
        for expected in [0, 1, 10878, u64::MAX, u64::MAX - 1] {
            assert_eq!(reader.varint().unwrap(), expected);
        }
        let mut reader = Reader::new(&bytes);
        for value in [0, -1, 5439, i64::MIN, i64::MAX] {
            assert_eq!(reader.i64().unwrap(), value);
        }
    }

    #[test]
    fn bools_share_a_byte_across_intervening_fields() {
        let mut writer = Writer::default();
        writer.boolean(false);
        writer.uint(0x7f);
        writer.boolean(true);
        for _ in 0..6 {
            writer.boolean(false);
        }
        writer.boolean(true); // The ninth bool starts a new byte.
        let bytes = writer.into_bytes();
        assert_eq!(bytes, [0b10, 0x7f, 1]);
        let mut reader = Reader::new(&bytes);
        assert!(!reader.boolean().unwrap());
        assert_eq!(reader.uint().unwrap(), 0x7f);
        assert!(reader.boolean().unwrap());
        for _ in 0..6 {
            assert!(!reader.boolean().unwrap());
        }
        assert!(reader.boolean().unwrap());
        reader.finish().unwrap();
    }

    #[test]
    fn ids_are_raw_or_table_indices() {
        let map = Id { low: 0x7818_b682_561b_e256, high: 0x0000_07b8_a06f_30c6 };
        let mut writer = Writer::default();
        writer.id(Id::NULL);
        writer.raw_id(map);
        let bytes = writer.into_bytes();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.raw_id().unwrap(), Id::NULL);
        assert_eq!(reader.raw_id().unwrap(), map);
        let mut table = IdTable::default();
        table.add(&[Id::NULL, map]);
        let mut writer = Writer::with_ids(&table);
        writer.id(map);
        writer.id(Id::NULL);
        assert_eq!(writer.into_bytes(), [1, 0]);
    }

    #[test]
    fn strings_are_length_prefixed_and_bounded() {
        let mut writer = Writer::default();
        writer.string("soldier");
        let bytes = writer.into_bytes();
        assert_eq!(Reader::new(&bytes).string(7).unwrap(), "soldier");
        assert!(Reader::new(&bytes).string(6).is_err());
    }
}
