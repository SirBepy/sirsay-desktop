/** The "heard as" box holds several spellings, separated by commas. */
export const parseHeard = (text: string): string[] => {
  const seen = new Set<string>();
  const spellings: string[] = [];
  for (const part of text.split(/[,;\n]/)) {
    const spelling = part.replace(/\s+/g, " ").trim();
    const key = spelling.toLowerCase();
    if (spelling && !seen.has(key)) {
      seen.add(key);
      spellings.push(spelling);
    }
  }
  return spellings;
};

export const formatHeard = (heard: readonly string[]): string =>
  heard.join(", ");
