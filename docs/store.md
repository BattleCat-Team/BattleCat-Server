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
  - A record holds its juice path at +0x00, the item UID at +0x80 and the store UID at +0x90.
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

- A player owns the store items in their inventory plus every category `server.ini [Unlocks]` unlocks for everyone. Nothing is owned by default.
- The host grants or revokes a whole category for one player on the panel's Players page; that writes or removes its items in the player's inventory. "Reset to default" empties the player's inventory and cosmetics (the profile's saves stay); "Delete player" removes the account with everything that refers to it.
- `server.ini [Developer] UnreleasedStoreItems=true` (`XD_UNRELEASED_STORE_ITEMS`) lets unreleased placeholders count; without it they are neither in the catalog nor owned.
- Equipped cosmetics are kept per player and client build: pose, player card, emoji pack and each character's preferred outfit (`outfit.<character GUID>`). A store item must be owned and belong to the slot's category; items that are no store items (defaults) pass. At join, a store item the player no longer owns falls back to the default.
- The UbiServices inventory lists the owned items.

The game server and the panel use the backend console (`XD_BACKEND_CONSOLE`, loopback `127.0.0.1:20098`; one command per line, `help` lists them). At join the game server asks for the player's owned store UIDs and cosmetics; once the player is ready it sends `ownedStoreItems` and confirms each cosmetic ([protocol.md](protocol.md#store-ownership)). A cosmetic request is confirmed only after the backend saved it.
