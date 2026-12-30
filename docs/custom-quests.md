# Custom quests

The server's own quests: reach a number of kills, wins and so on, and get a skin. Season 3 only. They are the first tab of Progression, QUESTS, and a popup appears when one is completed.

Everything about them is in `data/content/custom-quests.json`. **To change quests, edit that file and restart the server.** Players get the change the next time they start the game; they do not need a new client.

```json
{
  "enabled": true,
  "quests": [
    { "id": 8, "goal": "Get 25 kills with light machine guns", "statUid": "51BA9EBC62F6B7B40003BBDA90BACABF", "threshold": 25, "skin": "w_mod_skin_lmg004_line030" }
  ]
}
```

| Setting | Meaning |
|---|---|
| `enabled` | `false` turns all quests off and gives players the original menu; they keep progress and rewards |
| `id` | The quest's own number, 1 to 65535. Progress is stored under it, so never reuse a number for another quest |
| `goal` | The text players see |
| `statUid` | What is counted, see below |
| `threshold` | How often |
| `skin` | The reward: a name from `data/content/custom-quests/skins.json`, which lists every character and weapon skin with its title |

The server does not start with a mistake in the file; the message names the quest and the problem.

## What can be counted

| `statUid` | Counts |
|---|---|
| `D79337625B58BF7B00019D9CB2B2FBA0` | Kills |
| `ACDD50D4642D4EA50001E35FF5F3FC5F` | Headshot kills |
| `ACDD50D46448F95E0002BF027778421E` | Assists |
| `61060A6966C3BA640002C4931CC1B807` | Damage |
| `ACEDA4C5643962650002BEFCAB4E5D2D` | Healing |
| `D79337625C012FD500033044DBE0C31B` | Finished matches |
| `D79337625B74732E0001CEC8CEB30F91` | Won matches |
| `D79337625B870EC50002299CE963B4FF` | Finished matches with more kills than deaths |
| `51BA9EBC62F6B7910003B7AB746B5438` | Kills with assault rifles |
| `51BA9EBC62F6B7A20003B9C0D647BF32` | Kills with submachine guns |
| `51BA9EBC62F6B7B40003BBDA90BACABF` | Kills with light machine guns |
| `51BA9EBC62F6BB13000426FE4666F087` | Kills with marksman rifles |
| `51BA9EBC62F6BB280004298AFF8DB47A` | Kills with sniper rifles |
| `51BA9EBC62F6BAFA0004240CE569F023` | Kills with shotguns |
| `51BA9EBC62F6BBB000043A169558FE76` | Kills with pistols |

More are in `game/progression.rs` (`challenge_stat`, the class statistics) and in `data/content/progression.json` (`legacyChallenges`, `dailyChallenges`, badges).

## Progress

- Each quest counts from 0 for every player, separately from the lifetime statistics that the game's own challenges use. Kills made before the quest was added do not count.
- Progress is saved in the player's challenge state (`legacy.progress`) at the end of a match, or when the player leaves it early. During a match the client is sent the live count. Wins, finished matches, and damage, healing and assist totals are added when the match ends.
- The reward is given once, when the match in which the quest was completed ends or the player leaves it. If `threshold` is lowered below a player's progress, they get it after their next match.
- Owning the skin already does not complete the quest. A category unlocked for everyone under `[Unlocks]` makes its rewards meaningless.
- `reset-progression <profile> challenges` (or `all`) starts the quests over and takes back their rewards; `relock-challenges <profile>` takes back quest rewards the player has not earned.

## How the client gets them

1. The backend fills the prepared game files in `data/content/custom-quests/client-files.json` with the quests (`server/backend/src/quest-files.js`). `GET /revival/v1/server` names their game version and hash as `questFiles`; `GET /revival/v1/quest-files` returns them.
2. The launcher downloads them before it starts the game, once for each version, into its own folder. It accepts only the ten files quests need. If the download fails, the game starts without quests.
3. The client gives them to the game in place of its own files, in memory only. The game sees the quests as legacy challenge groups.

- A client without this feature, or a player whose game was already open when the quests changed, plays normally and does not see the new quests.
- `client-files.json` and `skins.json` are made from the game's assets by `analysis/custom-quests/server_data.py` of the development folder. New quests do not need that.

## Other servers

Only the main server's `custom-quests.json` counts; nothing has to be copied or restarted elsewhere.

| Server | How it gets the quests |
|---|---|
| Extension VPS, player-hosted match | With each player's progression, which the main server sends when a player enters a menu or match |
| Community node with `SyncProgression` | From Central with the heartbeat, within 30 seconds after Central restarted. Central counts progress and gives the rewards |
| Community node without `SyncProgression` | Has its own progression, so also its own `custom-quests.json` |
