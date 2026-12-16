/**
 * Wires the panes together and turns the backend's event stream into a
 * transcript.
 *
 * The one piece of real logic here is event folding: the agent emits text in
 * small deltas, and a new bubble per delta would be unreadable. Deltas are
 * appended to the trailing assistant entry, and a new one starts only after
 * something else (a tool call, a notice) has intervened.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { Composer } from "./components/Composer";
import { History } from "./components/History";
import { PermissionDialog } from "./components/PermissionDialog";
import { Settings } from "./components/Settings";
import { Sidebar } from "./components/Sidebar";
import { Transcript } from "./components/Transcript";
import * as ipc from "./ipc";
import {
  suggestedFilename,
  toMarkdown,
  transcriptFilename,
} from "./transcript";
import type { ModelRow, SessionRow } from "./types";
import {
  STOP_EXPLANATIONS,
  type Entry,
  type GuiDecision,
  type GuiEvent,
  type GuiSettings,
} from "./types";

type Ask = Extract<GuiEvent, { kind: "permission" }>;

let seq = 0;
const nextId = () => `e${seq++}`;

export default function App() {
  const [settings, setSettings] = useState<GuiSettings | null>(null);
  const [bootError, setBootError] = useState<string | null>(null);
  const [view, setView] = useState<"chat" | "settings" | "history">("chat");
  const [sessions, setSessions] = useState<SessionRow[]>([]);
  const [turnStartedAt, setTurnStartedAt] = useState<number | null>(null);
  /**
   * When the backend last said anything.
   *
   * A spinner proves the window is alive, not that the agent is. A request
   * that stalls after its headers produces no events at all, which is exactly
   * what a healthy slow model also looks like — until you notice nothing has
   * arrived for minutes.
   */
  const [lastEventAt, setLastEventAt] = useState<number | null>(null);

  const [entries, setEntries] = useState<Entry[]>([]);
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [sessionUsd, setSessionUsd] = useState(0);
  const [cacheHitRate, setCacheHitRate] = useState<number | null>(null);

  /** Reason from a `toolAutoApproved`, attached to the `toolStarted` after it. */
  const autoReason = useRef<string | null>(null);

  const [models, setModels] = useState<ModelRow[] | null>(null);

  useEffect(() => {
    ipc
      .settingsGet()
      .then(setSettings)
      .catch((e) => setBootError(String(e)));
  }, []);

  // For the sidebar's picker. Failure is deliberately silent: it needs a key,
  // a project and the network, and none of those being ready yet is the
  // ordinary case at launch, not something to put in the transcript. The
  // sidebar falls back to showing the model as text.
  useEffect(() => {
    if (!settings?.hasKey || !settings.workspace) return;
    let live = true;
    void ipc
      .modelsList()
      .then((rows) => {
        if (live) setModels(rows);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [settings?.hasKey, settings?.workspace]);


  const push = useCallback((e: Entry) => setEntries((prev) => [...prev, e]), []);

  const appendText = useCallback((role: "assistant" | "reasoning", text: string) => {
    setEntries((prev) => {
      const last = prev.at(-1);
      if (last && last.role === role) {
        const updated: Entry = { ...last, text: last.text + text };
        return [...prev.slice(0, -1), updated];
      }
      return [...prev, { id: nextId(), role, text }];
    });
  }, []);

  const noteActivity = useCallback(() => setLastEventAt(Date.now()), []);

  const onEvent = useCallback(
    (e: GuiEvent) => {
      // Every event counts as a sign of life, including ones this switch
      // ignores. The question the indicator answers is "is anything arriving",
      // not "is anything worth rendering arriving".
      noteActivity();
      switch (e.kind) {
        case "notice":
          // Warn, not info: these are things the agent cannot do.
          push({ id: nextId(), role: "notice", text: e.text, tone: "warn" });
          break;
        case "turnStarted":
          break;
        case "text":
          appendText("assistant", e.text);
          break;
        case "reasoning":
          appendText("reasoning", e.text);
          break;
        case "toolAutoApproved":
          autoReason.current = e.reason;
          break;
        case "toolStarted": {
          const reason = autoReason.current;
          autoReason.current = null;
          setEntries((prev) => [
            ...prev,
            {
              id: e.id,
              role: "tool",
              name: e.name,
              summary: e.summary,
              output: null,
              isError: false,
              state: "running",
              ...(reason ? { autoReason: reason } : {}),
            },
          ]);
          break;
        }
        case "toolFinished":
          setEntries((prev) =>
            prev.map((x) =>
              x.role === "tool" && x.id === e.id
                ? { ...x, output: e.output, isError: e.isError, state: "done" }
                : x,
            ),
          );
          break;
        case "toolDenied":
          setEntries((prev) => {
            const i = prev.findLastIndex(
              (x) => x.role === "tool" && x.name === e.name && x.state === "running",
            );
            if (i === -1) {
              return [
                ...prev,
                {
                  id: nextId(),
                  role: "tool",
                  name: e.name,
                  summary: e.summary,
                  output: null,
                  isError: false,
                  state: "denied",
                },
              ];
            }
            const copy = [...prev];
            copy[i] = { ...(copy[i] as Extract<Entry, { role: "tool" }>), state: "denied" };
            return copy;
          });
          break;
        case "cost":
          setSessionUsd(e.sessionUsd);
          setCacheHitRate(e.cacheHitRate);
          break;
        case "permission":
          setAsk(e);
          break;
        case "finished":
          setAsk(null);
          // Appended before the stop notice, so the order read is: what it
          // said, what it did, why it stopped.
          push({
            id: nextId(),
            role: "effects",
            changedFiles: e.changedFiles,
            commands: e.commands,
          });
          setBusy(false);
          setTurnStartedAt(null);
          setSessionUsd(e.costUsd);
          if (e.reason !== "completed") {
            push({
              id: nextId(),
              role: "notice",
              text: STOP_EXPLANATIONS[e.reason],
              tone: e.reason === "spendCap" ? "warn" : "info",
            });
          }
          break;
        case "failed":
          setAsk(null);
          setBusy(false);
          setTurnStartedAt(null);
          push({ id: nextId(), role: "notice", text: e.message, tone: "error" });
          break;
      }
    },
    [appendText, push, noteActivity],
  );

  async function onSend() {
    const prompt = draft.trim();
    if (!prompt || !settings) return;
    setDraft("");
    setBusy(true);
    setTurnStartedAt(Date.now());
    setLastEventAt(Date.now());
    push({ id: nextId(), role: "user", text: prompt });
    try {
      await ipc.send(prompt, undefined, onEvent);
    } catch (e) {
      setBusy(false);
      setTurnStartedAt(null);
      push({ id: nextId(), role: "notice", text: String(e), tone: "error" });
    }
  }

  async function onDecide(decision: GuiDecision) {
    const current = ask;
    setAsk(null);
    if (!current) return;
    try {
      await ipc.permissionRespond(current.id, decision);
      if (decision === "allowAlways") {
        // A new standing rule exists; reflect it in the sidebar's counts.
        setSettings(await ipc.settingsGet());
      }
    } catch (e) {
      push({ id: nextId(), role: "notice", text: String(e), tone: "error" });
    }
  }

  async function onStop() {
    try {
      await ipc.cancel();
      push({
        id: nextId(),
        role: "notice",
        text: "Stopping. A request already in flight will finish — those tokens are already being billed.",
        tone: "info",
      });
    } catch (e) {
      push({ id: nextId(), role: "notice", text: String(e), tone: "error" });
    }
  }

  async function onPickFolder() {
    const path = await ipc.pickFolder();
    if (!path) return;
    try {
      setSettings(await ipc.workspaceSet(path));
      setEntries([]);
      setSessionUsd(0);
      setCacheHitRate(null);
    } catch (e) {
      push({ id: nextId(), role: "notice", text: String(e), tone: "error" });
    }
  }

  async function onNewChat() {
    try {
      setSettings(await ipc.sessionReset());
      setEntries([]);
      setSessionUsd(0);
      setCacheHitRate(null);
    } catch (e) {
      push({ id: nextId(), role: "notice", text: String(e), tone: "error" });
    }
  }

  const onTogglePlan = useCallback(
    (on: boolean) => {
      void ipc
        .setPlan(on)
        .then(setSettings)
        .catch((e: unknown) => {
          push({
            id: nextId(),
            role: "notice",
            text: "Could not change plan mode: " + String(e),
            tone: "error",
          });
        });
    },
    [push],
  );

  // Switching model drops the live conversation, so the backend refuses it
  // while a turn is running and says so. Reported through the transcript for
  // the same reason as the permission toggle: a picker that silently snaps
  // back to its old value is unreadable.
  const onPickModel = useCallback(
    (id: string) => {
      void ipc
        .settingsSet({ model: id })
        .then(setSettings)
        .catch((e: unknown) => {
          push({
            id: nextId(),
            role: "notice",
            text: "Could not change the model: " + String(e),
            tone: "error",
          });
        });
    },
    [push],
  );

  // Mirrors the Settings toggle. The backend refuses this while a turn is
  // running, so the failure is reported where the user is already looking —
  // the transcript — rather than swallowed. A toggle that appears to do
  // nothing is the whole reason this control was hard to trust.
  const onToggleBypass = useCallback(
    (on: boolean) => {
      void ipc
        .setBypass(on)
        .then(setSettings)
        .catch((e: unknown) => {
          push({
            id: nextId(),
            role: "notice",
            text: "Could not change permission prompts: " + String(e),
            tone: "error",
          });
        });
    },
    [push],
  );

  const openHistory = useCallback(() => {
    void ipc
      .sessionsList()
      .then(setSessions)
      .then(() => setView("history"))
      .catch((e: unknown) => {
        push({
          id: nextId(),
          role: "notice",
          text: "Could not list saved conversations: " + String(e),
          tone: "error",
        });
      });
  }, [push]);

  const onResume = useCallback(
    (id: string) => {
      void ipc
        .sessionResume(id)
        .then((r) => {
          // Replaces the window's conversation wholesale. Appending would
          // show one conversation as the continuation of another.
          setEntries(r.entries);
          setSettings(r.settings);
          setSessionUsd(r.costUsd);
          setCacheHitRate(null);
          setView("chat");
        })
        .catch((e: unknown) => {
          push({
            id: nextId(),
            role: "notice",
            text: "Could not reopen that conversation: " + String(e),
            tone: "error",
          });
          setView("chat");
        });
    },
    [push],
  );

  const onSaveCode = useCallback(
    (code: string, lang: string | null) => {
      void ipc.saveAs(suggestedFilename(lang), code).catch((e: unknown) => {
        push({
          id: nextId(),
          role: "notice",
          text: "Could not save: " + String(e),
          tone: "error",
        });
      });
    },
    [push],
  );

  const onSaveTranscript = useCallback(() => {
    // Null until the first settings load finishes. These hooks sit above the
    // boot guards below, because a hook that runs on some renders and not
    // others is a React error, not a style choice.
    if (!settings) return;
    const md = toMarkdown(entries, {
      model: settings.model,
      workspace: settings.workspace,
      costUsd: sessionUsd,
    });
    void ipc
      .saveAs(transcriptFilename(settings.workspace), md).catch((e: unknown) => {
      push({
        id: nextId(),
        role: "notice",
        text: "Could not save the transcript: " + String(e),
        tone: "error",
      });
    });
  }, [entries, settings, sessionUsd, push]);

  if (bootError) {
    return (
      <div className="boot boot--error">
        <h1>Tao Code could not start</h1>
        <p>{bootError}</p>
      </div>
    );
  }
  if (!settings) {
    return <div className="boot">Starting…</div>;
  }

  const blocked = !settings.hasKey || !settings.workspace;
  const placeholder = !settings.hasKey
    ? "Add your Chutes API key in Settings first."
    : !settings.workspace
      ? "Choose a project folder first."
      : "Ask for a change, or describe a bug. Enter sends, Shift+Enter for a new line.";

  // Saving goes through the native dialog, which is where the user chooses
  // the location and confirms any overwrite. Failures are shown in the
  // transcript rather than swallowed: a save that silently did nothing is
  // worse than one that says why.
  return (
    <div className="app">
      <Sidebar
        settings={settings}
        sessionUsd={sessionUsd}
        cacheHitRate={cacheHitRate}
        busy={busy}
        onPickFolder={onPickFolder}
        models={models}
        onPickModel={onPickModel}
        onOpenSettings={() => setView("settings")}
        onNewChat={onNewChat}
        onOpenHistory={openHistory}
        onTogglePlan={onTogglePlan}
        onToggleBypass={onToggleBypass}
        onSaveTranscript={onSaveTranscript}
        canSaveTranscript={entries.length > 0}
      />

      <main className="main">
        {/*
          * The right pane's half of the title bar. `titleBarStyle: Overlay`
          * means the webview covers the strip macOS would let you drag, and
          * the sidebar's brand only covers the left column. In flow rather
          * than positioned over the transcript: an absolute strip would make
          * the top of the conversation unselectable, which is a worse trade
          * than the whitespace.
          */}
        <div className="main__titlebar" data-tauri-drag-region aria-hidden="true" />
        {view === "history" ? (
          <History
            rows={sessions}
            onRows={setSessions}
            onResume={onResume}
            busy={busy}
            onClose={() => setView("chat")}
          />
        ) : view === "settings" ? (
          <Settings
            settings={settings}
            onSettings={setSettings}
            onClose={() => setView("chat")}
          />
        ) : (
          <>
            {blocked && (
              <div className="setup" role="status">
                <div className="setup__body">
                  <strong className="setup__title">
                    {!settings.hasKey
                      ? "Add your Chutes API key to start"
                      : "Choose a project folder to start"}
                  </strong>
                  <span className="setup__lede">
                    {!settings.hasKey
                      ? "Tao Code ships with no key and no account. Paste your own cpk_ key in Settings; it is stored in the macOS Keychain and goes nowhere but llm.chutes.ai."
                      : "Pick the folder the agent should work in. It reads and edits files there, so choose a project you have committed."}
                  </span>
                </div>
                <button
                  type="button"
                  className="btn btn--primary"
                  onClick={() => {
                    if (settings.hasKey) onPickFolder();
                    else setView("settings");
                  }}
                >
                  {settings.hasKey ? "Choose folder…" : "Open Settings"}
                </button>
              </div>
            )}
            {settings.planMode && (
              <div className="plan-banner" role="status">
                <span className="plan-banner__mark">◆</span>
                <span>
                  Plan mode. The agent reads and proposes; every file change and
                  shell command is refused until you approve a plan.
                </span>
                <span className="bypass-banner__spacer" />
                <button
                  type="button"
                  className="ghost ghost--sm"
                  onClick={() => onTogglePlan(false)}
                >
                  Turn off
                </button>
              </div>
            )}
            {settings.bypassPermissions && (
              <div className="bypass-banner" role="status">
                <span className="bypass-banner__mark">!</span>
                <span>
                  Permission prompts are off. The agent edits files and runs
                  shell commands without asking.
                </span>
                <span className="bypass-banner__spacer" />
                <button
                  type="button"
                  className="ghost ghost--sm"
                  disabled={busy}
                  onClick={() => {
                    void ipc.setBypass(false).then(setSettings);
                  }}
                >
                  Turn back on
                </button>
              </div>
            )}
            {entries.length === 0 && (
              <div className="welcome">
                <h1 className="welcome__title">Tao Code</h1>
                <p className="welcome__lede">
                  A coding agent that runs on Chutes, with your own API key.
                </p>
                <ul className="welcome__list">
                  {settings.planMode ? (
                    <li>
                      Plan mode is on. It reads and investigates, then proposes
                      a plan. Nothing on disk changes until you approve one.
                    </li>
                  ) : settings.bypassPermissions ? (
                    <li>
                      Permission prompts are off for this session. It changes
                      files and runs commands without asking, and you will not
                      see them first.
                    </li>
                  ) : (
                    <>
                      <li>
                        It reads files freely, and asks before every file change
                        and every shell command.
                      </li>
                      <li>
                        You will see the exact diff or the exact command before
                        it happens.
                      </li>
                    </>
                  )}
                  <li>
                    Work on a project you have committed. It can get things
                    wrong.
                  </li>
                </ul>
              </div>
            )}
            <Transcript
          turnStartedAt={turnStartedAt}
          lastEventAt={lastEventAt} entries={entries} busy={busy} onSaveCode={onSaveCode} />
            <Composer
              value={draft}
              onChange={setDraft}
              onSend={onSend}
              onStop={onStop}
              busy={busy}
              disabled={blocked}
              placeholder={placeholder}
            />
          </>
        )}
      </main>

      {ask && <PermissionDialog ask={ask} onDecide={onDecide} />}
    </div>
  );
}
