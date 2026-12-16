/**
 * Project, model, and the cost meter.
 *
 * The meter is here rather than tucked in Settings because it is the only
 * continuous feedback a user gets that this app is spending their money. It
 * shows the cap when there is one, and says plainly when there is not.
 */

import type { GuiSettings, ModelRow } from "../types";

interface Props {
  settings: GuiSettings;
  sessionUsd: number;
  cacheHitRate: number | null;
  busy: boolean;
  onPickFolder: () => void;
  /**
   * The catalogue, or null while it is loading or unavailable. Null is not an
   * error state to report: the sidebar simply shows the model as text, which
   * is what it did before there was anything to pick from.
   */
  models: ModelRow[] | null;
  /** Switches model. Refused by the backend while a turn is running. */
  onPickModel: (id: string) => void;
  onOpenSettings: () => void;
  onNewChat: () => void;
  onOpenHistory: () => void;
  onTogglePlan: (on: boolean) => void;
  /**
   * Mirrors the Settings pane's toggle. Unlike plan mode this takes effect on
   * the next message, not mid-turn: the policy is fixed when the agent is
   * built. The label says so rather than leaving the user to discover it.
   */
  onToggleBypass: (on: boolean) => void;
  onSaveTranscript: () => void;
  /** False when there is nothing worth saving yet. */
  canSaveTranscript: boolean;
}

export function Sidebar({
  settings,
  sessionUsd,
  cacheHitRate,
  busy,
  onPickFolder,
  models,
  onPickModel,
  onOpenSettings,
  onNewChat,
  onOpenHistory,
  onTogglePlan,
  onToggleBypass,
  onSaveTranscript,
  canSaveTranscript,
}: Props) {
  const cap = settings.spendCapUsd;
  const pct = cap ? Math.min(100, (sessionUsd / cap) * 100) : 0;
  const near = cap !== null && sessionUsd >= cap * 0.8;
  const folderName = settings.workspace?.split("/").filter(Boolean).at(-1);

  // Tool support is the filter that matters: the agent cannot work without it,
  // so a model lacking it is not a choice. Being *verified* is not a filter.
  // Nothing is verified until someone runs the check in Settings, and the store
  // is empty on a fresh install, so gating on it left exactly one entry and no
  // picker -- which is how this shipped the first time.
  //
  // The check's result is still worth saying, so it is a label on the option
  // rather than a reason to hide it. The model in use is always included even
  // if it somehow lacks tool support, because a picker that omits the current
  // selection would misreport what is running.
  const pickable = (models ?? []).filter(
    (m) => m.supportsTools || m.id === settings.model,
  );
  const canPick = pickable.length > 1;

  return (
    <aside className="sidebar">
      {/*
        * The window has no native title bar to grab: tauri.conf.json sets
        * `titleBarStyle: Overlay` and `hiddenTitle`, so the webview covers the
        * strip macOS would otherwise let you drag. This element is the
        * replacement. Its children are `pointer-events: none` in CSS, because
        * Tauri reads the attribute off the element under the cursor and a bare
        * child would swallow the drag.
        */}
      <div className="sidebar__brand" data-tauri-drag-region>
        <span className="sidebar__mark" aria-hidden="true">
          &gt;_
        </span>
        <span className="sidebar__name">Tao Code</span>
      </div>

      <button className="picker" onClick={onPickFolder} disabled={busy}>
        <span className="picker__label">
          Project
          {settings.planMode && (
            <span className="badge badge--plan" title="Plan mode: nothing will be changed">
              PLAN
            </span>
          )}
          {settings.bypassPermissions && (
            <span className="badge badge--bypass" title="Permission prompts are off">
              NO PROMPTS
            </span>
          )}
        </span>
        <span className="picker__value">
          {folderName ?? "Choose a folder…"}
        </span>
        {settings.workspace && (
          <span className="picker__path" title={settings.workspace}>
            <bdi>{settings.workspace}</bdi>
          </span>
        )}
      </button>

      <div className="sidebar__block">
        <label className="sidebar__label" htmlFor="sidebar-model">
          Model
        </label>
        {canPick ? (
          <select
            id="sidebar-model"
            className="sidebar__value sidebar__select mono"
            value={settings.model}
            onChange={(e) => onPickModel(e.currentTarget.value)}
            title="Every model that supports tool calling. Settings shows prices, concerns, and runs the tool-calling check."
          >
            {pickable.map((m) => (
              <option key={m.id} value={m.id}>
                {m.id} · ${m.inputPerMtok.toFixed(2)} in / $
                {m.outputPerMtok.toFixed(2)} out per Mtok
                {m.verified === true && " · checked"}
                {m.verified === false && " · check failed"}
                {m.verified === null && " · unchecked"}
              </option>
            ))}
          </select>
        ) : (
          <span className="sidebar__value mono">{settings.model}</span>
        )}
      </div>

      <div className={`meter${near ? " meter--near" : ""}`}>
        <div className="meter__top">
          <span className="sidebar__label">This session</span>
          <span className="meter__amount">${sessionUsd.toFixed(4)}</span>
        </div>
        {cap !== null ? (
          <>
            <div className="meter__track">
              <div className="meter__fill" style={{ width: `${pct}%` }} />
            </div>
            <span className="meter__cap">
              of ${cap.toFixed(2)} cap
              {near && " — close to the limit"}
            </span>
          </>
        ) : (
          <span className="meter__cap meter__cap--warn">
            No spend cap set. Nothing will stop it.
          </span>
        )}
        {cacheHitRate !== null && (
          <span className="meter__cache">
            {Math.round(cacheHitRate * 100)}% of input served from cache
          </span>
        )}
      </div>

      <div className="sidebar__spacer" />

      <div className="sidebar__actions">
        <button className="btn btn--ghost btn--wide" onClick={onNewChat} disabled={busy}>
          New conversation
        </button>
        <button
          className="btn btn--ghost btn--wide"
          onClick={onOpenHistory}
          disabled={busy}
          title="Reopen or delete a saved conversation"
        >
          Conversations…
        </button>
        <button
          className="btn btn--ghost btn--wide"
          onClick={onSaveTranscript}
          disabled={!canSaveTranscript}
          title="Write this conversation to a Markdown file"
        >
          Save transcript…
        </button>
        <button
          className={
            settings.planMode
              ? "btn btn--wide btn--plan-on"
              : "btn btn--ghost btn--wide"
          }
          onClick={() => onTogglePlan(!settings.planMode)}
          title={
            settings.planMode
              ? "Plan mode is on. Click to turn it off."
              : "Investigate and propose, without changing anything."
          }
        >
          {settings.planMode ? "Plan mode: on" : "Plan mode: off"}
        </button>
        <button
          className={
            settings.bypassPermissions
              ? "btn btn--wide btn--bypass-on"
              : "btn btn--ghost btn--wide"
          }
          onClick={() => onToggleBypass(!settings.bypassPermissions)}
          title={
            settings.bypassPermissions
              ? "Prompts are off: the agent edits files and runs commands without asking. Click to turn them back on. Takes effect on your next message."
              : "Skip every permission prompt. The agent will edit files and run shell commands without asking. Takes effect on your next message."
          }
        >
          {settings.bypassPermissions
            ? "Permission prompts: off"
            : "Permission prompts: on"}
        </button>
        <button className="btn btn--ghost btn--wide" onClick={onOpenSettings}>
          Settings
        </button>
      </div>

      <p className="sidebar__fine">
        <span className="sidebar__build" title="Version · commit · build date">
          {settings.build}
        </span>
        <br />
        Unofficial and independent. Not affiliated with Anthropic, Chutes,
        Rayon Labs, or the Opentensor Foundation. You pay for your own usage.
      </p>
    </aside>
  );
}
