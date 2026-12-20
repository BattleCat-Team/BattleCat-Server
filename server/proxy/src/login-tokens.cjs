"use strict";
// A player's login token reaches the game server they join, which here may be another player's PC. A login is
// therefore only good from the address it was made from.
class LoginTokens {
  constructor(issued, address, rejected = () => {}) { Object.assign(this, { issued, address, rejected }); }

  get(token) {
    const session = this.issued.get(token);
    if (!session || session.address === undefined || session.address === this.address) return session;
    this.rejected(session);
    return undefined;
  }

  /// Every login, for services that list the players online.
  values() { return this.issued.values(); }
}

module.exports = { LoginTokens };
