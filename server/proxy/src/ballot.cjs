"use strict";
const { randomInt } = require("node:crypto");

// The mode first, then one of its maps: a mode with a single map comes up as often as the others.
function draw(items, choose) {
  const modes = [...new Set(items.map(item => item.mode))];
  const mode = modes.length > 1 ? modes[choose(modes.length)] : modes[0];
  const maps = items.filter(item => item.mode === mode);
  return maps[choose(maps.length)];
}

// Prefer different maps; each choice retains its index in the published playlist.
function candidates(pool, choose = randomInt) {
  const remaining = [...pool], result = [];
  while (remaining.length && result.length < 2) {
    const distinct = remaining.filter(item => !result.some(previous => previous.map === item.map));
    const options = distinct.length ? distinct : remaining;
    const item = draw(options, choose);
    result.push(item);
    remaining.splice(remaining.indexOf(item), 1);
  }
  return result;
}

class Ballot {
  constructor(choices, pool, choose = randomInt) {
    this.choices = choices;
    this.pool = pool;
    this.choose = choose;
    this.state = "waiting";
    this.deadline = null;
    this.duration = 0;
    this.winner = null;
    this.votes = new Map();
  }

  start(now, duration) {
    if (this.state !== "waiting") throw Error("The ballot has already started");
    this.state = "voting";
    this.duration = duration;
    this.deadline = now + duration;
  }

  vote(player, map, mode, itemIndex) {
    if (this.state !== "voting") throw Error("Voting is closed");
    const index = this.choices.findIndex(item => item.mapId === map && item.modeId === mode && item.itemIndex === itemIndex);
    if (index < 0) throw Error("The vote does not match a ballot choice");
    if (this.votes.has(player) && this.votes.get(player) !== index) throw Error("The player has already voted");
    this.votes.set(player, index);
  }

  tally() {
    const counts = this.choices.map(() => 0);
    for (const index of this.votes.values()) counts[index]++;
    return counts;
  }

  pin(choice) {
    let index = this.choices.findIndex(item => item.itemIndex === choice.itemIndex);
    if (index < 0) { index = 0; this.choices[index] = choice; }
    this.votes.clear();
    this.state = "ready";
    this.winner = index;
  }

  finish(index) {
    if (this.state !== "voting") throw Error("Voting is not in progress");
    if (index === undefined) {
      const counts = this.tally(), highest = Math.max(...counts);
      const tied = counts.flatMap((votes, i) => votes === highest ? [i] : []);
      index = tied[this.choose(tied.length)];
    }
    if (!Number.isInteger(index) || index < 0 || index >= this.choices.length) throw Error("Unknown ballot choice");
    this.state = "ready";
    this.winner = index;
    const winner = this.choices[index];
    if (!winner.random) return winner;
    const others = this.pool.filter(item => !this.choices.some(choice => choice.itemIndex === item.itemIndex));
    const options = others.length ? others : this.pool;
    return draw(options, this.choose);
  }

  snapshot(now) {
    const counts = this.tally();
    return { state: this.state, durationMs: this.duration, remainingMs: this.state === "voting" ? Math.max(0, this.deadline - now) : 0,
      deadline: this.deadline, winner: this.winner, candidates: this.choices.map((item, i) => ({ ...item, votes: counts[i] })) };
  }
}

module.exports = { Ballot, candidates };
