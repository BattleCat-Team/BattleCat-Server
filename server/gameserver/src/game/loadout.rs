//! Profile operations sent by the faction/loadout menu.

use anyhow::ensure;

use crate::wire::{Id, Reader};

/// Operation 4 selects a loadout; its prefix is followed by a profile-item object the
/// native handler ignores (S2: 1a6bcb0 / 2ad1790; S3: 1848000).
const SELECT_LOADOUT: i32 = 4;
/// Operation 3, sent with the same prefix when the loadout changes during play; the client
/// then shows "Changes apply on respawn".
const SELECT_FOR_RESPAWN: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Now(Id),
    OnRespawn(Id),
}

/// Returns the selected normal loadout, or None for any other operation. Only normal
/// selections (as in the captured Practice flow) start gameplay; virtual and
/// category-specific selections remain unsupported.
pub fn selected(body: &[u8]) -> anyhow::Result<Option<Selection>> {
    let mut r = Reader::new(body);
    let operation = r.int()?;
    if operation != SELECT_LOADOUT && operation != SELECT_FOR_RESPAWN {
        return Ok(None);
    }
    let loadout = r.raw_id()?;
    r.int()?; // Native field 40.
    r.int()?; // Native field 52.
    r.raw_id()?; // Native field 56.
    r.raw_id()?; // Native field 72.
    let virtual_loadout = r.boolean()?;
    let category = r.int()?;
    ensure!(loadout != Id::NULL, "null selected loadout");
    let selection = if operation == SELECT_LOADOUT { Selection::Now(loadout) } else { Selection::OnRespawn(loadout) };
    Ok((!virtual_loadout && category == 0).then_some(selection))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Message;

    fn captured() -> Vec<u8> {
        Message::parse(&fixture!("season2-selected-loadout")).unwrap().body
    }

    #[test]
    fn captured_normal_selection_uses_raw_ids() {
        let assault = Id { high: 844462955212494, low: 17029637830952058408 };
        assert_eq!(selected(&captured()).unwrap(), Some(Selection::Now(assault)));
    }

    #[test]
    fn captured_change_during_play_applies_on_respawn() {
        let body = Message::parse(&fixture!("season2-respawn-loadout")).unwrap().body;
        let smg = Id::from_guid("EC556D615F737E320003002F9517F25E").unwrap();
        assert_eq!(selected(&body).unwrap(), Some(Selection::OnRespawn(smg)));
    }

    #[test]
    fn malformed_selection_prefix_cannot_start_gameplay() {
        let body = captured();
        // The native selected-loadout prefix ends after the category at byte 27.
        for length in 0..27 {
            assert!(selected(&body[..length]).is_err(), "length {length}");
        }
        let mut other = body;
        other[0] = 10; // Operation 5.
        assert_eq!(selected(&other).unwrap(), None);
    }
}
