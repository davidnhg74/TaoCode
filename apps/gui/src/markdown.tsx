/**
 * A small markdown renderer for model output.
 *
 * # Why this is hand-written rather than a library
 *
 * Every mainstream markdown library produces an HTML *string*, which has to
 * reach the page through `dangerouslySetInnerHTML` and therefore has to be
 * sanitised. That puts the safety of this app on the correctness of a
 * sanitiser configuration, against text written by a language model that a
 * third party may have influenced — through a file it read, a tool result, or
 * an MCP server's output.
 *
 * This renderer emits React elements. There is no HTML string anywhere in it
 * and no `dangerouslySetInnerHTML` in this file or its callers, so markup in
 * the model's text cannot become markup on the page. It is not "sanitised
 * input"; there is no path by which it could be interpreted as HTML at all.
 *
 * The cost of that choice is coverage: this handles the subset coding models
 * actually emit. Anything it does not recognise is shown as the literal text
 * the model wrote, which is exactly what the app did before and is never
 * wrong, only plain.
 *
 * Supported: fenced code blocks, headings, unordered and ordered lists,
 * blockquotes, horizontal rules, inline code, bold, italic, and links.
 * Not supported: tables, images, footnotes, HTML, nested lists.
 */

import type { ReactNode } from "react";

/** A parsed block. `text` holds the raw source for the copy button. */
export type Block =
  | { kind: "code"; lang: string | null; code: string }
  | { kind: "heading"; level: 1 | 2 | 3; text: string }
  | { kind: "list"; ordered: boolean; items: string[] }
  | { kind: "quote"; text: string }
  | { kind: "rule" }
  | { kind: "paragraph"; text: string };

/** Schemes a link may use. Anything else is rendered as plain text.
 *
 * `javascript:` is the obvious one to keep out, but `data:` and `blob:` are
 * equally capable of carrying a payload, so this is an allowlist rather than
 * a denylist — an allowlist cannot be defeated by a scheme nobody thought of.
 */
const SAFE_SCHEMES = ["http://", "https://", "mailto:"];

export function isSafeHref(href: string): boolean {
  // Leading control characters and whitespace are stripped by URL parsers but
  // not by a naive prefix check, so normalise before testing.
  const cleaned = href.trim().replace(/[\u0000- ]/g, "");
  const lower = cleaned.toLowerCase();
  return SAFE_SCHEMES.some((s) => lower.startsWith(s));
}

const FENCE = /^```([A-Za-z0-9_+-]*)\s*$/;
const HEADING = /^(#{1,3})\s+(.*)$/;
const BULLET = /^[-*]\s+(.+)$/;
const NUMBERED = /^\d+[.)]\s+(.+)$/;
const QUOTE = /^>\s?(.*)$/;
const RULE = /^(-{3,}|\*{3,}|_{3,})\s*$/;

/** Splits markdown source into blocks. Pure, so it can be tested directly. */
export function parseBlocks(source: string): Block[] {
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const blocks: Block[] = [];
  let paragraph: string[] = [];

  const flush = () => {
    if (paragraph.length) {
      blocks.push({ kind: "paragraph", text: paragraph.join("\n") });
      paragraph = [];
    }
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i] ?? "";

    const fence = FENCE.exec(line);
    if (fence) {
      flush();
      const lang = fence[1] ? fence[1] : null;
      const body: string[] = [];
      i++;
      // An unterminated fence runs to the end of the message rather than
      // swallowing the rest as a paragraph: a model that is still streaming
      // has an open fence most of the time.
      while (i < lines.length && !/^```/.test(lines[i] ?? "")) {
        body.push(lines[i] ?? "");
        i++;
      }
      blocks.push({ kind: "code", lang, code: body.join("\n") });
      continue;
    }

    if (RULE.test(line)) {
      flush();
      blocks.push({ kind: "rule" });
      continue;
    }

    const heading = HEADING.exec(line);
    if (heading) {
      flush();
      blocks.push({
        kind: "heading",
        level: (heading[1]?.length ?? 1) as 1 | 2 | 3,
        text: heading[2] ?? "",
      });
      continue;
    }

    if (BULLET.test(line) || NUMBERED.test(line)) {
      flush();
      const ordered = !BULLET.test(line);
      const items: string[] = [];
      while (i < lines.length) {
        const l = lines[i] ?? "";
        const m = ordered ? NUMBERED.exec(l) : BULLET.exec(l);
        if (!m) break;
        items.push(m[1] ?? "");
        i++;
      }
      i--;
      blocks.push({ kind: "list", ordered, items });
      continue;
    }

    const quote = QUOTE.exec(line);
    if (quote) {
      flush();
      const parts: string[] = [quote[1] ?? ""];
      while (i + 1 < lines.length) {
        const next = QUOTE.exec(lines[i + 1] ?? "");
        if (!next) break;
        parts.push(next[1] ?? "");
        i++;
      }
      blocks.push({ kind: "quote", text: parts.join("\n") });
      continue;
    }

    if (line.trim() === "") {
      flush();
      continue;
    }
    paragraph.push(line);
  }
  flush();
  return blocks;
}

/** One inline span. */
type Span =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "strong"; text: string }
  | { kind: "em"; text: string }
  | { kind: "link"; text: string; href: string };

/**
 * Splits one line into inline spans.
 *
 * Inline code is matched first and its contents are never re-scanned, so
 * `**not bold**` inside backticks stays literal — which matters when the
 * model is quoting source.
 */
export function parseInline(text: string): Span[] {
  const spans: Span[] = [];
  const pattern =
    /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\*[^*\n]+\*)|(\[[^\]\n]*\]\([^)\s]*\))/;
  let rest = text;

  while (rest.length) {
    const m = pattern.exec(rest);
    if (!m || m.index === undefined) {
      spans.push({ kind: "text", text: rest });
      break;
    }
    if (m.index > 0) {
      spans.push({ kind: "text", text: rest.slice(0, m.index) });
    }
    const token = m[0];
    if (token.startsWith("`")) {
      spans.push({ kind: "code", text: token.slice(1, -1) });
    } else if (token.startsWith("**")) {
      spans.push({ kind: "strong", text: token.slice(2, -2) });
    } else if (token.startsWith("[")) {
      const split = token.indexOf("](");
      const label = token.slice(1, split);
      const href = token.slice(split + 2, -1);
      // An unsafe scheme is not dropped silently — the user still sees what
      // the model wrote, just not as something clickable.
      if (isSafeHref(href)) {
        spans.push({ kind: "link", text: label || href, href });
      } else {
        spans.push({ kind: "text", text: token });
      }
    } else {
      spans.push({ kind: "em", text: token.slice(1, -1) });
    }
    rest = rest.slice(m.index + token.length);
  }
  return spans;
}

function Inline({ text }: { text: string }): ReactNode {
  return parseInline(text).map((s, i) => {
    switch (s.kind) {
      case "code":
        return (
          <code key={i} className="md__code">
            {s.text}
          </code>
        );
      case "strong":
        return <strong key={i}>{s.text}</strong>;
      case "em":
        return <em key={i}>{s.text}</em>;
      case "link":
        return (
          <a key={i} href={s.href} target="_blank" rel="noreferrer noopener">
            {s.text}
          </a>
        );
      default:
        return <span key={i}>{s.text}</span>;
    }
  });
}

/** A line of text with its newlines preserved. */
function Lines({ text }: { text: string }): ReactNode {
  return text.split("\n").map((line, i, all) => (
    <span key={i}>
      <Inline text={line} />
      {i < all.length - 1 ? <br /> : null}
    </span>
  ));
}

export function Markdown({
  text,
  onSaveCode,
}: {
  text: string;
  /** Offered on code blocks when the host can write files. */
  onSaveCode?: (code: string, lang: string | null) => void;
}): ReactNode {
  return (
    <div className="md">
      {parseBlocks(text).map((b, i) => {
        switch (b.kind) {
          case "code":
            return (
              <CodeBlock
                key={i}
                code={b.code}
                lang={b.lang}
                {...(onSaveCode ? { onSave: onSaveCode } : {})}
              />
            );
          case "heading": {
            const Tag = (["h3", "h4", "h5"] as const)[b.level - 1] ?? "h5";
            return (
              <Tag key={i} className="md__heading">
                <Inline text={b.text} />
              </Tag>
            );
          }
          case "list":
            return b.ordered ? (
              <ol key={i} className="md__list">
                {b.items.map((it, j) => (
                  <li key={j}>
                    <Inline text={it} />
                  </li>
                ))}
              </ol>
            ) : (
              <ul key={i} className="md__list">
                {b.items.map((it, j) => (
                  <li key={j}>
                    <Inline text={it} />
                  </li>
                ))}
              </ul>
            );
          case "quote":
            return (
              <blockquote key={i} className="md__quote">
                <Lines text={b.text} />
              </blockquote>
            );
          case "rule":
            return <hr key={i} className="md__rule" />;
          default:
            return (
              <p key={i} className="md__p">
                <Lines text={b.text} />
              </p>
            );
        }
      })}
    </div>
  );
}

function CodeBlock({
  code,
  lang,
  onSave,
}: {
  code: string;
  lang: string | null;
  onSave?: (code: string, lang: string | null) => void;
}) {
  return (
    <div className="md__pre">
      <div className="md__pre-bar">
        <span className="md__lang">{lang ?? "text"}</span>
        <span className="md__pre-actions">
          <CopyButton text={code} label="Copy" />
          {onSave && (
            <button
              type="button"
              className="ghost ghost--sm"
              onClick={() => onSave(code, lang)}
            >
              Save as…
            </button>
          )}
        </span>
      </div>
      <pre>
        <code>{code}</code>
      </pre>
    </div>
  );
}

/**
 * Puts `text` on the clipboard, reporting whether it got there.
 *
 * `navigator.clipboard` is absent outside a secure context, and in a webview
 * that can mean reading `.writeText` throws here and now rather than
 * returning a promise that rejects. A rejection handler alone would miss
 * that, and a release build has no inspector to ask, so every way this can
 * fail is funnelled into one `false`.
 *
 * The clipboard is a parameter so this can be tested without a DOM.
 */
export async function copyText(
  text: string,
  clipboard: Pick<Clipboard, "writeText"> | undefined = globalThis.navigator
    ?.clipboard,
): Promise<boolean> {
  try {
    const written = clipboard?.writeText(text);
    if (!written) {
      return false;
    }
    await written;
    return true;
  } catch {
    return false;
  }
}

export function CopyButton({
  text,
  label = "Copy",
}: {
  text: string;
  label?: string;
}) {
  return (
    <button
      type="button"
      className="ghost ghost--sm"
      onClick={(e) => {
        const button = e.currentTarget;
        void copyText(text).then((ok) => {
          // Say so rather than appearing to have worked.
          button.textContent = ok ? "Copied" : "Copy failed";
          setTimeout(() => {
            button.textContent = label;
          }, ok ? 1200 : 1600);
        });
      }}
    >
      {label}
    </button>
  );
}
