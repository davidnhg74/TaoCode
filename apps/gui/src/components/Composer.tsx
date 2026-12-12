/**
 * The input. Enter sends, Shift+Enter makes a newline — the convention a user
 * arrives with. The textarea grows to a ceiling and then scrolls, so a long
 * paste cannot push the transcript off the screen.
 */

import { useEffect, useRef } from "react";

interface Props {
  value: string;
  onChange: (v: string) => void;
  onSend: () => void;
  onStop: () => void;
  busy: boolean;
  disabled: boolean;
  placeholder: string;
}

const MAX_ROWS_PX = 180;

export function Composer({
  value,
  onChange,
  onSend,
  onStop,
  busy,
  disabled,
  placeholder,
}: Props) {
  const ta = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    const el = ta.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, MAX_ROWS_PX)}px`;
  }, [value]);

  return (
    <div className="composer">
      <textarea
        ref={ta}
        className="composer__input"
        rows={1}
        value={value}
        disabled={disabled}
        placeholder={placeholder}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.shiftKey) {
            e.preventDefault();
            if (!busy && !disabled && value.trim()) onSend();
          }
        }}
      />
      {busy ? (
        <button className="btn btn--danger composer__btn" onClick={onStop}>
          Stop
        </button>
      ) : (
        <button
          className="btn btn--primary composer__btn"
          onClick={onSend}
          disabled={disabled || !value.trim()}
        >
          Send
        </button>
      )}
    </div>
  );
}
