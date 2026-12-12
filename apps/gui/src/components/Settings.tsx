/**
 * Settings: the key, the model, and the two ceilings.
 *
 * ## The key field
 *
 * This is where a user brings their own Chutes key. Rules it follows:
 *
 * * The field is a password input and is **cleared the moment the key is
 *   stored**, so it is not sitting in the DOM for the rest of the session.
 * * The key is sent to Rust and nowhere else. It is checked against the live
 *   API before being stored, so a typo is reported while the user is still
 *   looking at the field rather than at the end of their first request.
 * * Once stored, the app can only ever say *that* a key exists and show a
 *   redacted hint. There is no command that reads it back.
 * * If `CHUTES_API_KEY` is set in the environment, it wins, and the pane says
 *   so — otherwise a user who set that variable would see an empty field and
 *   reasonably conclude the app had lost their key.
 *
 * ## The disclaimer
 *
 * Shown here, next to the key field, in short form. Someone who never opens
 * the README still sees the two things that can cost them: this app runs
 * commands and changes files, and it spends their money.
 */

import { useEffect, useState } from "react";
import type { GuiSettings, ModelRow } from "../types";
import * as ipc from "../ipc";

const KEY_PAGE = "https://chutes.ai/app/api";

function money(n: number): string {
  return `$${n.toFixed(n < 1 ? 3 : 2)}`;
}


interface Props {
  settings: GuiSettings;
  onSettings: (s: GuiSettings) => void;
  onClose: () => void;
}

export function Settings({ settings, onSettings, onClose }: Props) {
  const [key, setKey] = useState("");
  const [keyBusy, setKeyBusy] = useState(false);
  const [keyError, setKeyError] = useState<string | null>(null);
  const [keyOk, setKeyOk] = useState(false);

  const [models, setModels] = useState<ModelRow[] | null>(null);
  const [modelsError, setModelsError] = useState<string | null>(null);
  /** Which model is being checked, so only its own button says so. */
  const [verifying, setVerifying] = useState<string | null>(null);

  // Two real requests against the model. Cheap, but the user is paying, so
  // it never runs on its own — only when they ask for this one model.
  async function runCheck(id: string) {
    setVerifying(id);
    setModelsError(null);
    try {
      const updated = await ipc.modelVerify(id);
      setModels((prev) =>
        prev ? prev.map((m) => (m.id === updated.id ? updated : m)) : prev,
      );
    } catch (e: unknown) {
      setModelsError(String(e));
    } finally {
      setVerifying(null);
    }
  }


  const [cap, setCap] = useState(
    settings.spendCapUsd === null ? "0" : String(settings.spendCapUsd),
  );
  const [turns, setTurns] = useState(String(settings.maxTurns));
  const [saveError, setSaveError] = useState<string | null>(null);

  const [bypassBusy, setBypassBusy] = useState(false);
  const [bypassError, setBypassError] = useState<string | null>(null);

  const envKey = settings.keySource?.includes("environment") ?? false;

  useEffect(() => {
    if (!settings.hasKey) {
      setModels(null);
      return;
    }
    let live = true;
    ipc
      .modelsList()
      .then((m) => live && setModels(m))
      .catch((e) => live && setModelsError(String(e)));
    return () => {
      live = false;
    };
  }, [settings.hasKey]);

  async function saveKey() {
    setKeyBusy(true);
    setKeyError(null);
    setKeyOk(false);
    try {
      const next = await ipc.keySet(key);
      // Out of the DOM as soon as it is stored.
      setKey("");
      setKeyOk(true);
      onSettings(next);
    } catch (e) {
      setKeyError(String(e));
    } finally {
      setKeyBusy(false);
    }
  }

  async function clearKey() {
    try {
      onSettings(await ipc.keyClear());
      setKeyOk(false);
    } catch (e) {
      setKeyError(String(e));
    }
  }

  async function chooseModel(id: string) {
    setSaveError(null);
    try {
      onSettings(await ipc.settingsSet({ model: id }));
    } catch (e) {
      setSaveError(String(e));
    }
  }

  async function saveLimits() {
    setSaveError(null);
    const capNum = Number(cap);
    const turnNum = Number(turns);
    if (!Number.isFinite(capNum) || capNum < 0) {
      setSaveError("the spend cap must be a number, or 0 for no cap");
      return;
    }
    if (!Number.isInteger(turnNum) || turnNum < 1) {
      setSaveError("the step limit must be a whole number of at least 1");
      return;
    }
    try {
      onSettings(
        await ipc.settingsSet({ spendCapUsd: capNum, maxTurns: turnNum }),
      );
    } catch (e) {
      setSaveError(String(e));
    }
  }

  return (
    <div className="settings">
      <header className="settings__head">
        <h1 className="settings__title">Settings</h1>
        <button className="btn btn--ghost" onClick={onClose}>
          Done
        </button>
      </header>

      <div className="settings__scroll">
        {/* ---------------- key ---------------- */}
        <section className="card">
          <h2 className="card__title">Your Chutes API key</h2>
          <p className="card__lede">
            Tao Code ships with no key and no account. You bring your own, and
            you pay Chutes directly for what you use.
          </p>

          {envKey ? (
            <div className="banner banner--info">
              <strong>Using the CHUTES_API_KEY environment variable</strong>
              <span>
                {settings.keyHint} — the environment takes priority over the
                keychain. Unset the variable to use a stored key instead.
              </span>
            </div>
          ) : settings.hasKey ? (
            <div className="banner banner--ok">
              <strong>A key is stored in the macOS Keychain</strong>
              <span>
                {settings.keyHint} — the same entry the <code>tao</code>{" "}
                command-line tool uses.
              </span>
            </div>
          ) : (
            <div className="banner banner--warn">
              <strong>No key yet</strong>
              <span>Tao Code cannot do anything until you add one.</span>
            </div>
          )}

          {!envKey && (
            <div className="field">
              <label className="field__label" htmlFor="key">
                Paste a key
              </label>
              <div className="field__row">
                <input
                  id="key"
                  className="input input--mono"
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder="cpk_…"
                  value={key}
                  disabled={keyBusy}
                  onChange={(e) => {
                    setKey(e.target.value);
                    setKeyError(null);
                    setKeyOk(false);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && key.trim()) saveKey();
                  }}
                />
                <button
                  className="btn btn--primary"
                  onClick={saveKey}
                  disabled={keyBusy || !key.trim()}
                >
                  {keyBusy ? "Checking…" : "Check and save"}
                </button>
                {settings.hasKey && (
                  <button className="btn btn--ghost" onClick={clearKey}>
                    Remove
                  </button>
                )}
              </div>
              <p className="field__hint">
                The key is checked against the Chutes API, then stored in the
                macOS Keychain. It is never written to a file in this project
                and never leaves your machine except to{" "}
                <code>{settings.baseUrl}</code>.
              </p>
              {keyError && <p className="field__error">{keyError}</p>}
              {keyOk && <p className="field__ok">Key checked and stored.</p>}
            </div>
          )}

          <p className="card__foot">
            No key?{" "}
            <button
              className="link"
              onClick={() => void ipc.openExternal(KEY_PAGE)}
            >
              Create one at chutes.ai
            </button>
            . Chutes bills per token and has no free tier.
          </p>
        </section>

        {/* ---------------- disclaimer ---------------- */}
        <section className="card card--danger">
          <h2 className="card__title">Before you use this</h2>
          <ul className="risks">
            <li>
              <strong>It runs shell commands and changes files</strong> in the
              project you choose. It can delete or corrupt your work, including
              through a model's mistake. Use it on code you have committed. The
              permission prompts are the safety mechanism — read them.
            </li>
            <li>
              <strong>It spends your money.</strong> You are responsible for
              every charge on your key, including charges from a runaway loop or
              a misconfiguration. The spend cap below is a convenience computed
              from what the API reports, not a guarantee.
            </li>
          </ul>
          <p className="card__foot">
            Provided <strong>as is</strong>, without warranty of any kind. The
            authors are not liable for any claim or damages arising from its
            use. Tao Code is an independent open-source project and is not
            affiliated with, endorsed by, or sponsored by Anthropic, Chutes,
            Rayon Labs, or the Opentensor Foundation.
          </p>
        </section>

        {/* ---------------- limits ---------------- */}
        <section className="card">
          <h2 className="card__title">Permission prompts</h2>
          <p className="card__lede">
            By default the agent asks before every file change and every shell
            command, and shows you exactly what it will do.
          </p>

          <label className="toggle">
            <input
              type="checkbox"
              checked={settings.bypassPermissions}
              onChange={(e) => {
                const on = e.currentTarget.checked;
                setBypassBusy(true);
                setBypassError(null);
                ipc
                  .setBypass(on)
                  .then(onSettings)
                  .catch((err: unknown) => setBypassError(String(err)))
                  .finally(() => setBypassBusy(false));
              }}
              disabled={bypassBusy}
            />
            <span>
              <strong>Skip every permission prompt</strong>
              <span className="dim">
                {" "}
                — the agent edits files and runs shell commands without asking.
              </span>
            </span>
          </label>

          {bypassError && <p className="field__error">{bypassError}</p>}

          {settings.bypassPermissions && (
            <p className="warn-inline">
              Prompts are off. Nothing will stop a mistaken edit or a destructive
              command, and you will not see either before it happens. Work on
              code you have committed.
            </p>
          )}

          <p className="card__foot">
            This is not saved and switches off when you quit, so it cannot be
            left on and forgotten. “Always allow” in a prompt is the narrower
            option: it remembers that one file, or that exact command, and is
            kept in <code>.tao/settings.json</code>.
          </p>
        </section>

        <section className="card">
          <h2 className="card__title">Limits</h2>
          <div className="grid2">
            <div className="field">
              <label className="field__label" htmlFor="cap">
                Session spend cap (USD)
              </label>
              <input
                id="cap"
                className="input"
                inputMode="decimal"
                value={cap}
                onChange={(e) => setCap(e.target.value)}
              />
              <p className="field__hint">
                0 means no cap. Checked before each request, so it stops within
                one request of the limit rather than exactly on it.
              </p>
            </div>
            <div className="field">
              <label className="field__label" htmlFor="turns">
                Maximum steps per message
              </label>
              <input
                id="turns"
                className="input"
                inputMode="numeric"
                value={turns}
                onChange={(e) => setTurns(e.target.value)}
              />
              <p className="field__hint">
                A ceiling on the agent loop, so a stuck agent stops instead of
                running forever.
              </p>
            </div>
          </div>
          <div className="field__row">
            <button className="btn btn--primary" onClick={saveLimits}>
              Save limits
            </button>
            {!settings.workspace && (
              <span className="field__hint">
                Choose a project first — limits are saved in its{" "}
                <code>.tao/</code> folder.
              </span>
            )}
          </div>
          {saveError && <p className="field__error">{saveError}</p>}
        </section>

        {/* ---------------- models ---------------- */}
        <section className="card">
          <h2 className="card__title">Model</h2>
          <p className="card__lede">
            Prices are read live from the Chutes API, not from a table in this
            app, so they cannot go stale. Only models that support tool calling
            are listed — the agent cannot work without it.
          </p>
          {!settings.hasKey && (
            <p className="field__hint">Add a key to load the model list.</p>
          )}
          {modelsError && <p className="field__error">{modelsError}</p>}
          {models && (
            <div className="models">
              {models.map((m) => {
                const current = m.id === settings.model;
                const busyHere = verifying === m.id;
                return (
                  <div
                    key={m.id}
                    className={`model${current ? " model--current" : ""}`}
                  >
                    <div className="model__top">
                      <span className="model__id">{m.id}</span>
                      <span className="model__price">
                        {money(m.inputPerMtok)} in · {money(m.cacheReadPerMtok)}{" "}
                        cached · {money(m.outputPerMtok)} out
                      </span>
                      {current ? (
                        <span className="tag tag--current">in use</span>
                      ) : (
                        <button
                          className="btn btn--ghost btn--sm"
                          onClick={() => chooseModel(m.id)}
                          disabled={!settings.workspace}
                        >
                          Use
                        </button>
                      )}
                    </div>

                    <div className="model__facts">
                      {m.facts.join(" · ")}
                    </div>

                    {m.concerns.map((c) => (
                      <div key={c} className="model__concern">
                        <span aria-hidden="true">!</span> {c}
                      </div>
                    ))}

                    <div className="model__check">
                      {m.verified === true && (
                        <span className="tag tag--ok" title={m.verifiedNote ?? ""}>
                          tool calling works
                        </span>
                      )}
                      {m.verified === false && (
                        <span className="tag tag--bad" title={m.verifiedNote ?? ""}>
                          check failed
                        </span>
                      )}
                      {m.verified === null && (
                        <span className="model__unchecked">not checked</span>
                      )}
                      {m.verifiedAge && (
                        <span className="model__unchecked">{m.verifiedAge}</span>
                      )}
                      <button
                        className="btn btn--ghost btn--sm"
                        disabled={busyHere || !settings.hasKey}
                        onClick={() => runCheck(m.id)}
                      >
                        {busyHere ? "Checking…" : m.verified === null ? "Check" : "Re-check"}
                      </button>
                    </div>

                    {m.verified === false && m.verifiedNote && (
                      <div className="model__concern">{m.verifiedNote}</div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </section>

        {/* ---------------- project ---------------- */}
        <section className="card">
          <h2 className="card__title">Project</h2>
          {settings.workspace ? (
            <>
              <p className="card__lede mono">{settings.workspace}</p>
              <ul className="facts">
                <li>
                  Instructions:{" "}
                  {settings.instructions ? (
                    <code>{settings.instructions}</code>
                  ) : (
                    <span className="dim">
                      none — add a <code>TAO.md</code> to give the agent
                      project-specific rules
                    </span>
                  )}
                </li>
                <li>
                  Saved permission rules: {settings.savedRules}
                  {settings.savedRules > 0 && (
                    <span className="dim">
                      {" "}
                      — these were granted with “Always allow” and stop the app
                      asking again. They live in{" "}
                      <code>.tao/settings.json</code>.
                    </span>
                  )}
                </li>
              </ul>
            </>
          ) : (
            <p className="card__lede dim">No project chosen.</p>
          )}
        </section>
      </div>
    </div>
  );
}
