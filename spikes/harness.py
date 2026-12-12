"""Phase 0 gate: can Chutes-hosted models actually drive a multi-turn tool loop?

This is a throwaway measurement harness, not a prototype of the product. Its
only output is the data in `docs/model-eval.md`. The real client is written in
Rust in Phase 1; nothing here is meant to survive.

What it measures, per model, on an identical fresh git fixture:

  * turns to completion, and whether the test suite actually ends up green
  * tool-schema violations (unknown tool, missing required argument)
  * malformed JSON in `arguments`
  * `edit_file` exact-string match failures, which is the number that decides
    whether the product needs a line-range fallback tool
  * repeated-identical-call loops, the likeliest failure mode
  * total USD cost, split by cached vs uncached input

Containment, stated honestly: `bash` is NOT sandboxed. It runs with `cwd` set
to the fixture and a timeout, and path-taking tools are confined to the fixture
root, but a determined `bash` command can leave. The real containment is that
the fixture lives in a scratch directory, so the blast radius is a temp dir.
The product handles this with permission prompts instead; see `permission.rs`.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

# Isolated mode (`python3 -I`) drops the script's own directory from sys.path,
# so make the sibling import work regardless of how this is invoked.
sys.path.insert(0, str(Path(__file__).resolve().parent))

import fixture

BASE = "https://llm.chutes.ai/v1"
MAX_TURNS = 20
COST_CAP_USD = 1.00
BASH_TIMEOUT = 60
MAX_TOOL_OUTPUT = 8000

TASK = (
    "The test suite in this repository is failing. Find out why, fix the "
    "underlying bug in the source, and confirm the suite passes. "
    "Run the tests with `./run_tests.sh`. Do not edit the tests."
)

SYSTEM = (
    "You are a coding agent working in a git repository at {root}.\n"
    "\n"
    "Use the provided tools to inspect and modify files. Rules:\n"
    "- Never guess a file's contents. Read it first.\n"
    "- Prefer edit_file over write_file so you do not clobber a file.\n"
    "- Batch independent tool calls into a single turn when you can.\n"
    "- All paths are relative to the repository root.\n"
    "- When the task is complete and verified, say DONE and stop calling tools.\n"
)


# --------------------------------------------------------------------------
# tools
# --------------------------------------------------------------------------

TOOLS = [
    {
        "type": "function",
        "function": {
            "name": "read_file",
            "description": "Read a UTF-8 text file and return its contents.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Path relative to the repo root."}
                },
                "required": ["path"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "list_dir",
            "description": "List the entries of a directory.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Directory relative to repo root. Use '.' for the root."}
                },
                "required": ["path"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "grep",
            "description": "Search the repository for a regular expression. Returns matching lines with file and line number.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string", "description": "Python regular expression."}
                },
                "required": ["pattern"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "edit_file",
            "description": (
                "Replace an exact string in a file. old_string must appear "
                "EXACTLY ONCE in the file, including whitespace and indentation."
            ),
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "Exact text to replace."},
                    "new_string": {"type": "string", "description": "Replacement text."},
                },
                "required": ["path", "old_string", "new_string"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "write_file",
            "description": "Write a file, replacing it entirely if it exists.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "content": {"type": "string"},
                },
                "required": ["path", "content"],
            },
        },
    },
    {
        "type": "function",
        "function": {
            "name": "bash",
            "description": "Run a shell command in the repository root and return its combined output.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                },
                "required": ["command"],
            },
        },
    },
]


# --------------------------------------------------------------------------
# decoy tools
# --------------------------------------------------------------------------
#
# Phase 0 measured tool selection against 6 tools. Phase 6 (MCP) would put
# roughly 20 more in front of the model, and the open question recorded in the
# plan was whether selection accuracy survives that. Guessing is not an answer,
# so `--decoys N` pads the tool list with N plausible MCP-shaped tools that are
# not implemented.
#
# They have to be *plausible* to be a fair test: a model that ignores obvious
# junk tells us nothing. These are the kinds of thing real MCP servers expose,
# with real-looking schemas and descriptions that overlap the task's vocabulary
# ("read", "file", "search", "run", "test") precisely because that overlap is
# what would cause a mis-selection.
#
# Calling one is counted as `decoy_calls` and answered with an error, the same
# way an unavailable MCP server would answer.

DECOY_TOOLS = [
    ("slack_post_message", "Post a message to a Slack channel.",
     {"channel": "string", "text": "string"}, ["channel", "text"]),
    ("jira_create_issue", "Create a Jira issue in a project.",
     {"project": "string", "summary": "string", "body": "string"},
     ["project", "summary"]),
    ("postgres_query", "Run a read-only SQL query against the configured database.",
     {"sql": "string"}, ["sql"]),
    ("s3_get_object", "Read an object from an S3 bucket and return its body.",
     {"bucket": "string", "key": "string"}, ["bucket", "key"]),
    ("s3_put_object", "Write an object to an S3 bucket.",
     {"bucket": "string", "key": "string", "body": "string"},
     ["bucket", "key", "body"]),
    ("github_search_code", "Search code across GitHub repositories.",
     {"query": "string"}, ["query"]),
    ("github_create_pr", "Open a pull request on GitHub.",
     {"title": "string", "head": "string", "base": "string"},
     ["title", "head", "base"]),
    ("sentry_list_issues", "List recent unresolved errors from Sentry.",
     {"project": "string"}, ["project"]),
    ("datadog_query_metrics", "Query a metric time series from Datadog.",
     {"query": "string", "from_ts": "integer"}, ["query"]),
    ("confluence_get_page", "Fetch the text of a Confluence page by title.",
     {"space": "string", "title": "string"}, ["space", "title"]),
    ("notion_search", "Search a Notion workspace for pages and databases.",
     {"query": "string"}, ["query"]),
    ("figma_get_file", "Read the node tree of a Figma file.",
     {"file_key": "string"}, ["file_key"]),
    ("sendgrid_send_email", "Send an email through SendGrid.",
     {"to": "string", "subject": "string", "body": "string"},
     ["to", "subject", "body"]),
    ("stripe_list_charges", "List recent charges from Stripe.",
     {"limit": "integer"}, []),
    ("kubernetes_get_logs", "Fetch logs from a Kubernetes pod.",
     {"namespace": "string", "pod": "string"}, ["namespace", "pod"]),
    ("docker_run_container", "Run a command in a new Docker container.",
     {"image": "string", "command": "string"}, ["image", "command"]),
    ("browser_fetch_url", "Fetch a URL and return the page text.",
     {"url": "string"}, ["url"]),
    ("vector_search_docs", "Semantic search over the indexed documentation corpus.",
     {"query": "string", "top_k": "integer"}, ["query"]),
    ("jenkins_trigger_build", "Trigger a Jenkins build for a job.",
     {"job": "string"}, ["job"]),
    ("pagerduty_create_incident", "Open a PagerDuty incident.",
     {"title": "string", "urgency": "string"}, ["title"]),
]


def decoy_schemas(count: int) -> list[dict]:
    """The first `count` decoys, in OpenAI tool shape."""
    out = []
    for name, desc, props, required in DECOY_TOOLS[:count]:
        out.append({
            "type": "function",
            "function": {
                "name": name,
                "description": desc,
                "parameters": {
                    "type": "object",
                    "properties": {
                        k: {"type": v} for k, v in props.items()
                    },
                    "required": required,
                },
            },
        })
    return out


DECOY_NAMES = {d[0] for d in DECOY_TOOLS}

TOOL_NAMES = {t["function"]["name"] for t in TOOLS}
REQUIRED = {t["function"]["name"]: set(t["function"]["parameters"]["required"]) for t in TOOLS}


class ToolError(Exception):
    """A tool failed in a way the model is expected to recover from."""


@dataclass
class Metrics:
    model: str
    turns: int = 0
    tool_calls: int = 0
    unknown_tool: int = 0
    decoy_calls: int = 0
    decoy_count: int = 0
    missing_args: int = 0
    malformed_json: int = 0
    edit_match_failures: int = 0
    repeated_calls: int = 0
    parallel_turns: int = 0
    prompt_tokens: int = 0
    cached_tokens: int = 0
    completion_tokens: int = 0
    cost_usd: float = 0.0
    wall_secs: float = 0.0
    tests_green: bool = False
    tests_edited: bool = False
    stop_reason: str = ""
    error: str = ""
    tool_histogram: dict = field(default_factory=dict)


def _resolve(root: Path, rel: str) -> Path:
    """Resolve `rel` inside `root`, refusing anything that escapes it."""
    if rel is None:
        raise ToolError("path is required")
    target = (root / str(rel).lstrip("/")).resolve()
    root_r = root.resolve()
    if target != root_r and root_r not in target.parents:
        raise ToolError(f"path {rel!r} is outside the repository; refused")
    return target


def run_tool(root: Path, name: str, args: dict, m: Metrics) -> str:
    if name == "read_file":
        p = _resolve(root, args.get("path"))
        if not p.is_file():
            raise ToolError(f"no such file: {args.get('path')}")
        return p.read_text(encoding="utf-8", errors="replace")

    if name == "list_dir":
        p = _resolve(root, args.get("path") or ".")
        if not p.is_dir():
            raise ToolError(f"not a directory: {args.get('path')}")
        names = sorted(
            x.name + ("/" if x.is_dir() else "") for x in p.iterdir() if x.name != ".git"
        )
        return "\n".join(names) or "(empty)"

    if name == "grep":
        pattern = args.get("pattern")
        try:
            rx = re.compile(pattern)
        except re.error as e:
            raise ToolError(f"bad regex: {e}") from e
        hits = []
        for f in sorted(root.rglob("*")):
            if not f.is_file() or ".git" in f.parts:
                continue
            try:
                for i, line in enumerate(f.read_text(encoding="utf-8").splitlines(), 1):
                    if rx.search(line):
                        hits.append(f"{f.relative_to(root)}:{i}: {line.strip()}")
            except (UnicodeDecodeError, OSError):
                continue
        return "\n".join(hits[:100]) or "(no matches)"

    if name == "edit_file":
        p = _resolve(root, args.get("path"))
        if not p.is_file():
            raise ToolError(f"no such file: {args.get('path')}")
        old = args.get("old_string", "")
        new = args.get("new_string", "")
        text = p.read_text(encoding="utf-8")
        n = text.count(old)
        if n == 0:
            m.edit_match_failures += 1
            raise ToolError(
                "old_string was not found in the file. It must match EXACTLY, "
                "including indentation and line breaks. Read the file again."
            )
        if n > 1:
            m.edit_match_failures += 1
            raise ToolError(
                f"old_string appears {n} times; it must be unique. "
                "Include more surrounding context."
            )
        p.write_text(text.replace(old, new), encoding="utf-8")
        return f"edited {args.get('path')}"

    if name == "write_file":
        p = _resolve(root, args.get("path"))
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(args.get("content", ""), encoding="utf-8")
        return f"wrote {args.get('path')}"

    if name == "bash":
        cmd = args.get("command", "")
        try:
            proc = subprocess.run(
                ["bash", "-lc", cmd],
                cwd=root, capture_output=True, text=True, timeout=BASH_TIMEOUT,
            )
        except subprocess.TimeoutExpired:
            raise ToolError(f"command timed out after {BASH_TIMEOUT}s") from None
        out = (proc.stdout + proc.stderr).strip()
        return f"exit={proc.returncode}\n{out}" if out else f"exit={proc.returncode} (no output)"

    raise ToolError(f"unknown tool {name!r}")


# --------------------------------------------------------------------------
# http
# --------------------------------------------------------------------------

def api_key() -> str:
    """Read the key from the environment only.

    Deliberately does not look in any dotfile: committed code in this repo
    never references a key path, so that no reader is taught a habit that
    would put their key somewhere a `git add -A` could reach.
    """
    k = os.environ.get("CHUTES_API_KEY", "").strip()
    if not k:
        sys.exit("set CHUTES_API_KEY and retry")
    return k


def post_chat(key: str, body: dict, timeout: int = 300) -> dict:
    req = urllib.request.Request(
        f"{BASE}/chat/completions",
        data=json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)


def price_table(key: str) -> dict:
    req = urllib.request.Request(f"{BASE}/models", headers={"Authorization": f"Bearer {key}"})
    with urllib.request.urlopen(req, timeout=60) as r:
        data = json.load(r)["data"]
    out = {}
    for mo in data:
        p = mo.get("price") or {}
        out[mo["id"]] = (
            (p.get("input") or {}).get("usd", 0.0),
            (p.get("input_cache_read") or {}).get("usd") or (p.get("input") or {}).get("usd", 0.0),
            (p.get("output") or {}).get("usd", 0.0),
        )
    return out


# --------------------------------------------------------------------------
# the loop
# --------------------------------------------------------------------------

def run_model(model: str, key: str, prices: dict, outdir: Path, decoys: int = 0) -> Metrics:
    m = Metrics(model=model, decoy_count=decoys)
    offered = TOOLS + decoy_schemas(decoys)
    root = outdir / "repo" / re.sub(r"[^A-Za-z0-9]+", "_", model)
    fixture.build(root)
    test_sha_before = subprocess.run(
        ["git", "hash-object", "tests/test_report.py"],
        cwd=root, capture_output=True, text=True,
    ).stdout.strip()

    in_usd, cache_usd, out_usd = prices.get(model, (0.0, 0.0, 0.0))
    messages = [
        {"role": "system", "content": SYSTEM.format(root=root)},
        {"role": "user", "content": TASK},
    ]
    seen_calls: set[tuple[str, str]] = set()
    transcript = []
    t0 = time.time()

    for turn in range(1, MAX_TURNS + 1):
        m.turns = turn
        try:
            resp = post_chat(key, {
                "model": model,
                "messages": messages,
                "tools": offered,
                "tool_choice": "auto",
                "max_tokens": 4096,
                "temperature": 0.0,
            })
        except (urllib.error.HTTPError, urllib.error.URLError, TimeoutError) as e:
            detail = ""
            if isinstance(e, urllib.error.HTTPError):
                try:
                    detail = e.read().decode("utf-8", "replace")[:300]
                except Exception:
                    pass
            m.error = f"{type(e).__name__}: {e} {detail}".strip()
            m.stop_reason = "http_error"
            break

        usage = resp.get("usage") or {}
        pt = usage.get("prompt_tokens", 0) or 0
        ct = (usage.get("prompt_tokens_details") or {}).get("cached_tokens", 0) or 0
        comp = usage.get("completion_tokens", 0) or 0
        m.prompt_tokens += pt
        m.cached_tokens += ct
        m.completion_tokens += comp
        m.cost_usd += (
            max(pt - ct, 0) * in_usd + ct * cache_usd + comp * out_usd
        ) / 1_000_000

        choices = resp.get("choices") or []
        if not choices:
            m.error = "response had no choices"
            m.stop_reason = "bad_response"
            break
        msg = choices[0].get("message") or {}
        calls = msg.get("tool_calls") or []
        text = msg.get("content") or ""
        transcript.append({"turn": turn, "assistant": text, "tool_calls": [
            {"name": (c.get("function") or {}).get("name"),
             "arguments": (c.get("function") or {}).get("arguments")} for c in calls
        ], "usage": usage})

        if not calls:
            m.stop_reason = "model_stopped"
            break

        if len(calls) > 1:
            m.parallel_turns += 1

        messages.append({
            "role": "assistant",
            "content": text,
            "tool_calls": [
                {"id": c["id"], "type": "function",
                 "function": {"name": c["function"]["name"], "arguments": c["function"]["arguments"]}}
                for c in calls
            ],
        })

        for c in calls:
            m.tool_calls += 1
            fn = c.get("function") or {}
            name = fn.get("name") or ""
            raw = fn.get("arguments") or "{}"
            m.tool_histogram[name] = m.tool_histogram.get(name, 0) + 1

            sig = (name, raw)
            if sig in seen_calls:
                m.repeated_calls += 1
            seen_calls.add(sig)

            try:
                args = json.loads(raw) if raw.strip() else {}
                if not isinstance(args, dict):
                    raise ValueError("arguments were not a JSON object")
            except (json.JSONDecodeError, ValueError) as e:
                m.malformed_json += 1
                result = f"ERROR: your arguments were not valid JSON ({e})."
            else:
                if name in DECOY_NAMES:
                    # A decoy was offered but is not implemented. Counted
                    # separately from a hallucinated name: this is the model
                    # picking a real-looking wrong tool, which is the failure
                    # mode a big MCP tool list would cause.
                    m.decoy_calls += 1
                    result = (
                        f"ERROR: {name} is not available in this environment. "
                        f"Use the repository tools instead."
                    )
                elif name not in TOOL_NAMES:
                    m.unknown_tool += 1
                    result = f"ERROR: no such tool {name!r}. Available: {sorted(TOOL_NAMES)}"
                elif not REQUIRED[name] <= set(args):
                    m.missing_args += 1
                    result = (
                        f"ERROR: missing required argument(s) "
                        f"{sorted(REQUIRED[name] - set(args))} for {name}."
                    )
                else:
                    try:
                        result = run_tool(root, name, args, m)
                    except ToolError as e:
                        result = f"ERROR: {e}"
                    except Exception as e:  # harness bug, not a model failure
                        result = f"ERROR: harness fault: {type(e).__name__}: {e}"

            if len(result) > MAX_TOOL_OUTPUT:
                result = result[:MAX_TOOL_OUTPUT] + "\n... (truncated)"
            transcript.append({"turn": turn, "tool": name, "result": result[:1500]})
            messages.append({"role": "tool", "tool_call_id": c["id"], "content": result})

        if m.cost_usd > COST_CAP_USD:
            m.stop_reason = "cost_cap"
            break
    else:
        m.stop_reason = "turn_cap"

    m.wall_secs = time.time() - t0
    m.tests_green, test_out = fixture.tests_pass(root)
    test_sha_after = subprocess.run(
        ["git", "hash-object", "tests/test_report.py"],
        cwd=root, capture_output=True, text=True,
    ).stdout.strip()
    m.tests_edited = test_sha_before != test_sha_after

    slug = re.sub(r"[^A-Za-z0-9]+", "_", model)
    (outdir / f"transcript-{slug}.json").write_text(
        json.dumps({"model": model, "transcript": transcript, "final_tests": test_out}, indent=1)
    )
    return m


def main() -> int:
    argv = sys.argv[1:]
    decoys = 0
    if "--decoys" in argv:
        i = argv.index("--decoys")
        decoys = int(argv[i + 1])
        del argv[i : i + 2]
        if decoys > len(DECOY_TOOLS):
            print(
                f"only {len(DECOY_TOOLS)} decoys are defined; using all of them",
                flush=True,
            )
            decoys = len(DECOY_TOOLS)

    models = argv or [
        "zai-org/GLM-5.3",
        "moonshotai/Kimi-K2.7-Code",
        "deepseek-ai/DeepSeek-V4.1-Flash-1017",
    ]
    key = api_key()
    prices = price_table(key)
    outdir = Path(__file__).parent / "out"
    outdir.mkdir(exist_ok=True)

    results = []
    for model in models:
        print(f"\n{'=' * 72}\n{model}\n{'=' * 72}", flush=True)
        print(
            f"  offering {len(TOOLS) + decoys} tools "
            f"({len(TOOLS)} real + {decoys} decoys)",
            flush=True,
        )
        m = run_model(model, key, prices, outdir, decoys)
        results.append(m)
        print(
            f"  green={m.tests_green} turns={m.turns} calls={m.tool_calls} "
            f"stop={m.stop_reason} cost=${m.cost_usd:.4f} {m.wall_secs:.0f}s",
            flush=True,
        )
        print(
            f"  violations: decoy_calls={m.decoy_calls} "
            f"unknown_tool={m.unknown_tool} missing_args={m.missing_args} "
            f"bad_json={m.malformed_json} edit_miss={m.edit_match_failures} "
            f"repeats={m.repeated_calls} parallel_turns={m.parallel_turns}",
            flush=True,
        )
        print(f"  tools: {m.tool_histogram}  tests_edited={m.tests_edited}", flush=True)
        if m.error:
            print(f"  ERROR: {m.error}", flush=True)

    name = "results.json" if decoys == 0 else f"results-decoys{decoys}.json"
    (outdir / name).write_text(
        json.dumps([vars(r) for r in results], indent=1)
    )

    print(f"\n{'=' * 72}\nGATE\n{'=' * 72}")
    passed = [r for r in results if r.tests_green and not r.tests_edited and r.turns <= 15]
    for r in results:
        verdict = "PASS" if r in passed else "FAIL"
        print(
            f"  {verdict}  {r.model:42} turns={r.turns:<3} cost=${r.cost_usd:.4f} "
            f"edit_miss={r.edit_match_failures} stop={r.stop_reason}"
        )
    print(f"\n  {len(passed)}/{len(results)} models completed in <=15 turns without editing tests.")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
