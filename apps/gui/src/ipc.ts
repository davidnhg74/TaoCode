/**
 * The only place that talks to Rust.
 *
 * Every command is wrapped in a typed function so a renamed command fails at
 * the type level in one file rather than at runtime in several. Errors arrive
 * as strings from the backend, which writes them for a person to read, so they
 * are surfaced as-is rather than re-worded here.
 */

import { invoke, Channel } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import type {
  GuiDecision,
  GuiEvent,
  GuiSettings,
  ModelRow,
  ResumedSession,
  SessionRow,
} from "./types";

export const settingsGet = () => invoke<GuiSettings>("settings_get");

export const settingsSet = (args: {
  model?: string;
  spendCapUsd?: number;
  maxTurns?: number;
}) => invoke<GuiSettings>("settings_set", args);

/** Stores the key after the backend has checked it against the live API. */
export const keySet = (key: string) => invoke<GuiSettings>("key_set", { key });

export const keyClear = () => invoke<GuiSettings>("key_clear");

export const modelsList = () => invoke<ModelRow[]>("models_list");

export const workspaceSet = (path: string) =>
  invoke<GuiSettings>("workspace_set", { path });

export const sessionReset = () => invoke<GuiSettings>("session_reset");

/** Turns plan mode on or off. Takes effect immediately, mid-turn included. */
/** Runs the tool-calling check against one model. Costs a fraction of a cent. */
export const modelVerify = (id: string) =>
  invoke<ModelRow>("model_verify", { id });

export const setPlan = (on: boolean) => invoke<GuiSettings>("set_plan", { on });

export const sessionsList = () => invoke<SessionRow[]>("sessions_list");

/** Reopens a saved conversation. The system prompt is rebuilt, not restored. */
export const sessionResume = (id: string) =>
  invoke<ResumedSession>("session_resume", { id });

/** Deletes one saved conversation and returns what is left. */
export const sessionDelete = (id: string) =>
  invoke<SessionRow[]>("session_delete", { id });

/** Turns permission prompts off, or back on, for this session only. */
export const setBypass = (on: boolean) =>
  invoke<GuiSettings>("set_bypass", { on });

export const sessionCost = () => invoke<number>("session_cost");

export const permissionRespond = (id: number, decision: GuiDecision) =>
  invoke<boolean>("permission_respond", { id, decision });

export const cancel = () => invoke<void>("cancel");

/**
 * Starts a turn. `onEvent` is called until a `finished` or `failed` arrives.
 *
 * A `Channel` rather than a global event: it is point-to-point, which matters
 * when one of the payloads is a diff waiting to be approved.
 */
export function send(
  prompt: string,
  model: string | undefined,
  onEvent: (e: GuiEvent) => void,
): Promise<void> {
  const channel = new Channel<GuiEvent>();
  channel.onmessage = onEvent;
  return invoke<void>("send", { prompt, model, onEvent: channel });
}

/**
 * Asks where to put a file, then writes it.
 *
 * The native save dialog is the consent: the user chooses the location and
 * the system asks about overwriting. Returns the path written, or null if
 * they cancelled.
 */
export async function saveAs(
  suggestedName: string,
  contents: string,
): Promise<string | null> {
  const path = await save({
    defaultPath: suggestedName,
    title: "Save as",
  });
  if (typeof path !== "string") return null;
  await invoke<void>("save_text", { path, contents });
  return path;
}

/** Native folder picker. Returns null if the user cancelled. */
export async function pickFolder(): Promise<string | null> {
  const chosen = await open({
    directory: true,
    multiple: false,
    title: "Choose the project Tao Code will work in",
  });
  return typeof chosen === "string" ? chosen : null;
}

/** Opens a URL in the user's real browser, not in the app's webview. */
export const openExternal = (url: string) => openUrl(url);
