"use strict";

/// Gives each member a team and slot: equal teams first, then the closest total skill rating.
/// Parties stay together. Null when the roster does not fit. The first member is always on team 0.
function placeTeams(members, capacity) {
  const teamSize = capacity / 2;
  if (members.length > capacity) return null;
  const parties = new Map(), blocks = [];
  for (const [index, member] of members.entries()) {
    let block = parties.get(member.partyId);
    if (!block) {
      block = { members: [], rating: 0 };
      blocks.push(block);
      if (member.partyId) parties.set(member.partyId, block);
    }
    block.members.push(index);
    block.rating += member.rating ?? 0;
  }
  let best = null, imbalance = Infinity, gap = Infinity;
  const teams = new Array(members.length);
  /// `rating`: how far team 0 leads.
  function visit(index, first, second, rating) {
    if (first > teamSize || second > teamSize) return;
    if (index === blocks.length) {
      const difference = Math.abs(first - second), lead = Math.abs(rating);
      if (difference < imbalance || (difference === imbalance && lead < gap)) {
        imbalance = difference;
        gap = lead;
        best = [...teams];
      }
      return;
    }
    const block = blocks[index], size = block.members.length;
    // The smaller team first: equally good rosters keep alternating.
    for (const team of first > second ? [1, 0] : [0, 1]) {
      if (index === 0 && team === 1) continue;
      for (const member of block.members) teams[member] = team;
      visit(index + 1, first + (team ? 0 : size), second + (team ? size : 0), rating + (team ? -block.rating : block.rating));
    }
  }
  visit(0, 0, 0, 0);
  const slots = [0, 0];
  return best?.map(team => ({ team, slot: slots[team]++ })) ?? null;
}

module.exports = { placeTeams };
