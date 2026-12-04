const graphemes = new Intl.Segmenter(undefined, { granularity: "grapheme" });

export function cn(...classes: Array<string | false | null | undefined>): string {
  return classes.filter(Boolean).join(" ");
}

export function graphemeCount(value: string): number {
  let count = 0;
  for (const _ of graphemes.segment(value)) count += 1;
  return count;
}

// Project names need at least two grapheme clusters after trimming,
// mirroring the Rust-side rule so dialogs can keep the input open.
export function isValidProjectName(raw: string): boolean {
  return graphemeCount(raw.trim()) >= 2;
}

// Port of projects.rs::chip_label: first letter of the first two words, then
// the first two Unicode letters of the whole name, else two graphemes.
export function chipLabel(name: string): string {
  const trimmed = name.trim();
  const isLetter = (ch: string) => /\p{L}/u.test(ch);

  let letters: string[] = [];
  for (const word of trimmed.split(/\s+/)) {
    const c = [...word].find(isLetter);
    if (c !== undefined) {
      letters.push(c);
      if (letters.length === 2) break;
    }
  }
  if (letters.length < 2) {
    letters = [...trimmed].filter(isLetter).slice(0, 2);
  }
  if (letters.length >= 2) {
    return letters.map((c) => c.toUpperCase()).join("");
  }
  return [...graphemes.segment(trimmed)].map((g) => g.segment).slice(0, 2).join("");
}
