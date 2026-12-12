/**
 * The "still running" indicator.
 *
 * Three things a waiting user actually wants to know, in order: is it alive,
 * what is it doing, and how long has it been. A spinner alone answers only the
 * first, and answers it badly — a CSS animation keeps spinning after the
 * backend has died, so it proves the browser is alive, not the agent.
 *
 * The elapsed counter is what makes it honest: it comes from real time, and a
 * number that keeps climbing past what the task should take is the signal to
 * press Stop. That is why the Stop hint appears on its own after a while.
 */

import { useEffect, useRef, useState } from "react";
import type { Entry } from "../types";

/** Frames of the glyph. Braille, so every frame is the same width. */
const FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/** How often the glyph advances, in ms. */
const FRAME_MS = 80;

/** How long before the indicator mentions that Stop exists, in seconds. */
export const STOP_HINT_AFTER = 45;

/**
 * What to call what is happening right now.
 *
 * Derived from the transcript rather than tracked separately: the entries are
 * already the truth about what the agent did last, and a second source would
 * be one more thing to keep in step.
 */
export function activityLabel(entries: Entry[]): string {
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i];
    if (!e) continue;
    if (e.role === "tool") {
      // A running tool is the most specific thing we can say.
      if (e.state === "running") {
        return e.summary || e.name;
      }
      // The last thing it did has finished, so it is deciding what is next.
      return "Thinking";
    }
    if (e.role === "assistant" || e.role === "reasoning") return "Writing";
    if (e.role === "user") return "Thinking";
  }
  return "Thinking";
}

/** Seconds, then minutes and seconds once that stops being readable. */
export function elapsedText(seconds: number): string {
  if (seconds < 60) return `${seconds}s`;
  const m = Math.floor(seconds / 60);
  const s = seconds % 60;
  return `${m}m ${String(s).padStart(2, "0")}s`;
}

export function Working({
  entries,
  startedAt,
}: {
  entries: Entry[];
  /** `Date.now()` when this turn began. */
  startedAt: number;
}) {
  const [frame, setFrame] = useState(0);
  const [seconds, setSeconds] = useState(() =>
    Math.max(0, Math.floor((Date.now() - startedAt) / 1000)),
  );
  const reduced = useRef(
    typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches,
  );

  useEffect(() => {
    // Honour the system setting. A perpetual animation is exactly the kind of
    // motion people turn that setting on to avoid, and the elapsed counter
    // still says everything that matters.
    if (reduced.current) return;
    const id = window.setInterval(
      () => setFrame((f) => (f + 1) % FRAMES.length),
      FRAME_MS,
    );
    return () => window.clearInterval(id);
  }, []);

  useEffect(() => {
    // Measured against the clock, not counted up, so a throttled background
    // tab does not under-report how long the user has been waiting.
    const id = window.setInterval(
      () => setSeconds(Math.max(0, Math.floor((Date.now() - startedAt) / 1000))),
      500,
    );
    return () => window.clearInterval(id);
  }, [startedAt]);

  const label = activityLabel(entries);

  return (
    <div className="working" role="status" aria-live="polite">
      <span className="working__glyph" aria-hidden="true">
        {reduced.current ? FRAMES[0] : FRAMES[frame]}
      </span>
      <span className="working__label">{label}…</span>
      <span className="working__time">{elapsedText(seconds)}</span>
      {seconds >= STOP_HINT_AFTER && (
        <span className="working__hint">Stop ends the turn</span>
      )}
    </div>
  );
}
