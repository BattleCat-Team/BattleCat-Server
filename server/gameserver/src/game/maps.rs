//! Map descriptor IDs by name; GUID text lists the low qword first.

use anyhow::Context;

use crate::wire::Id;

pub const MAPS: &[(&str, &str)] = &[
    ("level_frontend", "7818B682561BE256000007B8A06F30C6"),
    ("bc_frontend", "4F163D6C5F4EF4320002F198D055DBDC"),
    ("ubermap_alpha", "3668D4135E956C9F00031B698F4DFE2F"),
    ("ubermap_beta", "1246CAC96373D7F60004B07352021EB0"),
    ("ubermap_dev", "71D852A85FB2F6030004321A380434F7"),
];

/// The client's default world. level_frontend is a sentinel the loading monitor rejects
/// as a world map; the main menu world is bc_frontend.
pub const DEFAULT: &str = "ubermap_alpha";

/// Accepts a known map name or a 32-digit GUID.
pub fn resolve(name_or_guid: &str) -> anyhow::Result<Id> {
    let guid = MAPS.iter().find(|(name, _)| *name == name_or_guid).map_or(name_or_guid, |(_, guid)| guid);
    Id::from_guid(guid).context("unknown map; use a map name or a 32-digit GUID")
}

#[cfg(test)]
pub fn id(name: &str) -> Id {
    resolve(name).unwrap()
}

#[cfg(test)]
mod tests {
    #[test]
    fn maps_resolve_by_name_or_guid() {
        assert_eq!(super::id("bc_frontend"), super::id("4F163D6C5F4EF4320002F198D055DBDC"));
        assert!(super::resolve("no_such_map").is_err());
    }
}
