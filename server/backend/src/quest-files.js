// The game files that show the server's quests, made from custom-quests.json and the prepared game files in
// custom-quests/client-files.json. The launcher downloads them before it starts the game, and the client puts them
// in place of the game's own in memory.
import { createHash } from "node:crypto";
import { gzipSync } from "node:zlib";
import buildPolicy from "./build-policy.cjs";
import { importQuests, loadCustomQuests, loadQuestTemplates, questUid } from "./custom-quests.js";

const SIZES = [1, 2, 4, 5];

function readNumber(bytes, at, signed) {
  const size = SIZES[bytes[at] & 3];
  if (size === 5) return [bytes.readUInt32LE(at + 1), at + 5];
  if (signed) return [(bytes.readIntLE(at, size) >> 2) >>> 0, at + size];
  return [bytes.readUIntLE(at, size) >>> 2, at + size];
}

function writeNumber(value, signed) {
  const number = signed ? value | 0 : value;
  for (const [tag, size] of [[0, 1], [1, 2], [2, 4]]) {
    const limit = 2 ** (8 * size - (signed ? 3 : 2));
    if (number >= limit || number < (signed ? -limit : 0)) continue;
    const bytes = Buffer.alloc(size);
    if (signed) bytes.writeIntLE(number * 4 + tag, 0, size); else bytes.writeUIntLE(number * 4 + tag, 0, size);
    return bytes;
  }
  const bytes = Buffer.alloc(5, 3);
  bytes.writeUInt32LE(value >>> 0, 1);
  return bytes;
}

const VALUE_WORDS = [0, 1, 2, 1, 1, 4, 4, 3, 3, 2, 2, 4, 4, 4]; // By kind; kind 0 is a list or table.
const GUID = 11 << 1;
const guidWords = (guid) => [8, 0, 24, 16].map((at) => Number.parseInt(guid.slice(at, at + 8), 16));
const sameWords = (a, b) => a.length === b.length && a.every((word, index) => word === b[index]);

/// Snowdrop's binary graph format (BV2, version 4): a table of strings and a table of values that name each other by number.
export function parseLayout(bytes) {
  if (bytes.toString("latin1", 0, 4) !== "\xffBV2") throw new Error("not a BV2 layout");
  let at = 4;
  const next = (signed = false) => { const [value, end] = readNumber(bytes, at, signed); at = end; return value; };
  if (next() !== 4) throw new Error("unknown BV2 version");
  const [stringCount, valueCount, indexed, wordCount, root] = [next(), next(), next(), next(), next(true)];
  const lengths = Array.from({ length: stringCount }, () => next());
  const strings = lengths.map((length) => {
    const text = bytes.toString("utf8", at, at + (length >>> 1));
    at += (length >>> 1) + 1;
    return { text, key: length & 1 };
  });
  const words = Array.from({ length: wordCount }, () => next(true));
  let used = 0;
  const values = Array.from({ length: valueCount }, () => {
    const type = next();
    const size = type >>> 1 === 0 ? 2 + words[used] + 2 * words[used + 1] : VALUE_WORDS[type >>> 1];
    used += size;
    return { type, words: words.slice(used - size, used) };
  });
  if (at !== bytes.length || used !== wordCount) throw new Error("damaged BV2 layout");
  return { indexed, root, strings, values };
}

function writeLayout({ indexed, root, strings, values }) {
  const texts = strings.map(({ text }) => Buffer.from(text));
  const words = values.flatMap((value) => value.words);
  return Buffer.concat([Buffer.from("\xffBV2", "latin1"), ...[4, strings.length, values.length, indexed, words.length].map((value) => writeNumber(value)),
    writeNumber(root, true), ...texts.map((text, index) => writeNumber(text.length * 2 + strings[index].key)),
    ...texts.flatMap((text) => [text, Buffer.alloc(1)]), ...words.map((word) => writeNumber(word, true)), ...values.map(({ type }) => writeNumber(type))]);
}

/// Makes room for `count` values at `at`. Values name others by number: token (number + 3) * 4 + 3.
function insertValues(layout, at, count) {
  const move = (token) => ((token & 3) === 3 && token >>> 2 >= at + 3 ? (token + count * 4) >>> 0 : token);
  for (const value of layout.values)
    if (value.type >>> 1 === 0) value.words = value.words.map((word, index) => (index < 2 ? word : move(word)));
  layout.root = move(layout.root);
  layout.values.splice(at, 0, ...Array.from({ length: count }, () => null));
}

/// Puts the quests' groups and pictures in the layout's placeholder lists.
export function fillLayout(bytes, placeholders, quests) {
  const layout = parseLayout(bytes);
  const { strings, values } = layout;
  const replaceList = (placeholder, tokens) => {
    const list = values.find(({ type, words }) => type >>> 1 === 0 && sameWords(words, [1, 0, placeholder]));
    if (!list) throw new Error("the layout has no list for its placeholder");
    list.words = [tokens.length, 0, ...tokens];
  };
  const picture = strings.findIndex(({ text }) => text === placeholders.picture);
  if (picture >= 0) {
    const numbers = new Map();
    for (const { skin } of quests) {
      if (numbers.has(skin.picture)) continue;
      const number = numbers.size ? strings.length : picture;
      strings[number] = { text: skin.picture, key: 0 };
      numbers.set(skin.picture, number);
    }
    replaceList(picture * 8 + 2, quests.map(({ skin }) => numbers.get(skin.picture) * 8 + 2));
  }
  const group = values.findIndex(({ type, words }) => type === GUID && sameWords(words, guidWords(placeholders.groupUid)));
  if (group >= 0) {
    // The game reads the values in order: the groups must come before the list that names them.
    insertValues(layout, group + 1, quests.length - 1);
    quests.forEach(({ groupUid }, index) => { values[group + index] = { type: GUID, words: guidWords(groupUid) }; });
    replaceList((group + 3) * 4 + 3, quests.map((_, index) => (group + index + 3) * 4 + 3));
  }
  return writeLayout(layout);
}

function questTexts({ id, goal, threshold, statUid, skin }) {
  const uid = (part) => questUid(id, part);
  const text = (part, value) => `"enabled = true, guid = #${uid(part)}, lineVersion = 1, text = \\"${value}\\""`;
  const name = `bc_custom_quest_${String(id).padStart(3, "0")}`;
  return {
    includes: `include "${skin.path}"\n`,
    rewards: `
RewardSecondaryStoreItem ${name}_reward < uid=${uid(1)} >
{
	myRewardOnce TRUE
	myRewardItem
	{
		${skin.kind} "New ${skin.kind} (0)" < uid=${uid(2)} > = ${skin.name} ${skin.uid}
	}
}
`,
    // The client only shows the progress it is sent, so every quest names the same statistic of the game here.
    challenges: `
ChallengeDefinition "${name} Def" < uid=${uid(3)} >
{
	myUIName ${text(4, goal)}
	myDescription ${text(5, goal)}
	myGameplayStatistic < uid=${uid(6)} > = "[Weapon] [Assault] Longshot" D00ECC62634D89950004910CD7410348
}

LegacyChallenge "${name} Challenge" < uid=${uid(7)} >
{
	myChallengeDefinition < uid=${uid(8)} > = "${name} Def" ${uid(3)}
	myThreshold ${threshold}
}

BaseChallengeGroup "${name} Group" < uid=${uid(9)} >
{
	myCategory Legacy
	myUIName ${text(10, skin.title)}
	myRewards
	{
		RewardSecondaryStoreItem "New RewardSecondaryStoreItem (0)" < uid=${uid(11)} > = ${name}_reward ${uid(1)}
	}
	myChallengesMustBeCompletedInOrder FALSE
	myChallengeInstances
	{
		ChallengeInstance "New ChallengeInstance (0)"
		{
			myChallenge < uid=${uid(12)} > = "${name} Challenge" ${uid(7)}
		}
	}
}
`,
    references: `\t\t\tBaseChallengeGroup ${name} < uid=${uid(13)} > = "${name} Group" ${uid(9)}\n`,
  };
}

/// {asset path: contents} for the client.
export function buildQuestFiles(quests, templates) {
  const texts = quests.map(questTexts);
  return Object.fromEntries(Object.entries(templates.files).map(([path, { text, layout }]) => [path, layout
    ? fillLayout(Buffer.from(layout, "base64"), templates, quests)
    : Buffer.from(text.replace(/@(includes|rewards|challenges|references)@/gu, (_, part) => texts.map((quest) => quest[part]).join("")).replaceAll("\n", "\r\n"))]));
}

/// What the launcher asks for: `info` is part of the server's description, `body` the reply with the files. Null without quests.
export function createQuestFiles(quests = loadCustomQuests(), templates = loadQuestTemplates()) {
  const build = buildPolicy.BUILDS.find(({ codec }) => codec === templates.codec);
  if (!quests.length || !build) return null;
  const files = Object.entries(buildQuestFiles(quests, templates)).map(([path, contents]) => ({ path, data: gzipSync(contents).toString("base64") }));
  const body = Buffer.from(JSON.stringify({ files }));
  return { info: { build: build.appBuildId, sha256: createHash("sha256").update(body).digest("hex") }, body };
}

/// The files for this server's players at any moment. On a community node with synced progression Central counts and
/// rewards the quests, so players see Central's, from the latest heartbeat.
export function createQuestSource(federationClient, logger) {
  const own = createQuestFiles();
  let mirrored = { key: "", files: null };
  return () => {
    if (!federationClient?.effectiveSync?.progression) return own;
    const quests = federationClient.state.progressionPolicy?.quests ?? [];
    const key = JSON.stringify(quests);
    if (key !== mirrored.key) {
      mirrored = { key, files: null };
      try {
        mirrored.files = createQuestFiles(importQuests(quests));
        logger?.info?.("federation.quests_synced", { quests: quests.length });
      } catch (error) {
        logger?.warn?.("federation.quests_sync_failed", { message: error.message });
      }
    }
    return mirrored.files;
  };
}
