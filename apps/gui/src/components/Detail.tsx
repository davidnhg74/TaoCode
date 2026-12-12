/**
 * Renders the thing the user is being asked to approve.
 *
 * Two shapes arrive here: a unified diff from `edit_file`/`write_file`, and a
 * bare command string from `bash`. Both are shown **verbatim**. No wrapping,
 * no truncation of the middle, no prettifying — if this view and the action
 * disagreed, the approval would be meaningless.
 *
 * Long content scrolls rather than being cut, so "…" can never hide the part
 * that mattered.
 */

interface Props {
  detail: string;
  /** `bash` details are commands, not diffs, and read better unsplit. */
  asCommand?: boolean;
}

type LineKind = "add" | "del" | "meta" | "ctx";

function classify(line: string): LineKind {
  if (line.startsWith("+++") || line.startsWith("---")) return "meta";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "del";
  return "ctx";
}

export function Detail({ detail, asCommand = false }: Props) {
  if (asCommand) {
    return (
      <pre className="detail detail--command">
        <code>{detail}</code>
      </pre>
    );
  }

  const lines = detail.replace(/\n$/, "").split("\n");
  return (
    <pre className="detail detail--diff">
      <code>
        {lines.map((line, i) => (
          <span key={i} className={`diffline diffline--${classify(line)}`}>
            {line === "" ? " " : line}
            {"\n"}
          </span>
        ))}
      </code>
    </pre>
  );
}
