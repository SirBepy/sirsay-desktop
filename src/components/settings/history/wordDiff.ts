/** One run of the new text: kept as it was, or changed. */
export interface DiffPart {
  /** The words of the new text, with the spaces between them. */
  text: string;
  changed: boolean;
  /** For a changed run: the old words it replaced; empty when it was added. */
  was: string;
}

// Beyond this many table cells the comparison is skipped: a long take is not
// worth a stalled page, and showing it plain is always correct.
const MAX_CELLS = 250_000;

const norm = (word: string, ignoreCase: boolean) => {
  const bare = word.replace(/^[^\p{L}\p{N}]+|[^\p{L}\p{N}]+$/gu, "");
  return ignoreCase ? bare.toLowerCase() : word;
};

/**
 * The new text split into kept and changed runs, each changed run with the
 * old words it replaced. Words removed without a replacement are not shown.
 * With `looseMatch`, capitals and edge punctuation do not count as a change,
 * which is what the AI cleanup does to nearly every sentence.
 */
export function diffWords(
  before: string,
  after: string,
  looseMatch = false,
): DiffPart[] {
  const tokens = after.match(/\S+|\s+/g) ?? [];
  const newWords = tokens.filter((t) => /\S/.test(t));
  const oldWords = before.split(/\s+/).filter(Boolean);
  const plain = () => [{ text: after, changed: false, was: "" }];
  if (
    newWords.length === 0 ||
    oldWords.length === 0 ||
    (oldWords.length + 1) * (newWords.length + 1) > MAX_CELLS
  ) {
    return plain();
  }

  const a = oldWords.map((w) => norm(w, looseMatch));
  const b = newWords.map((w) => norm(w, looseMatch));
  const n = a.length;
  const m = b.length;
  // lcs[i][j]: longest common run of a[i..] and b[j..].
  const lcs: Uint32Array[] = Array.from(
    { length: n + 1 },
    () => new Uint32Array(m + 1),
  );
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      lcs[i][j] =
        a[i] === b[j]
          ? lcs[i + 1][j + 1] + 1
          : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }

  // For each new word: kept, or changed with the old words of its gap.
  const kept: boolean[] = new Array(m).fill(false);
  const wasAt: string[] = new Array(m).fill("");
  let i = 0;
  let j = 0;
  let gapOld: string[] = [];
  let gapStart = -1;
  const closeGap = () => {
    if (gapStart >= 0) wasAt[gapStart] = gapOld.join(" ");
    gapOld = [];
    gapStart = -1;
  };
  while (i < n || j < m) {
    if (i < n && j < m && a[i] === b[j]) {
      closeGap();
      kept[j] = true;
      i++;
      j++;
    } else if (j < m && (i === n || lcs[i][j + 1] >= lcs[i + 1][j])) {
      if (gapStart < 0) gapStart = j;
      j++;
    } else {
      gapOld.push(oldWords[i]);
      i++;
    }
  }
  closeGap();

  // Old words dropped just before a kept word belong to nothing new, so only
  // runs that start on a new word carry a `was`.
  const parts: DiffPart[] = [];
  let word = 0;
  let pendingSpace = "";
  for (const token of tokens) {
    if (!/\S/.test(token)) {
      pendingSpace += token;
      continue;
    }
    const changed = !kept[word];
    const last = parts[parts.length - 1];
    if (last && last.changed === changed) {
      last.text += pendingSpace + token;
      if (changed && wasAt[word]) {
        last.was = last.was ? `${last.was} ${wasAt[word]}` : wasAt[word];
      }
    } else {
      // The space between a kept and a changed run goes to the kept one, so
      // a highlight never covers a space.
      if (last && changed) last.text += pendingSpace;
      parts.push({
        text: (last && changed ? "" : pendingSpace) + token,
        changed,
        was: changed ? wasAt[word] : "",
      });
    }
    pendingSpace = "";
    word++;
  }
  if (pendingSpace && parts.length > 0) {
    parts[parts.length - 1].text += pendingSpace;
  }
  return parts;
}

/** Whether any word differs, so a page can skip a pointless highlight. */
export const hasChanges = (parts: DiffPart[]) => parts.some((p) => p.changed);
