/**
 * The markdown renderer handles text written by a language model, which a
 * third party may have influenced through a file it read, a tool result, or
 * an MCP server's output. The parsing is pure and is tested here; the
 * rendering produces React elements and never an HTML string, which is what
 * makes injection impossible rather than merely filtered.
 */

import { describe, expect, test } from "vitest";
import { copyText, isSafeHref, parseBlocks, parseInline } from "./markdown";

describe("link safety", () => {
  test("ordinary web and mail links are allowed", () => {
    expect(isSafeHref("https://chutes.ai")).toBe(true);
    expect(isSafeHref("http://localhost:1420")).toBe(true);
    expect(isSafeHref("mailto:someone@example.com")).toBe(true);
  });

  test("script-bearing schemes are refused", () => {
    expect(isSafeHref("javascript:alert(1)")).toBe(false);
    expect(isSafeHref("JavaScript:alert(1)")).toBe(false);
    expect(isSafeHref("data:text/html,<script>alert(1)</script>")).toBe(false);
    expect(isSafeHref("blob:https://x/y")).toBe(false);
    expect(isSafeHref("vbscript:msgbox(1)")).toBe(false);
  });

  test("schemes hidden behind control characters are refused", () => {
    // A naive prefix check passes these; URL parsers strip the padding and
    // run them anyway.
    expect(isSafeHref("java\u0000script:alert(1)")).toBe(false);
    expect(isSafeHref("  \t\njavascript:alert(1)")).toBe(false);
    expect(isSafeHref("java\tscript:alert(1)")).toBe(false);
  });

  test("a scheme nobody thought of is refused by default", () => {
    // The allowlist's whole point: unknown means no.
    expect(isSafeHref("file:///etc/passwd")).toBe(false);
    expect(isSafeHref("tao-code://do-something")).toBe(false);
    expect(isSafeHref("//evil.example.com")).toBe(false);
  });

  test("an unsafe link is still shown to the user, just not clickable", () => {
    const spans = parseInline("see [this](javascript:alert(1)) now");
    expect(spans.some((s) => s.kind === "link")).toBe(false);
    const joined = spans.map((s) => s.text).join("");
    expect(joined).toContain("javascript:alert(1)");
  });
});

describe("blocks", () => {
  test("a fenced code block keeps its language and its contents verbatim", () => {
    const [block] = parseBlocks("```python\ndef f():\n    return 1\n```");
    expect(block).toEqual({
      kind: "code",
      lang: "python",
      code: "def f():\n    return 1",
    });
  });

  test("a fence with no language is still a code block", () => {
    const [block] = parseBlocks("```\nplain\n```");
    expect(block).toEqual({ kind: "code", lang: null, code: "plain" });
  });

  test("an unterminated fence is treated as code to the end", () => {
    // The commonest state during streaming: the opening fence has arrived and
    // the closing one has not. Treating it as a paragraph would make the text
    // jump between two renderings as it streams.
    const [block] = parseBlocks("```js\nconst x = 1;");
    expect(block?.kind).toBe("code");
    expect((block as { code: string }).code).toBe("const x = 1;");
  });

  test("markdown inside a code block is not interpreted", () => {
    const [block] = parseBlocks("```\n# not a heading\n- not a list\n```");
    expect(block?.kind).toBe("code");
    expect((block as { code: string }).code).toContain("# not a heading");
  });

  test("headings up to three levels", () => {
    expect(parseBlocks("# One")).toEqual([
      { kind: "heading", level: 1, text: "One" },
    ]);
    expect(parseBlocks("### Three")).toEqual([
      { kind: "heading", level: 3, text: "Three" },
    ]);
    // Four hashes is not a heading this renderer knows; shown as written.
    expect(parseBlocks("#### Four")[0]?.kind).toBe("paragraph");
  });

  test("bullet and numbered lists group their items", () => {
    expect(parseBlocks("- a\n- b")).toEqual([
      { kind: "list", ordered: false, items: ["a", "b"] },
    ]);
    expect(parseBlocks("1. a\n2. b")).toEqual([
      { kind: "list", ordered: true, items: ["a", "b"] },
    ]);
  });

  test("a list ends when the list ends", () => {
    const blocks = parseBlocks("- a\n- b\n\nAfter the list.");
    expect(blocks).toHaveLength(2);
    expect(blocks[1]).toEqual({ kind: "paragraph", text: "After the list." });
  });

  test("blockquotes and rules", () => {
    expect(parseBlocks("> quoted\n> more")).toEqual([
      { kind: "quote", text: "quoted\nmore" },
    ]);
    expect(parseBlocks("---")).toEqual([{ kind: "rule" }]);
  });

  test("plain prose is one paragraph per blank-line group", () => {
    const blocks = parseBlocks("First line.\nStill first.\n\nSecond.");
    expect(blocks).toEqual([
      { kind: "paragraph", text: "First line.\nStill first." },
      { kind: "paragraph", text: "Second." },
    ]);
  });

  test("empty input produces nothing rather than an empty paragraph", () => {
    expect(parseBlocks("")).toEqual([]);
    expect(parseBlocks("\n\n")).toEqual([]);
  });

  test("a realistic answer parses into the blocks it looks like", () => {
    const kinds = parseBlocks(
      [
        "Found it. The bug is in `total()`.",
        "",
        "## The fix",
        "",
        "- drop the slice",
        "- keep every entry",
        "",
        "```python",
        "return sum(e['amount'] for e in entries)",
        "```",
        "",
        "Run the tests after applying it.",
      ].join("\n"),
    ).map((b) => b.kind);
    expect(kinds).toEqual([
      "paragraph",
      "heading",
      "list",
      "code",
      "paragraph",
    ]);
  });
});

describe("inline", () => {
  test("code, bold and italic", () => {
    expect(parseInline("`x`")).toEqual([{ kind: "code", text: "x" }]);
    expect(parseInline("**x**")).toEqual([{ kind: "strong", text: "x" }]);
    expect(parseInline("*x*")).toEqual([{ kind: "em", text: "x" }]);
  });

  test("markdown inside inline code stays literal", () => {
    // Models quote source constantly; `**ptr` must not turn bold.
    expect(parseInline("`**not bold**`")).toEqual([
      { kind: "code", text: "**not bold**" },
    ]);
  });

  test("angle brackets are carried as text, never as markup", () => {
    // React escapes these on render; this asserts the parser does not try to
    // interpret them, which is the half that is this file's job.
    const spans = parseInline("<script>alert(1)</script>");
    expect(spans).toEqual([
      { kind: "text", text: "<script>alert(1)</script>" },
    ]);
  });

  test("text with no markup is a single span", () => {
    expect(parseInline("just words")).toEqual([
      { kind: "text", text: "just words" },
    ]);
  });

  test("an unmatched asterisk is left alone", () => {
    expect(parseInline("2 * 3 = 6")).toEqual([
      { kind: "text", text: "2 * 3 = 6" },
    ]);
  });
});

describe("copying to the clipboard", () => {
  test("a successful write reports success", async () => {
    const written: string[] = [];
    const ok = await copyText("hello", {
      writeText: async (t: string) => {
        written.push(t);
      },
    });
    expect(ok).toBe(true);
    expect(written).toEqual(["hello"]);
  });

  test("no clipboard at all is a failure, not a crash", async () => {
    // What a non-secure context looks like: the property is simply absent.
    expect(await copyText("hello", undefined)).toBe(false);
  });

  test("a writeText that throws synchronously is a failure, not a crash", async () => {
    // A rejection handler alone would miss this and the button would say
    // nothing, which in a release build with no inspector is undebuggable.
    expect(
      await copyText("hello", {
        writeText: (() => {
          throw new TypeError("not a function");
        }) as unknown as Clipboard["writeText"],
      }),
    ).toBe(false);
  });

  test("a rejected write is a failure", async () => {
    expect(
      await copyText("hello", {
        writeText: () => Promise.reject(new Error("denied")),
      }),
    ).toBe(false);
  });

  test("a writeText returning nothing is a failure", async () => {
    expect(
      await copyText("hello", {
        writeText: (() => undefined) as unknown as Clipboard["writeText"],
      }),
    ).toBe(false);
  });
});
