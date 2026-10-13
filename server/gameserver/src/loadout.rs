use anyhow::ensure;

use crate::protocol::Reader;
use crate::serializer::Id;

/// Read the normal-loadout selection consumed by the native profile handler.
/// S2: 1a6bcb0 / 2ad1790; S3: 1848000. Operation 4 uses this
/// prefix and ignores the following profile-item object. Other operations
/// have different semantics and do not start a Practice session.
pub fn selected(body: &[u8]) -> anyhow::Result<Option<Id>> {
    let mut r = Reader::new(body);
    if int(&mut r)? != 4 {
        return Ok(None);
    }
    let loadout = id(&mut r)?;
    int(&mut r)?; // Native field 40.
    int(&mut r)?; // Native field 52.
    id(&mut r)?; // Native field 56.
    id(&mut r)?; // Native field 72.
    let virtual_loadout = r.bytes(1)?[0] & 1 != 0;
    let category = int(&mut r)?;
    // Only the normal loadout confirmed in the captured Practice flow starts
    // gameplay; virtual/category-specific selections remain unsupported.
    ensure!(loadout != Id::NULL, "null selected loadout");
    Ok((!virtual_loadout && category == 0).then_some(loadout))
}

fn id(r: &mut Reader<'_>) -> anyhow::Result<Id> {
    let high = r.varint()?;
    let low = r.varint()?;
    Ok(Id { low, high })
}

fn int(r: &mut Reader<'_>) -> anyhow::Result<i32> {
    let v = u32::try_from(r.varint()?)?;
    Ok(((v >> 1) as i32) ^ -((v & 1) as i32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;

    fn captured() -> Vec<u8> {
        let text = include_str!("../test/fixtures/season2-selected-loadout.hex").trim();
        let wire = (0..text.len()).step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect::<Vec<_>>();
        protocol::parse_message(&wire).unwrap().body
    }

    #[test]
    fn captured_normal_selection_uses_raw_ids() {
        assert_eq!(selected(&captured()).unwrap(), Some(Id {
            high: 844462955212494,
            low: 17029637830952058408,
        }));
    }

    #[test]
    fn malformed_selection_prefix_cannot_start_gameplay() {
        let body = captured();
        // The native selected-loadout prefix ends after the category at byte 27.
        for length in 0..27 {
            assert!(selected(&body[..length]).is_err(), "length {length}");
        }
        let mut other = body;
        other[0] = 6; // Operation 3.
        assert_eq!(selected(&other).unwrap(), None);
    }
}
