# Badges

Season 3 has 74 badges. 73 of them, with 165 tiers, can be earned; Ancient Power (#62) has no item in the game to give.

## Where the rules come from

Ubisoft kept the requirements secret: the client shows only a number, a name and the thresholds, and its files hold neither a description nor the server's counting logic. No published list was found either. So:

- **Thresholds, names, numbers and items** are the game's own (`data/content/progression.json`).
- **What a badge counts** below is our rule, made from its name, artwork, thresholds and place in the list. The first 32 come in fours per faction; the last (or third) of each four has thresholds that fit the faction's ultimate, the others fit its abilities. If the real rule of a badge turns up, change it in `server/gameserver/src/game/badges.rs`.

*Total* adds up over all matches. *Match*, *life* and *use* keep the player's best single match, life or ability use. The server cannot always tell uses apart, so what happens within 10 seconds (3 for EMP and Lockout) counts as one use. Kills of bots count. A match left early counts, except for the badges judged at its end (Player Won, Best in Show, Space Commander, Showboater, High Roller, Vibing, Dirty Job).

## Factions

| # | Badge | Tiers | Counts |
| --- | --- | --- | --- |
| 35 | Match Burn | 1 | Cleaners: kill an enemy with burn damage |
| 33 | Final Destination | 1 | Cleaners: kill an enemy with fire or an ability after your own death |
| 34 | This is Fine | 1, 2, 3 | Cleaners: kills with one Incinerator Drone or Firebomb, use |
| 12 | Cleaning House | 5000, 7500, 10000 | Cleaners: damage with the Purifier, total |
| 55 | Healthy Snack | 3 | Libertad: teammates healed with one BioVida Boost or El Remedio, use |
| 39 | BFFs | 500, 750, 1000 | Healing done, total |
| 15 | Vital Signs | 10, 15, 20 | Libertad: times a teammate is healed (again after 10 s), match |
| 14 | Housecall | 1000, 1500, 2000 | Libertad: teammates healed with Médico Supremo, total |
| 57 | All-Seeing Eye | 1 | Echelon: have 3 enemies revealed at once |
| 40 | Fine Attire | 2, 4, 6 | Echelon: kills with the Digital Ghillie Suit on, or up to 3 s after, life |
| 56 | Surprise! | 1 | Echelon: a melee kill with the Digital Ghillie Suit |
| 16 | Silent & Deadly | 5, 7, 10 | Echelon: kills with the Sonar Goggles, total |
| 38 | Brick Wall | 500, 1000, 1500 | Damage your Mag Barrier stops, match |
| 37 | No Shade | 2, 3, 4 | Phantoms: Blitz Shield kills, match |
| 36 | Not Today | 500, 650, 800 | Damage your Blitz Shield stops, match |
| 13 | Home Defender | 1000, 2500, 5000 | Damage your Aegis stops, total |
| 59 | Blackout | 1 | DedSec: reach 3 enemies with one Lockout |
| 58 | Back at Ya | 1 | DedSec: a kill with a hijacked device |
| 17 | EMP Phone Home | 5, 10, 15 | DedSec: enemies Lockout reaches, total |
| 41 | Shiny | 5, 25, 50 | Devices hijacked, total |
| 60 | Ace in the Hole | 1 | GSK: kill an enemy caught in your Shock Wire with something else |
| 69 | Overloaded | 1, 2, 3 | Enemies who die by or in your Shock Wire, match |
| 18 | Wild Card | 5, 7, 10 | GSK: kills with the Flash Shield up, total |
| 61 | Deadly Toy | 2, 3, 4 | Projectiles your Active Defense System destroys, match |
| 42 | Big Buddy | 2, 4, 6 | Highwaymen: Scrap Turret kills, match |
| 43 | Party Popper | 2, 3, 4 | Highwaymen: kills with one M79, use |
| 19 | Road Work | 5000, 7500, 10000 | Highwaymen: damage with the Saw Launcher, total |
| 45 | Murder Bird | 2, 3, 4 | Assassins: kills with Eagle Vision, life |
| 44 | Deep Cut | 5, 25, 50 | Assassins: melee kills, total |
| 20 | No Mercy | 5, 7, 10 | Assassins: kills with the ultimate, total |
| 31 | Blow Out | 2, 3, 4 | Enemies one Cherry Bomb reaches, use |

## Modes

| # | Badge | Tiers | Counts |
| --- | --- | --- | --- |
| 8 | Cake Walk | 300, 1500, 2700 | Seconds taking, contesting or escorting an objective, total |
| 21 | Graveyard | 10, 50, 100 | Kills with an objective bonus, total |
| 22 | Instrumental | 3, 5, 7 | Captures, checkpoints, plants and defuses, match |
| 46 | Space Commander | 1 | Finish a match with its highest objective score |
| 47 | Camping Spot | 1 | 5 kills defending an objective, match |
| 48 | Steep Challenge | 1 | Crouch 3 times over an enemy you killed, within 8 s |
| 63 | Dirty Job | 1 | Contest an objective for 30 s, match |
| 64 | Vibing | 1 | Capture or escort an objective for 60 s, match |
| 65 | Landlord | 1 | Domination: your team holds every point and you captured one |
| 66 | Showboater | 1 | Finish a match with 20 kills |
| 67 | Concentrator | 1 | 5 headshot kills, life |
| 68 | High Roller | 1 | Win by at most 5 % of the score limit |
| 72 | No Traffic | 1 | Send the payload back, or plant or defuse a bomb |
| 73 | Infestation | 1 | Kill every enemy player at least once (3 or more), match |

## Weapons and play

| # | Badge | Tiers | Counts |
| --- | --- | --- | --- |
| 1 | Big Head | 10, 100, 500 | Headshot kills, total |
| 2 | Leg Up | 10, 100, 500 | Kills with a round to the leg, total |
| 3 | Owie | 10, 100, 500 | Point-blank kills (5 m), total |
| 4 | Long Flight | 10, 100, 500 | Longshot kills (30 m), total |
| 5 | On the Go | 10, 100, 500 | Hip-fire kills, total |
| 6 | Salty | 10, 100, 500 | Kills of the enemy who last killed you, total |
| 7 | Quick Flip | 10, 100, 500 | Kills of an enemy who hit you in the last 5 s, total |
| 9 | All Natural | 5, 25, 50 | Kills with a weapon without attachments, total |
| 10 | Loaded Out | 10, 100, 1000 | Kills with a fully fitted weapon (5 attachments, pistols 4), total |
| 11 | You're Welcome | 10, 50, 100 | Savior kills, total |
| 23 | On the Rocks | 10, 50, 100 | Kills while sliding, total |
| 24 | High Ground | 10, 50, 100 | Kills from at least 3 m above, total |
| 25 | Player Won | 5, 25, 50 | Matches won |
| 26 | Thin Skin | 10, 50, 100 | Kills with 25 health or less, total |
| 27 | Bone Collector | 1, 2, 3 | 2, 3 and 4 kills, each within 4 s of the last |
| 28 | What You Crave | 1 | Kills with 3 of primary, sidearm, melee, gadget and ability, life |
| 29 | Smoke Alarmist | 2, 5, 10 | Kills with you or the enemy in smoke, total |
| 30 | Ammo Saver | 1 | 3 kills without reloading or changing weapons |
| 32 | 404 Error | 2, 3, 4 | Enemies one EMP Grenade reaches, use |
| 49 | Sixth Sense | 1, 5, 10 | Kills while blinded, total |
| 50 | Post Mortal | 1, 5, 10 | Kills after your own death, total |
| 51 | Best in Show | 5, 25, 50 | Matches as MVP |
| 52 | Just Passing Through | 1 | A kill through cover |
| 53 | Monkey See | 1 | Kill the enemy who last killed you with the weapon they used |
| 54 | Leap Frog | 1 | A kill in mid-air |
| 70 | Dead Set | 1 | 15 kills in one life |
| 71 | High Beam | 1 | Kill a blinded enemy |
| 74 | On the Ball | 1 | 8 kills in one life |
