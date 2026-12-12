/**
 * Mirrors of the Rust DTOs in `src-tauri/src/dto.rs`.
 *
 * Hand-written rather than generated: the surface is small, and a generator
 * would be one more build step to keep working. The Rust side is the authority
 * — if these disagree, these are wrong.
 *
 * Note what is absent: there is no field anywhere in this file that holds an
 * API key. The backend has no command that returns one.
 */

export type Risk = "read" | "write" | "execute";

export type StopReasonName =
  | "completed"
  | "spendCap"
  | "turnLimit"
  | "repeatedItself"
  | "denied";

export type GuiDecision = "allow" | "allowAlways" | "deny";

export interface GuiSettings {
  baseUrl: string;
  model: string;
  /** Whether a key is stored. Never the key. */
  hasKey: boolean;
  /** Where it came from, for display: the environment wins over the keychain. */
  keySource: string | null;
  /** Redacted, e.g. `cpk_cc19…NP5D`. */
  keyHint: string | null;
  spendCapUsd: number | null;
  maxTurns: number;
  workspace: string | null;
  instructions: string | null;
  savedRules: number;
  /** Every permission prompt is being skipped for this session. */
  bypassPermissions: boolean;
  /** Plan mode: the agent investigates and proposes, but changes nothing. */
  planMode: boolean;
  /** Which build this is, e.g. "0.1.0 · 8287a61 · 2026-12-12". */
  build: string;
}

export interface ModelRow {
  id: string;
  contextLength: number;
  maxOutput: number;
  inputPerMtok: number;
  cacheReadPerMtok: number;
  outputPerMtok: number;
  supportsTools: boolean;
  /** Published facts. Chutes publishes no description, so none is invented. */
  facts: string[];
  /** Things to know before giving it shell access. */
  concerns: string[];
  /** null when Tao Code has never run its tool-calling check. */
  verified: boolean | null;
  verifiedNote: string | null;
  verifiedAge: string | null;
}

/** One saved conversation. */
export interface SessionRow {
  id: string;
  label: string;
  model: string;
  /** Already worded by the backend, e.g. "3 minutes ago". */
  age: string;
  updatedUnix: number;
  costUsd: number;
  exchanges: number;
}

export interface ResumedSession {
  settings: GuiSettings;
  entries: Entry[];
  costUsd: number;
}

/** What a turn actually did, shown next to what the model said about it. */
export interface TurnEffects {
  changedFiles: string[];
  commands: string[];
}

export type GuiEvent =
  /** The app speaking, not the model — a server that was not started, say. */
  | { kind: "notice"; text: string }
  | { kind: "turnStarted"; turn: number }
  | { kind: "reasoning"; text: string }
  | { kind: "text"; text: string }
  | { kind: "toolStarted"; id: string; name: string; summary: string }
  | { kind: "toolAutoApproved"; name: string; reason: string }
  | { kind: "toolDenied"; name: string; summary: string }
  | {
      kind: "toolFinished";
      id: string;
      name: string;
      output: string;
      isError: boolean;
    }
  | {
      kind: "cost";
      turnUsd: number;
      sessionUsd: number;
      cacheHitRate: number;
    }
  | {
      kind: "permission";
      id: number;
      tool: string;
      risk: Risk;
      summary: string;
      /** The diff, or the exact command. Rendered verbatim. */
      detail: string | null;
      subject: string;
    }
  | {
      kind: "finished";
      /** Files the turn changed, as the tool layer recorded them. */
      changedFiles: string[];
      /** Shell commands the turn ran, in order. */
      commands: string[];
      reason: StopReasonName;
      text: string;
      turns: number;
      costUsd: number;
    }
  | { kind: "failed"; message: string };

/** What the transcript is built from. */
export type Entry =
  | { id: string; role: "user"; text: string }
  | { id: string; role: "assistant"; text: string }
  | { id: string; role: "reasoning"; text: string }
  | {
      id: string;
      role: "tool";
      name: string;
      summary: string;
      output: string | null;
      isError: boolean;
      state: "running" | "done" | "denied";
      /** Set when the call ran without asking, with the reason why. */
      autoReason?: string;
    }
  | { id: string; role: "notice"; text: string; tone: "info" | "warn" | "error" }
  /**
   * What the turn actually changed, from the tool layer.
   *
   * Sits at the end of a turn so the model's account of itself can be read
   * next to the record of what happened.
   */
  | {
      id: string;
      role: "effects";
      changedFiles: string[];
      commands: string[];
    };

/** Why a run stopped, in words a user can act on. */
export const STOP_EXPLANATIONS: Record<StopReasonName, string> = {
  completed: "Done.",
  spendCap:
    "Stopped: the session spend cap was reached. Raise it in Settings to continue.",
  turnLimit:
    "Stopped: hit the maximum number of steps without finishing. Try a narrower request.",
  repeatedItself:
    "Stopped: the model kept making the same call. Try rephrasing the request.",
  denied: "Stopped: permission was refused and there was nothing else to try.",
};
