import assert from "node:assert/strict";
import { diffWords, hasChanges } from "./wordDiff";

const join = (parts: { text: string }[]) => parts.map((p) => p.text).join("");

// A corrected name: the new words are changed and remember the old ones.
const fixed = diffWords(
  "I fixed the Sir Say tool today and the glass worry page.",
  "I fixed the SirSay tool today and the glossary page.",
);
assert.deepEqual(
  fixed.filter((p) => p.changed).map((p) => [p.text, p.was]),
  [
    ["SirSay", "Sir Say"],
    ["glossary", "glass worry"],
  ],
);
assert.equal(
  join(fixed),
  "I fixed the SirSay tool today and the glossary page.",
);

// Nothing differs.
assert.equal(hasChanges(diffWords("same words", "same words")), false);

// An added word has nothing it replaced; a dropped word shows nothing.
const added = diffWords("tell me", "tell me now");
assert.deepEqual(
  added.filter((p) => p.changed).map((p) => [p.text, p.was]),
  [["now", ""]],
);
assert.equal(hasChanges(diffWords("tell me now", "tell me")), false);

// Spacing, line breaks and leading space survive.
const spaced = "  one\ntwo   three ";
assert.equal(join(diffWords("one two", spaced)), spaced);

// Exact mode counts a capital as a change; loose mode, as the cleanup needs,
// does not, and still sees a different word.
assert.equal(hasChanges(diffWords("hello there", "Hello there.")), true);
assert.equal(hasChanges(diffWords("hello there", "Hello there.", true)), false);
assert.deepEqual(
  diffWords("hello cersei", "Hello, SirSay.", true)
    .filter((p) => p.changed)
    .map((p) => [p.text, p.was]),
  [["SirSay.", "cersei"]],
);

// Empty and huge input are shown plain.
assert.equal(hasChanges(diffWords("", "anything")), false);
const big = "word ".repeat(3000);
assert.equal(hasChanges(diffWords(big, big + "extra")), false);

console.log("wordDiff: all assertions passed");
