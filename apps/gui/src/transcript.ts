/**
 * Turning a conversation into a Markdown file.
 *
 * Kept out of the component so it can be tested: what gets written to a file
 * the user keeps should not depend on React rendering.
 */

import type { Entry } from "./types";

/** File extension for a fenced block's language tag. */
const EXTENSIONS: Record<string, string> = {
  python: "py",
  py: "py",
  javascript: "js",
  js: "js",
  typescript: "ts",
  ts: "ts",
  tsx: "tsx",
  jsx: "jsx",
  rust: "rs",
  rs: "rs",
  go: "go",
  java: "java",
  c: "c",
  cpp: "cpp",
  "c++": "cpp",
  csharp: "cs",
  ruby: "rb",
  php: "php",
  swift: "swift",
  kotlin: "kt",
  sh: "sh",
  bash: "sh",
  zsh: "sh",
  shell: "sh",
  sql: "sql",
  html: "html",
  css: "css",
  json: "json",
  yaml: "yml",
  yml: "yml",
  toml: "toml",
  xml: "xml",
  markdown: "md",
  md: "md",
  diff: "diff",
  patch: "diff",
};

/**
 * A filename to offer for a code block.
 *
 * Only the extension is derived; the stem is fixed. Taking a name from the
 * model's own text would let it choose where a save dialog starts and what it
 * appears to be, which is not a decision that should come from the output.
 */
/**
 * A name for a saved transcript.
 *
 * Carries the project and the time, for one practical reason: a Save dialog
 * that proposes the same name every time pushes the user into answering
 * "replace?" on every save, which is how a transcript gets lost. With a
 * distinct default, keeping every transcript is what happens if you press
 * Enter, and overwriting an old one takes typing its name — the right way
 * round for an action nothing else can undo.
 *
 * `when` is injected so this is testable without freezing the clock.
 */
export function transcriptFilename(
  workspace: string | null,
  when: Date = new Date(),
): string {
  const folder = (workspace ?? "")
    .split("/")
    .filter(Boolean)
    .at(-1);
  // Anything that is awkward in a filename becomes a dash, and the result is
  // capped: a deep directory name should not produce an unusable one.
  const stem = (folder ?? "tao-code")
    .replace(/[^A-Za-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 40);

  const p2 = (n: number) => String(n).padStart(2, "0");
  // Local time, not UTC: the user is placing this against their own day.
  const stamp =
    `${when.getFullYear()}-${p2(when.getMonth() + 1)}-${p2(when.getDate())}` +
    `-${p2(when.getHours())}${p2(when.getMinutes())}`;

  return `${stem || "tao-code"}-${stamp}.md`;
}

export function suggestedFilename(lang: string | null): string {
  const key = (lang ?? "").toLowerCase();
  const ext = EXTENSIONS[key] ?? "txt";
  return `snippet.${ext}`;
}

/**
 * Renders the conversation as Markdown.
 *
 * Tool output is included but fenced, because the point of saving a
 * transcript is usually to show someone what the agent actually did, and the
 * commands and their results are most of that. Reasoning is left out: it is
 * long, it is not a claim the agent is making, and it is already foldable in
 * the UI for anyone who wants it.
 */
export function toMarkdown(entries: Entry[], meta: {
  model: string;
  workspace: string | null;
  costUsd: number;
  when?: Date;
}): string {
  const when = meta.when ?? new Date();
  const out: string[] = [
    "# Tao Code transcript",
    "",
    `- Date: ${when.toISOString()}`,
    `- Model: ${meta.model}`,
    `- Project: ${meta.workspace ?? "(none chosen)"}`,
    `- Cost: $${meta.costUsd.toFixed(4)}`,
    "",
    "---",
    "",
  ];

  for (const e of entries) {
    switch (e.role) {
      case "user":
        out.push("## You", "", e.text, "");
        break;
      case "assistant":
        out.push("## Tao Code", "", e.text, "");
        break;
      case "tool": {
        const state =
          e.state === "denied" ? " (refused)" : e.isError ? " (error)" : "";
        out.push(`### Tool: \`${e.name}\`${state}`, "", e.summary, "");
        if (e.output) {
          // Fenced so a tool result containing backticks or markdown cannot
          // restructure the document someone else will read.
          out.push("```", fenceSafe(e.output), "```", "");
        }
        break;
      }
      case "notice":
        out.push(`> ${e.text.split("\n").join("\n> ")}`, "");
        break;
      case "effects": {
        // Carried into the export deliberately. A saved transcript showing
        // only the prose loses the one part that can be checked against the
        // filesystem, which is usually why the transcript is being saved.
        const bits: string[] = [];
        if (e.changedFiles.length > 0) {
          bits.push(`changed ${e.changedFiles.length}: ${e.changedFiles.join(", ")}`);
        }
        if (e.commands.length > 0) {
          bits.push(`ran ${e.commands.length}: ${e.commands.join(" ; ")}`);
        }
        out.push(
          `**What this turn did:** ${
            bits.length > 0 ? bits.join(" — ") : "nothing on disk changed, no command ran"
          }`,
          "",
        );
        break;
      }
      case "reasoning":
        break;
    }
  }
  return out.join("\n").replace(/\n{3,}/g, "\n\n") + "\n";
}

/**
 * Makes text safe to put inside a triple-backtick fence.
 *
 * A tool result can contain ``` — a file of Markdown, for instance. Left
 * alone it would close the fence early and the rest would be read as the
 * document's own prose.
 */
function fenceSafe(text: string): string {
  return text.replace(/```/g, "ʼʼʼ");
}
