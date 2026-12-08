"use strict";
// XDefiant's UbiServices identifiers, shared by the backend, its auth module and the proxy.

const APP_ID = "66333333-e688-4d1f-b693-39267e890df2";
const SPACE_ID = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
// BattleCat currently has only PC clients and no crossplay preference to store.
const CROSSPLAY_ENABLED = true;

/// The SDK expects ISO-8601 timestamps with seven fractional digits.
function ubiTime(milliseconds = Date.now()) {
  return new Date(milliseconds).toISOString().replace(/\.(\d{3})Z$/u, ".$10000Z");
}

module.exports = { APP_ID, SPACE_ID, CROSSPLAY_ENABLED, ubiTime };
