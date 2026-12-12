import { describe, expect, test } from "vitest";
import {
  suggestedFilename,
  toMarkdown,
  transcriptFilename,
} from "./transcript";
import type { Entry } from "./types";

const meta = { model: "zai-org/GLM-5.3", workspace: "/p", costUsd: 0.0098, when: new Date("2026-01-02T03:04:05Z") };

describe("suggested filename", () => {
  test("maps a language to its extension", () => {
    expect(suggestedFilename("python")).toBe("snippet.py");
    expect(suggestedFilename("rust")).toBe("snippet.rs");
    expect(suggestedFilename("BASH")).toBe("snippet.sh");
  });

  test("an unknown or missing language falls back to text", () => {
    expect(suggestedFilename(null)).toBe("snippet.txt");
    expect(suggestedFilename("brainfuck")).toBe("snippet.txt");
  });

  test("the stem never comes from the model's text", () => {
    // Otherwise output could choose what a save dialog appears to be saving.
    expect(suggestedFilename("../../etc/passwd")).toBe("snippet.txt");
    expect(suggestedFilename("sh; rm -rf /")).toBe("snippet.txt");
  });
});

describe("transcript export", () => {
  const entries: Entry[] = [
    { id: "1", role: "user", text: "Fix the ledger bug." },
    { id: "2", role: "reasoning", text: "thinking out loud, at length" },
    { id: "3", role: "assistant", text: "Found it in `total()`." },
    { id: "4", role: "tool", name: "bash", summary: "./run_tests.sh", output: "OK", isError: false, state: "done" },
  ];

  test("carries the conversation and its context", () => {
    const md = toMarkdown(entries, meta);
    expect(md).toContain("# Tao Code transcript");
    expect(md).toContain("zai-org/GLM-5.3");
    expect(md).toContain("$0.0098");
    expect(md).toContain("Fix the ledger bug.");
    expect(md).toContain("Found it in `total()`.");
    expect(md).toContain("./run_tests.sh");
  });

  test("leaves reasoning out", () => {
    expect(toMarkdown(entries, meta)).not.toContain("thinking out loud");
  });

  test("a refused tool call says so", () => {
    const md = toMarkdown(
      [{ id: "1", role: "tool", name: "bash", summary: "rm -rf /", output: null, isError: false, state: "denied" }],
      meta,
    );
    expect(md).toContain("(refused)");
  });

  test("tool output containing a fence cannot break out of its block", () => {
    // A file of Markdown read by the agent would otherwise close the fence
    // early and have the rest read as the document's own prose.
    const md = toMarkdown(
      [{ id: "1", role: "tool", name: "read_file", summary: "README.md", output: "```\nnot the document\n```\n# Fake heading", isError: false, state: "done" }],
      meta,
    );
    const lines = md.split("\n");
    const fences = lines.flatMap((l, i) => (l === "```" ? [i] : []));
    expect(fences).toHaveLength(2);
    // The heading stays *inside* the block, which is the point: it is tool
    // output being quoted, not a section of the document.
    const heading = lines.indexOf("# Fake heading");
    expect(heading).toBeGreaterThan(fences[0]!);
    expect(heading).toBeLessThan(fences[1]!);
    // And the inner fence was neutralised rather than left to close the block.
    expect(md).toContain("ʼʼʼ");
  });

  test("an empty conversation still produces a valid file", () => {
    const md = toMarkdown([], meta);
    expect(md).toContain("# Tao Code transcript");
    expect(md.endsWith("\n")).toBe(true);
  });
});

describe("transcriptFilename", () => {
  const when = new Date(2026, 11, 12, 14, 7);

  test("carries the project and the time, so two saves do not collide", () => {
    // The point: a constant name makes the Save dialog ask "replace?" every
    // time, and that is how a transcript gets lost.
    expect(transcriptFilename("/Users/me/code/ledger", when)).toBe(
      "ledger-2026-12-12-1407.md",
    );
  });

  test("falls back when no project is open", () => {
    expect(transcriptFilename(null, when)).toBe("tao-code-2026-12-12-1407.md");
    expect(transcriptFilename("", when)).toBe("tao-code-2026-12-12-1407.md");
  });

  test("pads single-digit months, days, hours and minutes", () => {
    expect(transcriptFilename("/p/app", new Date(2026, 0, 3, 9, 5))).toBe(
      "app-2026-01-03-0905.md",
    );
  });

  test("replaces characters that are awkward in a filename", () => {
    expect(transcriptFilename("/Users/me/my project (old)", when)).toBe(
      "my-project-old-2026-12-12-1407.md",
    );
  });

  test("caps a very long folder name", () => {
    const name = transcriptFilename("/x/" + "a".repeat(200), when);
    expect(name.length).toBeLessThan(64);
    expect(name.endsWith("-2026-12-12-1407.md")).toBe(true);
  });

  test("ignores a trailing slash on the workspace", () => {
    expect(transcriptFilename("/Users/me/code/ledger/", when)).toBe(
      "ledger-2026-12-12-1407.md",
    );
  });
});

describe("turn effects in the export", () => {
  const effects = (changedFiles: string[], commands: string[]): Entry => ({
    id: "e1",
    role: "effects",
    changedFiles,
    commands,
  });

  test("lists what changed, so prose can be checked against it", () => {
    const md = toMarkdown([effects(["src/a.rs", "notes.md"], ["cargo test"])], {
      model: "m",
      workspace: "/p",
      costUsd: 0,
    });
    expect(md).toContain("changed 2: src/a.rs, notes.md");
    expect(md).toContain("ran 1: cargo test");
  });

  test("says plainly when a turn changed nothing", () => {
    // The case the whole feature is for: a long reply that did nothing.
    const md = toMarkdown([effects([], [])], {
      model: "m",
      workspace: "/p",
      costUsd: 0,
    });
    expect(md).toContain("nothing on disk changed, no command ran");
  });
});
