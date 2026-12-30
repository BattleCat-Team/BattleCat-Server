// The server's own quests: a statistic to reach for a skin (data/content/custom-quests.json, see
// docs/custom-quests.md). The client shows them as legacy challenge groups.
import fs from "node:fs";
import path from "node:path";
import buildPolicy from "./build-policy.cjs";

const TEXT = /^[^"\\{}<>\p{C}]{1,120}$/u; // Goes into the game's own text files as it is.
const read = (file) => JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content", file), "utf8"));

/// The UID of one part of a quest; the game server derives the group (9) and the challenge (7) the same way.
export const questUid = (id, part) =>
  `B47C7E57C0DE00030002C5${id.toString(16).padStart(4, "0")}0000${part.toString(16).padStart(2, "0")}`.toUpperCase();

/// Checks the file's quests and adds what follows from their number and skin; `skins` is custom-quests/skins.json.
export function parseCustomQuests({ enabled, quests }, skins) {
  if (typeof enabled !== "boolean" || !Array.isArray(quests)) throw new Error("custom quests: expected { enabled, quests }");
  const seen = new Set();
  const parsed = quests.map((quest, index) => {
    const fail = (problem) => { throw new Error(`custom quest ${index + 1} (${quest.goal}): ${problem}`); };
    const { id, goal, statUid, threshold } = quest;
    if (!Number.isInteger(id) || id < 1 || id > 0xffff) fail("id must be a number from 1 to 65535");
    if (seen.has(id)) fail(`id ${id} is already used`);
    seen.add(id);
    if (!/^[0-9A-F]{32}$/u.test(statUid)) fail("statUid must be 32 uppercase hex digits");
    if (!Number.isInteger(threshold) || threshold < 1 || threshold > 0x7fffffff) fail("threshold must be a positive integer");
    if (!Object.hasOwn(skins, quest.skin)) fail(`skin ${quest.skin} is not in custom-quests/skins.json`);
    const skin = skins[quest.skin];
    if (typeof goal !== "string" || !TEXT.test(goal)) fail("goal must be 1 to 120 characters without \" \\ { } < >");
    return { id, goal, statUid, threshold, skin: { ...skin, name: quest.skin }, quest: true,
      groupUid: questUid(id, 9), challengeUid: questUid(id, 7), rewardStoreUids: [skin.storeUid] };
  });
  return enabled ? parsed : [];
}

const loadSkins = () => read("custom-quests/skins.json");
export const loadCustomQuests = () => parseCustomQuests(read("custom-quests.json"), loadSkins());
/// Quests in the form of the file, for a community node that mirrors them, and back.
export const exportQuests = (quests) => quests.map(({ id, goal, statUid, threshold, skin }) => ({ id, goal, statUid, threshold, skin: skin.name }));
export const importQuests = (quests) => parseCustomQuests({ enabled: true, quests }, loadSkins());
export const loadQuestTemplates = () => read("custom-quests/client-files.json");
