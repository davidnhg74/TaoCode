/**
 * The conversation. Tool calls are shown as collapsed rows that expand, so a
 * 30k-character `grep` result does not bury the reply, but is still there to
 * be read — the agent's claims should be checkable.
 */

import { useEffect, useRef, useState } from "react";
import { CopyButton, Markdown } from "../markdown";
import type { Entry } from "../types";
import { Working } from "./Working";

function ToolRow({ entry }: { entry: Extract<Entry, { role: "tool" }> }) {
  const [open, setOpen] = useState(false);
  const hasOutput = entry.output !== null && entry.output.length > 0;

  return (
    <div className={`tool tool--${entry.state}`}>
      <button
        className="tool__head"
        onClick={() => setOpen((o) => !o)}
        disabled={!hasOutput}
        aria-expanded={open}
      >
        <span className="tool__name">{entry.name}</span>
        <span className="tool__summary">{entry.summary}</span>
        {entry.state === "running" && <span className="tool__spinner" aria-label="running" />}
        {entry.state === "denied" && <span className="tool__tag tool__tag--denied">refused</span>}
        {entry.isError && <span className="tool__tag tool__tag--error">error</span>}
        {entry.autoReason && (
          <span className="tool__tag" title={entry.autoReason}>
            {entry.autoReason}
          </span>
        )}
        {hasOutput && <span className="tool__chev">{open ? "−" : "+"}</span>}
      </button>
      {open && hasOutput && (
        <pre className="tool__out">
          <code>{entry.output}</code>
        </pre>
      )}
    </div>
  );
}

function Reasoning({ text }: { text: string }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="reasoning">
      <button className="reasoning__toggle" onClick={() => setOpen((o) => !o)}>
        {open ? "Hide thinking" : "Show thinking"}
      </button>
      {open && <div className="reasoning__body">{text}</div>}
    </div>
  );
}

export function Transcript({
  entries,
  busy,
  turnStartedAt,
  lastEventAt,
  onSaveCode,
}: {
  entries: Entry[];
  busy: boolean;
  /** `Date.now()` when the running turn began, or null when idle. */
  turnStartedAt: number | null;
  /** When the backend last said anything, for the stall warning. */
  lastEventAt: number | null;
  /** Absent when the host cannot write files; the button is then not shown. */
  onSaveCode?: (code: string, lang: string | null) => void;
}) {
  const end = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  // Refs, not state: these change on every scroll event and nothing renders
  // from them, so state here would be re-rendering the whole transcript
  // during streaming for no visible effect.
  const pinned = useRef(true);
  /** The scrollTop auto-follow last set, so its own event can be ignored. */
  const lastAuto = useRef(-1);

  // Follow the output, but stop following the moment the user scrolls up to
  // read something. Yanking someone back to the bottom mid-read is the most
  // irritating thing a streaming view can do.
  //
  // The subtlety that made this wrong before: a `scroll` event does not say
  // who caused it. Auto-follow fires one too, and it arrives a frame later —
  // by which time more text has arrived and `scrollHeight` has grown, so the
  // "am I at the bottom" test fails and following switches itself off for the
  // rest of the turn. Comparing against the position we last set tells our
  // own scroll from a real one, and unlike watching `wheel` it also covers
  // dragging the scrollbar.
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const onScroll = () => {
      if (Math.abs(el.scrollTop - lastAuto.current) < 2) return;
      pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);

  // Scrolls this container and nothing else.
  //
  // `scrollIntoView` was wrong here: it scrolls *every* ancestor scroll
  // container, so once anything above this was scrollable, each streamed
  // chunk dragged the whole window and took the sidebar with it. Setting
  // scrollTop cannot reach outside this element.
  useEffect(() => {
    if (!pinned.current) return;
    const el = scroller.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    // The browser clamps this, so read it back rather than assuming.
    lastAuto.current = el.scrollTop;
  }, [entries]);

  return (
    <div className="transcript" ref={scroller}>
      <div className="transcript__inner">
        {entries.map((e) => {
          switch (e.role) {
            case "user":
              return (
                <div key={e.id} className="bubble bubble--user">
                  {e.text}
                </div>
              );
            case "assistant":
              return (
                <div key={e.id} className="bubble bubble--assistant">
                  <Markdown
                    text={e.text}
                    {...(onSaveCode ? { onSaveCode } : {})}
                  />
                  <div className="bubble__actions">
                    {/* The raw markdown, not the rendered text: pasting this
                        into an editor or an issue should reproduce what the
                        model actually wrote. */}
                    <CopyButton text={e.text} label="Copy markdown" />
                  </div>
                </div>
              );
            case "reasoning":
              return <Reasoning key={e.id} text={e.text} />;
            case "tool":
              return <ToolRow key={e.id} entry={e} />;
            case "effects": {
              const n = e.changedFiles.length;
              const c = e.commands.length;
              return (
                <div key={e.id} className="effects">
                  <span className="effects__mark" aria-hidden="true">
                    ✓
                  </span>
                  {n === 0 && c === 0 ? (
                    // The important case. A long, confident reply that
                    // changed nothing is the shape of a model describing
                    // work instead of doing it.
                    <span className="effects__none">
                      Nothing on disk changed, and no command ran.
                    </span>
                  ) : (
                    <span className="effects__body">
                      {n > 0 && (
                        <>
                          <strong>
                            {n} {n === 1 ? "file" : "files"} changed:
                          </strong>{" "}
                          <span className="mono">{e.changedFiles.join(", ")}</span>
                        </>
                      )}
                      {n > 0 && c > 0 && <br />}
                      {c > 0 && (
                        <>
                          <strong>
                            {c} {c === 1 ? "command" : "commands"}:
                          </strong>{" "}
                          <span className="mono">{e.commands.join(" · ")}</span>
                        </>
                      )}
                    </span>
                  )}
                </div>
              );
            }
            case "notice":
              return (
                <div key={e.id} className={`notice notice--${e.tone}`}>
                  {e.text}
                </div>
              );
          }
        })}
        {busy && turnStartedAt !== null && (
          <Working
            entries={entries}
            startedAt={turnStartedAt}
            lastEventAt={lastEventAt}
          />
        )}
        <div ref={end} />
      </div>
    </div>
  );
}
