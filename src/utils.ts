export function cn(...classes: Array<string | false | null | undefined>): string {
  return classes.filter(Boolean).join(" ");
}

// Project names need at least two grapheme clusters after trimming,
// mirroring the Rust-side rule so dialogs can keep the input open.
export function isValidProjectName(raw: string): boolean {
  const trimmed = raw.trim();
  const segmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });
  let count = 0;
  for (const _ of segmenter.segment(trimmed)) {
    count += 1;
    if (count >= 2) return true;
  }
  return false;
}
