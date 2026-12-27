"use strict";
// Tells the team on Discord about extension servers that stay away, for example because their update failed.

/// Updates and restarts take less time than this.
const AWAY_MS = 600_000;

class ExtensionAlerts {
  constructor({ post, clock = Date.now }) {
    this.post = post;
    this.clock = clock;
    this.missing = new Map();
  }

  away(id, reason) {
    const entry = this.missing.get(id) ?? { since: this.clock(), told: false };
    this.missing.set(id, { ...entry, reason });
  }

  back(id) {
    if (this.missing.get(id)?.told) this.post(`✅ Extension server **${id}** is back.`);
    this.missing.delete(id);
  }

  tick() {
    for (const [id, entry] of this.missing) {
      if (entry.told || this.clock() - entry.since < AWAY_MS) continue;
      entry.told = true;
      this.post(`⚠️ Extension server **${id}** has been away for 10 minutes: ${entry.reason}. Its players use other servers.`);
    }
  }
}

function discordPost(webhook, log, retryMs = 60_000) {
  const send = async (content, attempts) => {
    let failure;
    try {
      const answer = await fetch(webhook, { method: "POST", headers: { "content-type": "application/json" }, signal: AbortSignal.timeout(10_000),
        body: JSON.stringify({ content, allowed_mentions: { parse: [] } }) });
      if (answer.ok) return;
      failure = { status: answer.status };
    } catch (error) { failure = { message: error.cause?.code ?? error.name }; }
    log("extension-alert-failed", failure);
    if (attempts > 1) setTimeout(send, retryMs, content, attempts - 1).unref();
  };
  return (content) => { if (webhook) send(content, 5); };
}

module.exports = { ExtensionAlerts, discordPost };
