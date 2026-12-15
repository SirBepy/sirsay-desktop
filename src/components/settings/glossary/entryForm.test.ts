import assert from "node:assert/strict";
import { formatHeard, parseHeard } from "./entryForm";

assert.deepEqual(parseHeard("Cersei, sir say ;  Sersay"), [
  "Cersei",
  "sir say",
  "Sersay",
]);
// Repeats in another case and empty parts are dropped.
assert.deepEqual(parseHeard("Cersei,, cersei ,  "), ["Cersei"]);
assert.deepEqual(parseHeard("   "), []);
assert.equal(formatHeard(["Cersei", "sir say"]), "Cersei, sir say");

console.log("entryForm: all assertions passed");
