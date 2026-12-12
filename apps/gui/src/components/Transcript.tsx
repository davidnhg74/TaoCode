/**
 * The conversation. Tool calls are shown as collapsed rows that expand, so a
 * 30k-character `grep` result does not bury the reply, but is still there to
 * be read — the agent's claims should be checkable.
 */

import { useEffect, useRef, useState } from "react";
import { CopyButton, Markdown } from "../markdown";
import type { Entry } from "../types";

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
  onSaveCode,
}: {
  entries: Entry[];
  busy: boolean;
  /** Absent when the host cannot write files; the button is then not shown. */
  onSaveCode?: (code: string, lang: string | null) => void;
}) {
  const end = useRef<HTMLDivElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const [pinned, setPinned] = useState(true);

  // Follow the output, but stop following the moment the user scrolls up to
  // read something. Yanking someone back to the bottom mid-read is the most
  // irritating thing a streaming view can do.
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const onScroll = () => {
      const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
      setPinned(atBottom);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);

  useEffect(() => {
    if (pinned) end.current?.scrollIntoView({ block: "end" });
  }, [entries, pinned]);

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
            case "notice":
              return (
                <div key={e.id} className={`notice notice--${e.tone}`}>
                  {e.text}
                </div>
              );
          }
        })}
        {busy && entries.at(-1)?.role !== "assistant" && (
          <div className="working">
            <span className="working__dot" />
            working
          </div>
        )}
        <div ref={end} />
      </div>
    </div>
  );
}
