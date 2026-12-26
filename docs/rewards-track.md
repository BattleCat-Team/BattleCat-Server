# Rewards track

The game's battle pass screen as a free track: players earn XP and get an item at each tier. Season 3 only. Everything comes from the server; the client needs no change.

## Configuring it

The panel's **Rewards track** page edits everything below. It saves to `rewards-track.json` in the server's data folder (`[Backend] DataDirectory`, next to the accounts), so updates of the server keep it. Without that file the server uses `server/backend/config/rewards-track.json`. Changes to either file apply without a restart; a file with mistakes is reported (page, log event `rewards_track.invalid_config`) and the last valid one stays in force.

```json
{
 "enabled": true,
 "xp": { "playerXp": 1, "dailyChallenges": 1, "perMatch": 0, "perWin": 0 },
 "tracks": [
  { "id": "chapter-1", "name": "Chapter 1", "xpPerTier": 5000, "tiers": [
   { "rewards": [{ "item": "player_card_0021" }] },
   { "xp": 8000, "rewards": [{ "item": "B338950664AC6EF2000109E352DE1D6F" }, { "item": "41923D23FF2FF84EF001EC208D607E8D", "quantity": 3 }] }
  ] },
  { "id": "winter", "name": "Winter event", "startsAt": "2027-01-10T00:00:00Z", "endsAt": "2027-02-01T00:00:00Z", "xpPerTier": 2000, "tiers": [] }
 ]
}
```

| Setting | Meaning |
|---|---|
| `enabled` | `false` hides the screen and stops XP; also possible for one track |
| `xp.playerXp`, `xp.dailyChallenges` | Share of a match's player XP and of the daily challenges' XP that counts (0–100) |
| `xp.perMatch`, `xp.perWin` | XP added for each finished match and each win |
| `id` | The name players' progress is stored under. Keep it once players have XP in the track |
| `startsAt`, `endsAt` | Optional. The track is open between them; players keep what they earned |
| `xpPerTier`, a tier's `xp` | Cost of each tier, and a different cost for one tier |
| `rewards` | Up to 4 per tier: `item`, optional `quantity` (XP boosters), `name` (shown instead of the item's), `note` (for yourself) |

`item` is a store UID, an item UID or the item's file name in the game when only one item has it. Weapon skins, outfits, player cards, poses, emoji packs, emojis, reticles, badges, weapons, characters, factions and XP boosters all work. Items everyone has and unreleased items (without `UnreleasedStoreItems`) are refused. Giving an item in the track does not lock it: a category unlocked for everyone under `[Unlocks]` is still unlocked, so remove it there for its rewards to mean something.

A player works on one track at a time: an open track with dates first, then the others from top to bottom. XP a finished track does not need goes to the next one. A reward added to a tier players already passed is given at their next join; one a host revoked stays away.

The shipped file spreads the 667 cosmetics that no challenge, mastery level or Prestige gives over 13 chapters of 51 or 52 tiers, except the single-colour weapon skins. `node tools/make-rewards-track.mjs [tiers per chapter] [XP per tier]` writes it again.

## Console

Backend console: `rewards-track`, `rewards-items`, `rewards-track-save <JSON>`, `rewards-track-default`, `rewards-status <profile>`, `grant-rewards-xp <profile> <amount>` and `reset-progression <profile> rewards`, which also takes back what the track gave (as `reset-progression <profile> all` does).

## How it reaches the client

- Menu switches `battlePass` and `battlepassAsRewardsTrack` (`rewardsTrackSwitches` in `build.json`), only while a track is open.
- `GET …/battlepasses/seasons` and `GET profiles/…/battlepasses/seasons` (`ubiservices/battlepass.js`). `bankableTiers` must be an object; a list keeps the client loading.
- The current tier is the owned quantity of the season's `progressionItemId` divided by `tiersInterval`. The client ignores `customTierInterval`, so a track with unequal costs is sent as percents of a tier.
- Season 3's catalog items have type `content` and `obj.uid`, the item UID. Without them a reward has no name or preview.
- Reward images are downloaded from `/revival/items/<hash>/<file>` and kept by the client under that address. `tools/build-item-icons.py` (tools repository) makes them. The client never finishes loading images whose longer side is under 256 pixels. Player cards and poses use the client's own art.
- The client asks for the track once, when the game starts. XP and rewards update after each match, but the next chapter or an edited track appears after a restart of the game.
- A track without dates is shown as ending in 9999 days: the client has no text for one without an end.
