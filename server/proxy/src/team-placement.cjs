"use strict";

function placeTeams(members, capacity) {
  const teamSize = capacity / 2;
  if (members.length > capacity) return null;
  if (!members.some(member => member.partyId)) {
    return members.map((_, index) => ({ team: index % 2, slot: Math.floor(index / 2) }));
  }
  const parties = new Map(), blocks = [];
  for (const [index, member] of members.entries()) {
    let block = parties.get(member.partyId);
    if (!block) {
      block = [];
      blocks.push(block);
      if (member.partyId) parties.set(member.partyId, block);
    }
    block.push(index);
  }
  let best = null, imbalance = Infinity;
  const teams = new Array(members.length);
  function visit(index, first, second) {
    if (first > teamSize || second > teamSize || imbalance === members.length % 2) return;
    if (index === blocks.length) {
      const difference = Math.abs(first - second);
      if (difference < imbalance) {
        imbalance = difference;
        best = [...teams];
      }
      return;
    }
    const block = blocks[index];
    for (const member of block) teams[member] = 0;
    visit(index + 1, first + block.length, second);
    for (const member of block) teams[member] = 1;
    visit(index + 1, first, second + block.length);
  }
  visit(0, 0, 0);
  const slots = [0, 0];
  return best?.map(team => ({ team, slot: slots[team]++ })) ?? null;
}

module.exports = { placeTeams };
