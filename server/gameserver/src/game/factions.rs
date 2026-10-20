//! Season 2 faction and character data, read from the client's game database. Hosts may edit
//! the files: sdk/data/season2/factions.json lists each faction's selectable abilities and its
//! ultimate, sdk/data/season2/characters.json each character's faction and default outfit.

use std::collections::HashMap;
use std::sync::LazyLock;

use anyhow::Context;
use serde_json::Value;

use crate::wire::Id;

/// The abilities a faction offers (skill slot 3, one is chosen) and its ultimate (slot 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Faction {
    pub abilities: Vec<Id>,
    pub ultimate: Id,
}

impl Faction {
    /// The requested ability when this faction offers it, otherwise its first ability.
    pub fn ability(&self, requested: Id) -> Option<Id> {
        self.abilities.iter().copied().find(|&ability| ability == requested).or(self.abilities.first().copied())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Character {
    pub faction: i32,
    /// The default outfit item: confirm its selection (FactionUpdate kind 7), then grant/equip it.
    pub default_outfit: Option<Id>,
}

static FACTIONS: LazyLock<HashMap<i32, Faction>> = LazyLock::new(|| {
    parse_factions(include_str!("../../../../sdk/data/season2/factions.json")).expect("Season 2 faction data")
});

static CHARACTERS: LazyLock<HashMap<Id, Character>> = LazyLock::new(|| {
    parse_characters(include_str!("../../../../sdk/data/season2/characters.json")).expect("Season 2 character data")
});

fn id(value: &Value) -> anyhow::Result<Id> {
    Id::from_guid(value["id"].as_str().context("id")?)
}

fn parse_factions(text: &str) -> anyhow::Result<HashMap<i32, Faction>> {
    let data: Value = serde_json::from_str(text)?;
    data["factions"].as_array().context("factions")?.iter().map(|faction| {
        let enum_value = i32::try_from(faction["faction"].as_i64().context("faction enum")?)?;
        let abilities = faction["abilities"].as_array().context("abilities")?.iter().map(id).collect::<anyhow::Result<_>>()?;
        Ok((enum_value, Faction { abilities, ultimate: id(&faction["ultimate"])? }))
    }).collect()
}

fn parse_characters(text: &str) -> anyhow::Result<HashMap<Id, Character>> {
    let data: Value = serde_json::from_str(text)?;
    data["characters"].as_array().context("characters")?.iter().map(|character| {
        let faction = i32::try_from(character["faction"].as_i64().context("character faction")?)?;
        let outfit = &character["defaultOutfit"];
        let default_outfit = if outfit["id"].is_null() { None } else { Some(id(outfit)?) };
        Ok((id(character)?, Character { faction, default_outfit }))
    }).collect()
}

pub fn faction(faction: i32) -> Option<&'static Faction> {
    FACTIONS.get(&faction)
}

pub fn character(character: Id) -> Option<&'static Character> {
    CHARACTERS.get(&character)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(text: &str) -> Id {
        Id::from_guid(text).unwrap()
    }

    #[test]
    fn faction_data_matches_the_live_client() {
        // Read from the client and live-applied 2026-10-15: Cleaners (faction 0) with drone
        // strike in skill slot 3 and the flamethrower ultimate in slot 4.
        let cleaners = faction(0).unwrap();
        let drone_strike = guid("2736EF8C5DA75D6200032CAD1A5EE460");
        assert_eq!(cleaners.ultimate, guid("EBE060C25ED6282300033CB8C360A908"));
        assert_eq!(cleaners.ability(drone_strike), Some(drone_strike));
        // An ability of another faction falls back to this faction's first one.
        let barrier = guid("2736EF8C5E72F0C50003224BF99271FD");
        assert_eq!(faction(8).unwrap().ability(barrier), Some(barrier));
        assert_eq!(cleaners.ability(barrier), Some(drone_strike));
        assert!(faction(18).is_none(), "18 is the client's 'no faction' value");
    }

    #[test]
    fn characters_name_their_faction_and_default_outfit() {
        // Fac001_Char016 (Cleaners) wears player_gear_fac001_char016_var001 by default.
        let char016 = character(guid("75CD3A246160DE670002FE2E1349B63B")).unwrap();
        assert_eq!(char016.faction, 0);
        assert_eq!(char016.default_outfit, Some(guid("75CD3A246164C60A0002FE07D651E680")));
        assert!(CHARACTERS.values().all(|character| faction(character.faction).is_some()
            || character.default_outfit.is_none()), "every playable character belongs to a listed faction");
    }
}
