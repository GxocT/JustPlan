import type { BlockToken, InlineToken } from "../markdown";

// The description preview's renderer: the parser's token tree mapped to React
// elements. No HTML string is ever built, so nothing in a description can
// execute or load a remote resource — every character stays text unless the
// token says otherwise. Links are the one exception, and they are hardened:
// only http, https and mailto become anchors, and an accepted anchor hands
// its URL to the opener plugin instead of navigating the window.

// The scheme allowlist of the link targets: anything else renders as plain
// text, unclickable. A scheme-less target is not a link either.
function isSafeHref(href: string): boolean {
  const match = /^([a-z][a-z0-9+.-]*):/i.exec(href);
  if (!match) return false;
  const scheme = match[1].toLowerCase();
  return scheme === "http" || scheme === "https" || scheme === "mailto";
}

// The opener handoff: under Tauri the URL goes to the plugin; in the browser
// harness there is no plugin, so the handoff is recorded for the assertions
// (the same pattern the mock's service actions use).
async function openExternal(url: string): Promise<void> {
  if (!("__TAURI_INTERNALS__" in window)) {
    const { recordOpenedUrl } = await import("../mockApi");
    recordOpenedUrl(url);
    return;
  }
  const { openUrl } = await import("@tauri-apps/plugin-opener");
  await openUrl(url);
}

const HEADING_CLASSES = [
  "mt-3 mb-1 text-base font-semibold first:mt-0", // level 1
  "mt-3 mb-1 text-base font-semibold first:mt-0", // level 2
  "mt-3 mb-1 text-sm font-semibold first:mt-0", // level 3
  "mt-2 mb-1 text-sm font-semibold first:mt-0", // level 4
  "mt-2 mb-1 text-sm font-medium first:mt-0", // level 5
  "mt-2 mb-1 text-sm first:mt-0", // level 6
];

function renderInline(tokens: InlineToken[], keyBase: string): React.ReactNode[] {
  return tokens.map((token, index) => {
    const key = `${keyBase}-${index}`;
    switch (token.kind) {
      case "text":
        return token.text;
      case "code":
        return (
          <code
            key={key}
            className="rounded bg-sunken px-1 py-0.5 font-mono text-[0.85em] break-words"
          >
            {token.text}
          </code>
        );
      case "strong":
        return <strong key={key}>{renderInline(token.children, key)}</strong>;
      case "emphasis":
        return <em key={key}>{renderInline(token.children, key)}</em>;
      case "strike":
        return <del key={key}>{renderInline(token.children, key)}</del>;
      case "link":
        if (!isSafeHref(token.href)) {
          // An unsafe scheme is not a link: the text renders, unclickable.
          return <span key={key}>{renderInline(token.children, key)}</span>;
        }
        return (
          <a
            key={key}
            href={token.href}
            onClick={(e) => {
              // The window never navigates: the opener plugin gets the URL.
              e.preventDefault();
              void openExternal(token.href);
            }}
            className="text-accent underline underline-offset-2 break-words"
          >
            {renderInline(token.children, key)}
          </a>
        );
    }
  });
}

function renderBlock(block: BlockToken, key: string): React.ReactNode {
  switch (block.kind) {
    case "heading": {
      const Tag = `h${Math.min(Math.max(block.level, 1), 6)}` as "h1";
      return (
        <Tag key={key} className={HEADING_CLASSES[block.level - 1]}>
          {renderInline(block.children, key)}
        </Tag>
      );
    }
    case "paragraph":
      return (
        <p key={key} className="my-2 break-words first:mt-0 last:mb-0">
          {renderInline(block.children, key)}
        </p>
      );
    case "code":
      // The source's line structure stays (pre-wrap) and long lines wrap
      // inside the block, so the card's width never changes.
      return (
        <pre
          key={key}
          className="my-2 rounded-lg bg-sunken px-3 py-2 font-mono text-xs whitespace-pre-wrap break-words first:mt-0 last:mb-0"
        >
          {block.text}
        </pre>
      );
    case "rule":
      return <hr key={key} className="my-3 border-t border-line" />;
    case "list": {
      const Tag = block.ordered ? "ol" : "ul";
      return (
        <Tag
          key={key}
          className={`my-2 space-y-1 pl-5 break-words first:mt-0 last:mb-0 ${
            block.ordered ? "list-decimal" : "list-disc"
          }`}
        >
          {block.items.map((item, itemIndex) => (
            <li key={`${key}-${itemIndex}`}>
              {renderInline(item, `${key}-${itemIndex}`)}
            </li>
          ))}
        </Tag>
      );
    }
    case "quote":
      return (
        <blockquote
          key={key}
          className="my-2 border-l-2 border-line pl-3 break-words first:mt-0 last:mb-0"
        >
          {renderInline(block.children, key)}
        </blockquote>
      );
  }
}

// The rendered description: the parsed block list, one element per block.
export function Markdown({ blocks }: { blocks: BlockToken[] }) {
  return (
    <div className="min-w-0 text-sm leading-relaxed text-ink">
      {blocks.map((block, index) => renderBlock(block, `b${index}`))}
    </div>
  );
}
