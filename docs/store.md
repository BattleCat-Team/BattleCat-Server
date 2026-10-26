# Store items and ownership

Cosmetics, characters, factions, weapons and boosters are UbiServices store items. The menu shows an item as owned when the player's inventory names it.

## Store items

- Each item's juice data (`.mitem`, `.mcosmetic`, `.mfaction`, …) has a `SecondaryStoreItem` component whose `mySecondaryStoreInfo.myStoreUID` (Snowdrop UID, 32 hex digits) names its store item.
- `data/builds/<build>/store-items.json` lists them per client build: store UID, item UID, category, juice path and English name. The category follows from the juice path (`CATEGORIES` in `tools/dump-store-items.py`). Each build gets its own list; the 1350 items both builds have use the same store and item UIDs.
- The tool marks unreleased content `"unreleased": true` (S2: 145 items, S3: 189). Owned, it shows up as empty or unnamed tiles.
  - Placeholders without a store image have 0 at record +0xBC, where released items have a value (S2: 30 unnamed future emoji packs, their emojis, a few badges and weapon skins).
  - Items whose English name is still a placeholder ("TEMP - Liquid Amber - ACR - Name", "TEMPORARY: Badge 015 …") were not released in that build either; S3's TEMP emoji packs have images.
- The data sits in the `hunter/*.sdfdata` archives, for which there is no unpacker yet. `tools/dump-store-items.py` reads it from a running client instead (read-only). It takes several minutes.
  - The client keeps a registry of 24-byte entries: store UID (high, low qword) and a record pointer.
  - A record holds its juice path at +0x00, the item UID at +0x80, the store UID at +0x90 and `myIsDefault` at +0xB8. The extractor records a true flag as `"default": true`. S3 has been read; the S2 catalog still needs this metadata refreshed from its own client.
  - A weapon skin object points at its record (+0x08) and starts its name at +0x10. Other item classes keep other data there; their names came from the localization table by hand.
  - Localization entries are 0x38 bytes: the GUID twice, the line version (32 bits; other data follows) and a 16-byte string at +0x28. When the top byte of the string's second qword is 1, the string is a heap pointer and length; otherwise up to 15 inline characters.

## Catalog and inventory

- `GET /v1/spaces/{space}/items/all` and `offers/all` return `compressedItems`/`compressedOffers` (base64 gzip of `{"items": [...]}`), `lastModified`, `sha256` and `md5` of the uncompressed JSON.
- The SDK's item parser requires `itemId` (UUID string), `spaceId` (the game's space), `type` (`Durable` or `Consumable`), `nameId`, `duration` (number or null), `revision`, `lastModified`, `tags`, `localizations`, `assets` and `obj` (object or null). `maximumQuantity` and the visibility dates are optional.
- `GET /v1/profiles/{id}/inventory?spaceId=…` returns `{"items": [...]}`; every inventory field is optional. The backend sends `itemId`, `spaceId`, `profileId`, `quantity` and `lastModified`.
- The client parses item IDs as Windows GUIDs (first three groups little-endian) and compares the bytes with `myStoreUID` as it lies in memory (high, then low qword, little-endian). Store UID `071A892D671A9BB30002BAC9AB3B4207` is item `671a9bb3-892d-071a-0742-3babc9ba0200`. Dead end: the plain `8-4-4-4-12` split of the 32 digits leaves every item locked.
- The ownership checks are feature switches the menu WorldInfo enables (see [protocol.md](protocol.md#main-menu)); the backend sends them as base switches too.

## Ownership and equipped cosmetics

The backend keeps them per player, as UbiServices did (`server/backend/src/inventory.js`, tables `inventory` and `cosmetics` in `accounts.sqlite`):

- A player's explicit store inventory contains their grants plus every category `server.ini [Unlocks]` unlocks for everyone. No extra items are granted by default. Native `myIsDefault` items can be used without an inventory grant; revoking grants does not remove that native access.
- The host grants or revokes a whole category for one player on the panel's Players page; that writes or removes its items in the player's inventory. "Reset to default" empties the player's inventory and cosmetics (the profile's saves stay); "Delete player" removes the account with everything that refers to it.
- `server.ini [Developer] UnreleasedStoreItems=true` (`XD_UNRELEASED_STORE_ITEMS`) lets unreleased placeholders count; without it they are neither in the catalog nor owned.
- Equipped cosmetics are kept per player and client build: pose, player card, emoji pack and each character's preferred outfit (`outfit.<character GUID>`). A store item must be granted or natively default and belong to the slot's category; items that are no store items pass. At join, an unavailable item falls back to the default.
- Custom loadouts are kept in the player's profile, per client build (`loadouts` in SQLite). Menu, Practice and matches use the same saved slots; no world or game mode owns a separate set. The player edits their contents. The build profile supplies the slot count and initial equipment. Edits are saved before confirmation; referenced store items must be owned, except for the build's initial equipment. Revoking ownership makes a saved loadout with those items fall back to the initial equipment at the next join. Reset and delete include loadouts.
- WorldInfo carries the complete custom slots before player construction, with stable profile-local UIDs derived from slot indices. Selection resolves those UIDs; a world change keeps the same slots and IDs. Post-join confirmations only edit existing slots.
- Each loadout keeps separate weapon setups (`loadout_weapons`, keyed by profile, build, loadout index, Primary/Secondary and weapon UID). Selecting another weapon restores its own attachments, keyed mods and render path; a weapon without a usable saved setup starts empty. Copy/paste carries its explicit contents. Saving the active loadout and its weapon setups is atomic, with at most 64 weapons per slot. Existing profiles seed this table from their active equipment; reset and delete remove the saved setups too.
- A weapon has one selected skin. A later WeaponSkins item replaces the previous one and removes its keyed mods, preserving physical attachments and the other weapon. Previously saved duplicate skins are repaired at load without resetting the profile; inactive weapon setups are repaired before restoration too.
- Attachment additions append in the native profile operation too. The backend keeps the last attachment per uniquely resolved socket from `data/content/weapons/attachments.json`, removing the replaced attachment's keyed mods. Existing active and saved weapon setups are repaired the same way. Confirmations send the full accepted contents when normalization changes them; the game server still rejects unresolved sockets and conflicting grants.
- The UbiServices inventory lists the owned items.

The game server and the panel use the backend console (`XD_BACKEND_CONSOLE`, loopback `127.0.0.1:20098`; one command per line, `help` lists them). At join the game server asks for the player's owned store UIDs and cosmetics; once the player is ready it sends `ownedStoreItems` and confirms each cosmetic ([protocol.md](protocol.md#store-ownership)). A cosmetic request is confirmed only after the backend saved it.

`loadout <profile> <appBuildId> <index> <edit|primary|secondary> <JSON>` saves a custom loadout and returns its accepted contents. `primary`/`secondary` select that weapon's saved setup; `edit` preserves the supplied contents for attachment edits, renames and paste. The index and JSON structure are bounded; the last argument preserves spaces in names. The game server uses the returned contents for its confirmation and Practice inventory. Weapons whose gameplay data has not been measured cannot be granted yet.
