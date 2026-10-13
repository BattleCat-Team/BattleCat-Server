//! Booleans share a byte across intervening fields; collections are limited to 0x2000.
//! Live IDs are table indices; raw IDs are high/low varints. Announce IDs before using them.

pub struct Writer {
    buf: Vec<u8>,
    bool_byte: usize,
    bool_bit: u8,
    ids: Option<IdTable>,
}

impl Default for Writer {
    fn default() -> Self {
        Self { buf: Vec::new(), bool_byte: 0, bool_bit: 8, ids: None }
    }
}

#[derive(Debug, Clone, Default)]
pub struct IdTable {
    ids: Vec<Id>,
}

impl IdTable {
    pub fn index(&self, id: Id) -> Option<u32> {
        self.ids.iter().position(|&known| known == id).map(|index| index as u32)
    }

    /// Announce the returned IDs in this order before sending events that reference them.
    pub fn add(&mut self, ids: &[Id]) -> Vec<Id> {
        let mut added = Vec::new();
        for &id in ids {
            if self.index(id).is_none() {
                self.ids.push(id);
                added.push(id);
            }
        }
        added
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Id {
    pub low: u64,
    pub high: u64,
}

impl Id {
    pub const NULL: Id = Id { low: 0, high: 0 };

    #[cfg(test)]
    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        let (low, high) = bytes.split_at(8);
        Id {
            low: u64::from_le_bytes(low.try_into().unwrap()),
            high: u64::from_le_bytes(high.try_into().unwrap()),
        }
    }

    /// Client GUID text lists the low qword before the high qword.
    pub fn from_guid(text: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(text.len() == 32, "a GUID is 32 hex digits");
        Ok(Id {
            low: u64::from_str_radix(&text[..16], 16)?,
            high: u64::from_str_radix(&text[16..], 16)?,
        })
    }

    #[cfg(test)]
    pub fn from_hex(text: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(text.len() == 32, "an ID is 32 hex digits");
        let mut bytes = [0u8; 16];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16)?;
        }
        Ok(Self::from_bytes(bytes))
    }
}

impl Writer {
    pub fn with_ids(ids: &IdTable) -> Self {
        Self { ids: Some(ids.clone()), ..Self::default() }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn uint(&mut self, value: u32) {
        crate::protocol::varint(u64::from(value), &mut self.buf);
    }

    pub fn int(&mut self, value: i32) {
        let zigzag = ((value << 1) ^ (value >> 31)) as u32;
        self.uint(zigzag);
    }

    pub fn u16(&mut self, value: u16) {
        self.uint(u32::from(value));
    }

    pub fn u64(&mut self, value: u64) {
        crate::protocol::varint(value, &mut self.buf);
    }

    pub fn i64(&mut self, value: i64) {
        self.u64(((value << 1) ^ (value >> 63)) as u64);
    }

    pub fn float(&mut self, value: f32) {
        assert!(value.is_finite(), "the client rejects non-finite floats");
        self.buf.extend_from_slice(&value.to_le_bytes());
    }

    pub fn id(&mut self, id: Id) {
        match &self.ids {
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

    pub fn empty(&mut self) {
        self.uint(0);
    }

    pub fn empties(&mut self, count: usize) {
        for _ in 0..count {
            self.empty();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zigzag_matches_native_writer() {
        let mut writer = Writer::default();
        for value in [0, 1, -1, -2, 12, 31] {
            writer.int(value);
        }
        assert_eq!(writer.into_bytes(), [0, 2, 1, 3, 24, 62]);
    }

    #[test]
    fn signed_clocks_use_the_native_64_bit_zigzag_format() {
        let mut writer = Writer::default();
        for value in [0, -1, 5439, i64::MIN, i64::MAX] {
            writer.i64(value);
        }
        let bytes = writer.into_bytes();
        let mut reader = crate::protocol::Reader::new(&bytes);
        for expected in [0, 1, 10878, u64::MAX, u64::MAX - 1] {
            assert_eq!(reader.varint().unwrap(), expected);
        }
        reader.finish().unwrap();
    }

    #[test]
    fn bools_pack_into_the_first_byte_of_a_group() {
        let mut writer = Writer::default();
        writer.boolean(false);
        writer.uint(0x7f);
        writer.boolean(true);
        for _ in 0..6 {
            writer.boolean(false);
        }
        writer.boolean(true); // ninth bool starts a new byte
        assert_eq!(writer.into_bytes(), [0b10, 0x7f, 1]);
    }

    #[test]
    fn id_writes_high_then_low() {
        let id = Id::from_hex("56e21b5682b61878c6306fa0b8070000").unwrap();
        assert_eq!(id, Id::from_guid("7818B682561BE256000007B8A06F30C6").unwrap());
        assert_eq!(id.low, 0x7818_b682_561b_e256);
        assert_eq!(id.high, 0x0000_07b8_a06f_30c6);
        let mut writer = Writer::default();
        writer.id(Id::NULL);
        assert_eq!(writer.into_bytes(), [0, 0]);
    }

    #[test]
    fn live_ids_are_table_indices() {
        let map = Id::from_hex("56e21b5682b61878c6306fa0b8070000").unwrap();
        let mut table = IdTable::default();
        assert_eq!(table.add(&[Id::NULL, map, Id::NULL]), [Id::NULL, map]);
        assert_eq!(table.add(&[map]), []);
        let mut writer = Writer::with_ids(&table);
        writer.id(map);
        writer.id(Id::NULL);
        assert_eq!(writer.into_bytes(), [1, 0]);
    }
}
