import assert from "node:assert/strict";
import { isUntranscribedCancel } from "./entryState";

assert.equal(
  isUntranscribedCancel({ cancelled: true, transcription_text: "" }),
  true,
);
assert.equal(
  isUntranscribedCancel({ cancelled: true, transcription_text: "  \n" }),
  true,
);
// Text that arrived before the cancel is shown like any entry.
assert.equal(
  isUntranscribedCancel({ cancelled: true, transcription_text: "hello" }),
  false,
);
// An ordinary failed take is not a cancelled one.
assert.equal(
  isUntranscribedCancel({ cancelled: false, transcription_text: "" }),
  false,
);

console.log("entryState: all assertions passed");
