/// 128-bit asset or entity ID. Raw wire order is high then low varint; client GUID text
/// lists the low qword first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Id {
    pub low: u64,
    pub high: u64,
}

impl Id {
    pub const NULL: Id = Id { low: 0, high: 0 };

    pub fn from_guid(text: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(text.len() == 32, "a GUID is 32 hex digits");
        Ok(Id { low: u64::from_str_radix(&text[..16], 16)?, high: u64::from_str_radix(&text[16..], 16)? })
    }

    pub fn to_guid(self) -> String {
        format!("{:016X}{:016X}", self.low, self.high)
    }
}

/// Data files write IDs as 32-digit GUIDs.
impl serde::Serialize for Id {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_guid())
    }
}

impl<'de> serde::Deserialize<'de> for Id {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Id::from_guid(&text).map_err(serde::de::Error::custom)
    }
}

/// Live events reference IDs by their index in this per-connection table. Announce new
/// entries (an ID-table event) before sending an event that references them.
#[derive(Debug, Clone, Default)]
pub struct IdTable {
    ids: Vec<Id>,
    by_id: std::collections::HashMap<Id, u32>,
}

impl IdTable {
    /// The index the next added ID receives.
    pub fn next_index(&self) -> u32 {
        u32::try_from(self.ids.len()).expect("ID table length")
    }

    pub fn index(&self, id: Id) -> Option<u32> {
        self.by_id.get(&id).copied()
    }

    /// Returns the IDs that were not known yet, in the order they must be announced.
    pub fn add(&mut self, ids: &[Id]) -> Vec<Id> {
        let mut added = Vec::new();
        for &id in ids {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.by_id.entry(id) {
                let index = u32::try_from(self.ids.len()).expect("ID table length");
                entry.insert(index);
                self.ids.push(id);
                added.push(id);
            }
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_text_lists_the_low_qword_first() {
        let id = Id::from_guid("7818B682561BE256000007B8A06F30C6").unwrap();
        assert_eq!(id, Id { low: 0x7818_b682_561b_e256, high: 0x0000_07b8_a06f_30c6 });
        assert_eq!(id.to_guid(), "7818B682561BE256000007B8A06F30C6");
        assert!(Id::from_guid("7818B682").is_err());
    }

    #[test]
    fn table_announces_each_id_once_in_order() {
        let map = Id { low: 7, high: 9 };
        let mut table = IdTable::default();
        assert_eq!(table.add(&[Id::NULL, map, Id::NULL]), [Id::NULL, map]);
        assert_eq!(table.add(&[map]), []);
        assert_eq!((table.index(Id::NULL), table.index(map)), (Some(0), Some(1)));
    }
}
