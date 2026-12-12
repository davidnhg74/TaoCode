/**
 * Saved conversations.
 *
 * These files hold excerpts of whatever the agent read — source, config,
 * command output — so deleting one is not housekeeping, it is the only way to
 * get that content off the disk. The delete button therefore says what it
 * removes and asks once, rather than being a quiet icon.
 */

import { useState } from "react";
import * as ipc from "../ipc";
import type { SessionRow } from "../types";

export function History({
  rows,
  onRows,
  onResume,
  busy,
  onClose,
}: {
  rows: SessionRow[];
  onRows: (rows: SessionRow[]) => void;
  onResume: (id: string) => void;
  busy: boolean;
  onClose: () => void;
}) {
  const [confirming, setConfirming] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  return (
    <div className="settings">
      <header className="settings__head">
        <h1 className="settings__title">Conversations</h1>
        <button className="btn btn--ghost" onClick={onClose}>
          Done
        </button>
      </header>

      <div className="settings__scroll">
        <p className="card__lede">
          Every conversation in this project is saved as you work, including one
          that stopped on an error or on the spend cap. They live in{" "}
          <code>.tao/sessions/</code> and are not committed to git.
        </p>

        {error && <p className="field__error">{error}</p>}

        {rows.length === 0 ? (
          <p className="dim">Nothing saved in this project yet.</p>
        ) : (
          <ul className="history">
            {rows.map((r) => (
              <li key={r.id} className="history__row">
                <div className="history__main">
                  <span className="history__label">
                    {r.label || "(no first message)"}
                  </span>
                  <span className="history__meta">
                    {r.age} · {r.exchanges}{" "}
                    {r.exchanges === 1 ? "exchange" : "exchanges"} · $
                    {r.costUsd.toFixed(4)} · <code>{r.model}</code>
                  </span>
                </div>

                {confirming === r.id ? (
                  <div className="history__actions">
                    <span className="history__warn">Delete for good?</span>
                    <button
                      className="btn btn--danger"
                      disabled={busy}
                      onClick={() => {
                        setError(null);
                        ipc
                          .sessionDelete(r.id)
                          .then((left) => {
                            onRows(left);
                            setConfirming(null);
                          })
                          .catch((e: unknown) => setError(String(e)));
                      }}
                    >
                      Delete
                    </button>
                    <button
                      className="btn btn--ghost"
                      onClick={() => setConfirming(null)}
                    >
                      Keep
                    </button>
                  </div>
                ) : (
                  <div className="history__actions">
                    <button
                      className="btn btn--ghost"
                      disabled={busy}
                      onClick={() => onResume(r.id)}
                    >
                      Resume
                    </button>
                    <button
                      className="btn btn--ghost"
                      disabled={busy}
                      onClick={() => setConfirming(r.id)}
                    >
                      Delete…
                    </button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
    </div>
  );
}
