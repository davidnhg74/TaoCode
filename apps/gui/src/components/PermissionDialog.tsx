/**
 * The permission prompt. This is the app's safety mechanism, so its defaults
 * matter more than its looks:
 *
 * * **Nothing is pre-selected.** There is no default button that Enter or a
 *   stray keypress can fire. The user has to say which one.
 * * **Escape refuses.** So does closing the window, and so does walking away
 *   until it times out — the backend treats a missing answer as a denial.
 * * **"Always" names what it will stop asking about**, because "Always allow"
 *   with no subject is a blank cheque the user cannot evaluate.
 * * The backdrop is **not** click-to-dismiss. Dismissing is a decision; it
 *   should be made on a button, not by a misplaced click.
 */

import { useEffect, useRef } from "react";
import type { GuiDecision, GuiEvent } from "../types";
import { Detail } from "./Detail";

type Ask = Extract<GuiEvent, { kind: "permission" }>;

interface Props {
  ask: Ask;
  onDecide: (decision: GuiDecision) => void;
}

const RISK_LABEL: Record<Ask["risk"], string> = {
  read: "reads a file",
  write: "changes a file on disk",
  execute: "runs a shell command",
};

export function PermissionDialog({ ask, onDecide }: Props) {
  const panel = useRef<HTMLDivElement>(null);

  useEffect(() => {
    // Escape refuses, which matches every other "no answer" path.
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onDecide("deny");
      }
    };
    document.addEventListener("keydown", onKey);
    panel.current?.focus();
    return () => document.removeEventListener("keydown", onKey);
  }, [onDecide]);

  return (
    <div className="scrim" role="presentation">
      <div
        className="dialog"
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="perm-title"
        tabIndex={-1}
        ref={panel}
      >
        <header className="dialog__head">
          <span className={`risk risk--${ask.risk}`}>{ask.risk}</span>
          <h2 id="perm-title" className="dialog__title">
            {ask.summary}
          </h2>
        </header>

        <p className="dialog__why">
          This {RISK_LABEL[ask.risk]}. Here is exactly what will happen:
        </p>

        {ask.detail ? (
          <Detail detail={ask.detail} asCommand={ask.tool === "bash"} />
        ) : (
          <p className="dialog__why">
            The tool reported no detail to show. Refuse unless you know why it
            is running.
          </p>
        )}

        <footer className="dialog__actions">
          <button className="btn btn--danger" onClick={() => onDecide("deny")}>
            Refuse
          </button>
          <div className="dialog__spacer" />
          <button
            className="btn btn--ghost"
            onClick={() => onDecide("allowAlways")}
            title={`Stop asking about: ${ask.subject}`}
          >
            Always allow <code className="btn__subject">{ask.subject}</code>
          </button>
          <button className="btn btn--primary" onClick={() => onDecide("allow")}>
            Allow once
          </button>
        </footer>

        <p className="dialog__fineprint">
          Escape, or closing this window, refuses. An unanswered prompt is
          refused automatically.
        </p>
      </div>
    </div>
  );
}
