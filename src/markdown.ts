// The task description preview's hand-written Markdown parser: a fixed subset
// parsed into a token tree that the renderer maps to React elements — no HTML
// string ever exists, so nothing in a description can execute. Two stages:
// a line-oriented block scanner (fences first, then headings, rules, quotes,
// list items, paragraphs) feeding an inline scanner (code spans, then
// emphasis/strike, then link syntax). Inline scanning finds delimiters and
// recurses on the enclosed text, which terminates and never loses characters:
// an unmatched delimiter is emitted as text.

// One inline token. `code` carries raw source (no nesting inside a code
// span); the composite kinds carry the recursively scanned enclosed text.
export type InlineToken =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "strong"; children: InlineToken[] }
  | { kind: "emphasis"; children: InlineToken[] }
  | { kind: "strike"; children: InlineToken[] }
  | { kind: "link"; href: string; children: InlineToken[] };

// One block token. `code` keeps its source lines verbatim (joined with "\n");
// a quote's content is scanned inline like a paragraph's.
export type BlockToken =
  | { kind: "heading"; level: number; children: InlineToken[] }
  | { kind: "paragraph"; children: InlineToken[] }
  | { kind: "code"; text: string }
  | { kind: "rule" }
  | { kind: "list"; ordered: boolean; items: InlineToken[][] }
  | { kind: "quote"; children: InlineToken[] };

const FENCE_RE = /^(\s*)(`{3,}|~{3,})(.*)$/;
const HEADING_RE = /^\s{0,3}(#{1,6})(?:\s+(.*))?$/;
// A rule is three or more of the same marker, spaces allowed between them.
const RULE_RE = /^\s{0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/;
const QUOTE_RE = /^\s{0,3}>/;
const UNORDERED_RE = /^\s{0,3}[-*+]\s+(.*)$/;
const ORDERED_RE = /^\s{0,3}\d{1,9}[.)]\s+(.*)$/;

function isBlank(line: string): boolean {
  return line.trim() === "";
}

// Does the line start any block the scanner recognises? A paragraph ends at
// such a line, so a marker never leaks into a paragraph's text.
function startsBlock(line: string): boolean {
  return (
    FENCE_RE.test(line) ||
    HEADING_RE.test(line) ||
    RULE_RE.test(line) ||
    QUOTE_RE.test(line) ||
    UNORDERED_RE.test(line) ||
    ORDERED_RE.test(line)
  );
}

// The fenced-code body: from the line after the opening fence to a closing
// fence of the same character (at least the opening length, nothing else on
// the line) or the end of the source — an unterminated fence keeps everything.
function scanFence(lines: string[], start: number): { text: string; end: number } {
  const opening = FENCE_RE.exec(lines[start]) as RegExpExecArray;
  const fenceChar = opening[2][0];
  const minLength = opening[2].length;
  const body: string[] = [];
  let i = start + 1;
  for (; i < lines.length; i++) {
    const close = /^\s{0,3}(`{3,}|~{3,})[ \t]*$/.exec(lines[i]);
    if (close && close[1][0] === fenceChar && close[1].length >= minLength) break;
    body.push(lines[i]);
  }
  return { text: body.join("\n"), end: i };
}

// The block scanner: one pass over the source lines, each consumed by the
// first construct that claims it.
export function parseMarkdown(source: string): BlockToken[] {
  const lines = source.split("\n");
  const blocks: BlockToken[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (isBlank(line)) {
      i++;
      continue;
    }
    if (FENCE_RE.test(line)) {
      const fence = scanFence(lines, i);
      blocks.push({ kind: "code", text: fence.text });
      i = fence.end + 1;
      continue;
    }
    const heading = HEADING_RE.exec(line);
    if (heading) {
      blocks.push({
        kind: "heading",
        level: heading[1].length,
        children: parseInline(heading[2] ?? ""),
      });
      i++;
      continue;
    }
    if (RULE_RE.test(line)) {
      blocks.push({ kind: "rule" });
      i++;
      continue;
    }
    if (QUOTE_RE.test(line)) {
      // Consecutive quote lines; the marker and one optional space go, the
      // rest is scanned like a paragraph's text.
      const content: string[] = [];
      while (i < lines.length && QUOTE_RE.test(lines[i])) {
        content.push(lines[i].replace(/^\s{0,3}> ?/, ""));
        i++;
      }
      blocks.push({ kind: "quote", children: parseInline(content.join("\n")) });
      continue;
    }
    const unordered = UNORDERED_RE.exec(line);
    const ordered = ORDERED_RE.exec(line);
    if (unordered || ordered) {
      const isOrdered = ordered !== null;
      const items: InlineToken[][] = [];
      while (i < lines.length) {
        const match = isOrdered ? ORDERED_RE.exec(lines[i]) : UNORDERED_RE.exec(lines[i]);
        if (!match) break;
        items.push(parseInline(match[1]));
        i++;
      }
      blocks.push({ kind: "list", ordered: isOrdered, items });
      continue;
    }
    // Paragraph: consecutive plain lines; a single line break inside renders
    // as a space, so the lines join with one.
    const paragraph: string[] = [];
    while (i < lines.length && !isBlank(lines[i]) && !startsBlock(lines[i])) {
      paragraph.push(lines[i]);
      i++;
    }
    blocks.push({ kind: "paragraph", children: parseInline(paragraph.join(" ")) });
  }
  return blocks;
}

// The inline scanner: left to right, the earliest delimiter wins — code spans
// first, then emphasis/strike, then link syntax. A delimiter without its
// partner is emitted as text, so every source character survives.
function parseInline(source: string): InlineToken[] {
  const tokens: InlineToken[] = [];
  let text = "";
  let i = 0;
  const flush = () => {
    if (text !== "") {
      tokens.push({ kind: "text", text });
      text = "";
    }
  };
  while (i < source.length) {
    const ch = source[i];
    if (ch === "`") {
      // A run of backticks closes only at a run of the same length; the
      // content between stays raw.
      let run = 0;
      while (source[i + run] === "`") run++;
      let close = -1;
      let j = i + run;
      while (j < source.length) {
        let count = 0;
        while (source[j + count] === "`") count++;
        if (count === run) {
          close = j;
          break;
        }
        j += count || 1;
      }
      if (close !== -1) {
        flush();
        tokens.push({ kind: "code", text: source.slice(i + run, close) });
        i = close + run;
      } else {
        text += "`".repeat(run);
        i += run;
      }
      continue;
    }
    if (source.startsWith("**", i)) {
      const close = source.indexOf("**", i + 2);
      if (close !== -1) {
        flush();
        tokens.push({ kind: "strong", children: parseInline(source.slice(i + 2, close)) });
        i = close + 2;
      } else {
        text += "**";
        i += 2;
      }
      continue;
    }
    if (source.startsWith("~~", i)) {
      const close = source.indexOf("~~", i + 2);
      if (close !== -1) {
        flush();
        tokens.push({ kind: "strike", children: parseInline(source.slice(i + 2, close)) });
        i = close + 2;
      } else {
        text += "~~";
        i += 2;
      }
      continue;
    }
    if (ch === "*") {
      const close = source.indexOf("*", i + 1);
      if (close !== -1) {
        flush();
        tokens.push({ kind: "emphasis", children: parseInline(source.slice(i + 1, close)) });
        i = close + 1;
      } else {
        text += "*";
        i++;
      }
      continue;
    }
    if (ch === "[") {
      // A `!` right before the bracket makes an image reference — outside
      // the subset, so both characters stay literal text.
      const link = i > 0 && source[i - 1] === "!" ? null : parseLink(source, i);
      if (link) {
        flush();
        tokens.push(link);
        i = link.next;
      } else {
        text += "[";
        i++;
      }
      continue;
    }
    text += ch;
    i++;
  }
  flush();
  return tokens;
}

// `[label](href)` — the label scans as inline content; anything else (no
// `]`, no `(`, no `)`) leaves the `[` as text.
function parseLink(
  source: string,
  start: number,
): { kind: "link"; href: string; children: InlineToken[]; next: number } | null {
  const close = source.indexOf("]", start + 1);
  if (close === -1 || source[close + 1] !== "(") return null;
  const end = source.indexOf(")", close + 2);
  if (end === -1) return null;
  return {
    kind: "link",
    href: source.slice(close + 2, end).trim(),
    children: parseInline(source.slice(start + 1, close)),
    next: end + 1,
  };
}
