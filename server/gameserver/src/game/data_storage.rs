//! Native owner-scoped data storage, read by the game's existing HUD graphs.

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    Bool(bool),
    Int(i32),
    Float(f32),
    Text(&'a str),
    Id(Id),
}

pub struct Item<'a> {
    pub kind: i32,
    pub fields: &'a [(&'a str, Value<'a>)],
}

/// Updates the named properties, retaining the other native properties of each item.
pub fn update(build: &Build, owner: Id, items: &[Item<'_>], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write(&mut w, owner, items);
    w.into_message(build.events.data_storage)
}

fn write(w: &mut Writer<'_>, owner: Id, items: &[Item<'_>]) {
    w.uint(1);
    w.id(owner);
    w.uint(items.len() as u32);
    for item in items {
        w.int(item.kind);
        w.uint(item.fields.len() as u32);
        for &(name, value) in item.fields {
            w.string(name);
            match value {
                Value::Bool(value) => { w.byte(0); w.boolean(value); }
                Value::Int(value) => { w.byte(1); w.int(value); }
                Value::Float(value) => { w.byte(2); w.raw(&value.to_le_bytes()); }
                Value::Text(value) => { w.byte(5); w.string(value); }
                Value::Id(value) => { w.byte(6); w.id(value); }
            }
        }
    }
    w.boolean(false); // Merge these properties into the existing owner data.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn practice_storage_matches_both_original_encoders_decoders_and_validators() {
        let owner = Id::from_guid("025B3B6B644B359A00063AF9F0EC1157").unwrap();
        let target = Id::from_guid("00000000000100000000000100000000").unwrap();
        let classic = [("myIsPlayerInsideZone", Value::Bool(true)), ("myTTK", Value::Float(1.25)),
            ("myBulletsToKill", Value::Int(7)), ("myCurrentTargetUID", Value::Id(target))];
        let minigame = [("myButtonAction", Value::Text("UIScoreboardInGame"))];
        let mut w = Writer::default();
        write(&mut w, owner, &[Item { kind: 2, fields: &classic }, Item { kind: 3, fields: &minigame }]);
        assert_eq!(w.into_bytes(), fixture!("practice-storage-values-raw"));
    }
}
