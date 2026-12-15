import assert from "node:assert/strict";
import {
  canStartInstall,
  initialUpdateState,
  updateReducer,
  type UpdateEvent,
  type UpdateState,
} from "./updateState";

const run = (events: UpdateEvent[], from: UpdateState = initialUpdateState) =>
  events.reduce(updateReducer, from);

// A check that finds a newer version offers it and starts nothing.
const found = run([
  { type: "checkStarted" },
  { type: "found", version: "0.11.0" },
]);
assert.equal(found.phase, "available");
assert.equal(found.version, "0.11.0");

// A background check with nothing newer stays quiet; a manual one says so,
// and the message goes away on its own.
assert.equal(
  run([{ type: "checkStarted" }, { type: "none", manual: false }]).phase,
  "idle",
);
const upToDate = run([
  { type: "checkStarted" },
  { type: "none", manual: true },
]);
assert.equal(upToDate.phase, "upToDate");
assert.equal(updateReducer(upToDate, { type: "upToDateShown" }).phase, "idle");

// A failed check is reported and can be retried.
const failed = run([{ type: "checkStarted" }, { type: "checkFailed" }]);
assert.equal(failed.phase, "idle");
assert.equal(failed.failed, true);
assert.equal(updateReducer(failed, { type: "checkStarted" }).failed, false);

// Install gate: only with an update, never while recording or in a meeting.
assert.equal(canStartInstall(found, false), true);
assert.equal(canStartInstall(found, true), false);
assert.equal(canStartInstall(initialUpdateState, false), false);
assert.equal(canStartInstall(upToDate, false), false);

// A refused install keeps the update on offer and says why.
const refused = updateReducer(found, { type: "refused" });
assert.equal(refused.phase, "available");
assert.equal(refused.blocked, true);
// Nothing to refuse when there is no update.
assert.equal(
  updateReducer(initialUpdateState, { type: "refused" }).blocked,
  false,
);

// The full path: download with progress, then ready, then installed.
const downloading = run(
  [
    { type: "downloadStarted" },
    { type: "progress", downloaded: 50, total: 200 },
  ],
  refused,
);
assert.equal(downloading.phase, "downloading");
assert.equal(downloading.progress, 25);
assert.equal(downloading.blocked, false);
// An unknown size shows no progress rather than NaN, and it never passes 100.
assert.equal(
  updateReducer(downloading, { type: "progress", downloaded: 5, total: 0 })
    .progress,
  0,
);
assert.equal(
  updateReducer(downloading, { type: "progress", downloaded: 500, total: 200 })
    .progress,
  100,
);
const ready = updateReducer(downloading, { type: "downloaded" });
assert.equal(ready.phase, "ready");
assert.equal(updateReducer(ready, { type: "installed" }).phase, "installed");

// A recording that starts during the download refuses the install, but the
// downloaded update stays ready for the next click.
const readyBlocked = updateReducer(ready, { type: "refused" });
assert.equal(readyBlocked.phase, "ready");
assert.equal(readyBlocked.blocked, true);
assert.equal(canStartInstall(readyBlocked, true), false);
assert.equal(canStartInstall(readyBlocked, false), true);

// A failed download goes back to the offer.
const retry = updateReducer(downloading, { type: "downloadFailed" });
assert.equal(retry.phase, "available");
assert.equal(retry.failed, true);
assert.equal(retry.version, "0.11.0");

// An install that fails after the download keeps the update ready.
const installFailed = updateReducer(ready, { type: "downloadFailed" });
assert.equal(installFailed.phase, "ready");
assert.equal(installFailed.failed, true);

// A refusal or failure is cleared by the next click that gets through, and by
// a finished install, so the row never says "blocked" after it installed.
const retried = updateReducer(installFailed, { type: "installStarted" });
assert.equal(retried.failed, false);
assert.equal(retried.blocked, false);
assert.equal(
  updateReducer(readyBlocked, { type: "installStarted" }).blocked,
  false,
);
const installedAfterBlock = updateReducer(readyBlocked, { type: "installed" });
assert.equal(installedAfterBlock.phase, "installed");
assert.equal(installedAfterBlock.blocked, false);
assert.equal(installedAfterBlock.failed, false);

// A later check never replaces a download in flight or a downloaded update.
for (const locked of [downloading, ready]) {
  assert.equal(updateReducer(locked, { type: "checkStarted" }), locked);
  assert.equal(
    updateReducer(locked, { type: "found", version: "9.9.9" }),
    locked,
  );
  assert.equal(updateReducer(locked, { type: "none", manual: true }), locked);
  assert.equal(updateReducer(locked, { type: "checkFailed" }), locked);
}

// Two clicks on Check do not start two checks.
const checking = updateReducer(initialUpdateState, { type: "checkStarted" });
assert.equal(updateReducer(checking, { type: "checkStarted" }), checking);

console.log("updateState: all assertions passed");
