# Tao Code

An open-source terminal coding agent for macOS, running on [Chutes](https://chutes.ai)
(Bittensor subnet 64) instead of a first-party model provider. You bring your own
Chutes API key and pay for your own inference.

> ### Unofficial project — please read
>
> Tao Code is an independent, unofficial project. It is **not affiliated with,
> endorsed by, or sponsored by** Anthropic PBC, Chutes, Rayon Labs, the Opentensor
> Foundation, or the Bittensor project.
>
> It is openly inspired by Anthropic's Claude Code, which it is not a port of and
> shares no code with. "Claude" and "Claude Code" are trademarks of Anthropic PBC;
> "Chutes" belongs to its owner; "Bittensor" and "TAO" are associated with the
> Opentensor Foundation. Those names appear here only to describe what this software
> interoperates with or was inspired by.
>
> Despite the name, Tao Code performs **no on-chain activity**. It holds no wallet,
> moves no TAO, and never touches the Bittensor chain. It speaks HTTPS to Chutes'
> inference gateway and nothing else.

---

## Status: the CLI and the desktop app both work

| Phase | What | Status |
|---|---|---|
| 0 | Agentic viability gate — do Chutes models drive a real tool loop? | **done** — passed 3/3 |
| 1 | `taocode-core`: Chutes client, streaming, agent loop, cost accounting | **done** |
| 2 | Tools and the permission system | **done** |
| 3 | `tao` CLI — interactive and one-shot | **done** |
| 4 | Tauri desktop app — chat, diff approval, model picker, cost meter | **done** |
| 5 | Git tools, diff review, session resume | **done** |
| 6 | MCP client (stdio) and subagents | **done** — HTTP transport deferred, see below |

359 tests pass offline with no API key — including 14 that drive the MCP client against a
real server process. One more, skipped unless you have it installed, runs against the
official `@modelcontextprotocol/server-filesystem`: the other fixtures were written from
the same reading of the specification as the client, so only a server written by someone
else can catch a misreading. Twelve more run against the live API when `CHUTES_API_KEY` is set, including
end-to-end acceptance tests — one per frontend — in which the agent fixes a real failing
test suite.

What that acceptance test actually does, on every run: builds a Python project whose test
fails with `AssertionError: 83.25 != 91.0`, where the traceback points at the test file but
the defect is an off-by-one two files away. The agent has to run the suite, read the
traceback, follow the call chain, and make an exact edit. Latest run: fixed in 7 turns for
$0.0066 with an 82% cache hit rate, without touching the tests.

### The tools it has

| Tool | Approval |
|---|---|
| `read_file`, `list_dir`, `glob`, `grep` | automatic |
| `git_status`, `git_diff`, `git_log` | automatic |
| `edit_file`, `write_file` | asks, showing the exact diff |
| `git_commit` | asks, showing the message and the exact file list |
| `bash` | asks, showing the exact command |
| `task` | automatic — the subagent it spawns can only read |
| `mcp__<server>__<tool>` | **always asks**, every time, until you say "always allow" for that one tool |

"Always allow" is narrower than it sounds, deliberately: it remembers **that
one file** for an edit, and **that exact command** for `bash`. It is not a
blanket grant, so allowing `cargo test` does not allow `cargo build`. Rules are
kept in `.tao/settings.json`.

If that is too much clicking, both frontends can turn the prompts off
entirely — `tao --dangerously-skip-permissions` on the command line, or
**Settings → Permission prompts → Skip every permission prompt** in the desktop
app. While it is on, a red banner sits above the conversation and the welcome
text stops claiming the agent will ask you first, because it will not.

In the desktop app that switch is **session state, not a setting**: it is never
written to `.tao/settings.json` and it is off again when you relaunch. A mode
that disables the only safety mechanism should not be something you turned on
last month and forgot. It also cannot be changed while a turn is running, since
the policy is fixed when the agent starts.

There is deliberately **no tool for `git reset`, `checkout`, `clean`, `rebase` or
`push`**. Those are reachable through `bash`, where you see the literal command and
have to approve it. A named, schema-described `git_reset` would make destroying
uncommitted work as cheap for the model as reading a file, and it would reach for it.

### Subagents

`task` hands one self-contained question to a nested agent with its own context, and
only its conclusion comes back. "Which file defines this and who reads it" can cost
thousands of tokens of file contents to answer; done in the main loop those contents
stay in the conversation and are paid for on every later request.

Measured on this repository: the subagent answered correctly while the parent made
**two** requests total — the investigation never entered its context.

The subagent **cannot change anything**. Its tool set is the read-only one, derived by
filtering on each tool's declared risk rather than from a list, so a writing tool added
later cannot reach it by being forgotten about. This is not a shortcut: a subagent's
tool calls never reach your permission prompt, so a writing subagent would be a way for
files to change with no diff shown to anyone.

Its spend counts against your session cap. It gets its own turn limit and its own $1
ceiling as well, so one runaway investigation cannot eat the whole budget, and it
reports back what it cost and whether it actually finished:

```
[subagent: 2 turns, $0.0014, stopped because it finished]
```

### MCP servers

Tao Code speaks the Model Context Protocol over stdio, both the stateless 2026-07-28
revision and the older `initialize` handshake. Verified against the official
`server-filesystem` and `server-everything` (SDK 2.5.0): 39 real tools, detected as
modern, used correctly by the model. Which one a server uses is detected by
probing `server/discover`; a server that answers with a recognised modern error is
treated as modern and **not** silently downgraded.

Define servers in either of two places, and the difference matters:

```jsonc
// ~/.tao/mcp.json — yours. Nothing in a cloned repo can change it, so it just runs.
{
  "servers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "/Users/me/code"]
    }
  }
}
```

```jsonc
// <project>/.tao/mcp.json — came with the project. Inert until you approve it.
```

#### Why a project's server will not just run

**An MCP server entry is a command line that gets executed.** If Tao Code launched what
it found in a project's config, then cloning a repository and running `tao` in it would
execute whatever that repository's author chose, as you. That is remote code execution
triggered by reading someone else's code — which is most of what a coding agent does.

So a project-supplied server does nothing until you approve its exact command:

```sh
tao mcp list              # every server, and whether it may run
tao mcp approve <name>    # prints the full command line, then records it
tao mcp revoke <name>
```

Approvals are kept in `~/.tao/trusted-mcp.json`, **not** in the project. A record of
consent stored in `.tao/` would be written by the same hand that wrote the thing being
consented to, and a hostile repository would simply ship its own approval.

An approval is matched against the full command and arguments — not a hash, because a
64-bit digest is something an attacker who controls the input can attack, while an exact
string comparison cannot be collided at all. Change the command, add an argument, add an
environment variable, and it needs approving again. An approval in one checkout does not
authorise another. A project also cannot shadow a server you configured yourself, which
would otherwise let it substitute a different binary behind a familiar name.

Verified, not assumed: a project config whose command would create a file produces no
such file when unapproved, and `tao` says plainly what it refused to run.

#### Every MCP tool asks permission

MCP tool definitions carry a `readOnlyHint`, and auto-approving the tools that claim to
be read-only is tempting. The MCP specification says not to — clients *"should never
make tool use decisions based on `ToolAnnotations` received from untrusted servers"*.
The hint is a claim made by the thing being asked about.

So every MCP tool is treated as executable, with no configuration switch to weaken it.
What a tool says about itself is shown in the prompt, labelled as the server's own
claim, because you should see it when deciding — but nothing acts on it. The existing
"always allow" carries the usability load: it applies to that one tool, and you grant
it, not the server.

Two further things, because they are not obvious:

- **Your API key is not visible to a server.** `CHUTES_API_KEY`, and anything whose name
  contains `KEY`, `TOKEN`, `SECRET`, `PASSWORD` or `CREDENTIAL`, is stripped from the
  environment a server inherits. A subprocess that inherited your Chutes credential could
  spend your money. Proved by asking a server what it can see, not by testing the
  predicate that decides it.
- **A server's `instructions` are never added to the system prompt.** Servers may return
  free text they want the model to follow. It is captured and can be displayed; it does
  not get appended to the rules that protect you. A test asserts this using a server that
  returns a prompt-injection attempt.

#### Servers are not free

Every enabled server's schemas sit in the prompt of **every request**, used or not.
Measured against those two official servers on GLM-5.3:

| Tool surface | Prompt tokens per request |
|---|---|
| 12 — built-ins plus `task` | 1,664 |
| 28 — plus the filesystem server | 5,156 |
| 51 — plus both servers | 8,784 |

About **180–220 tokens per real tool**. Two servers quintuple the prompt. The cost line
shows the input count for this reason:

```
$0.0022 of $5.00 · 1 requests · 8,784 in / 2 out · 99% of input served from cache
```

Caching matters more than size: in those runs the 51-tool request cost *less* than the
28-tool one, because its prefix was already cached. Adding or removing a server
invalidates that prefix. Enable servers deliberately and leave them alone; `enabled:
false` is there for the rest.

#### What is not implemented, said plainly

- **No HTTP or SSE transport.** stdio only. The plan listed both; shipping a second,
  worse transport is not better than saying so. A remote server is also a different
  security proposition and deserves its own design.
- **No resources, prompts, sampling or subscriptions.** A server offering them still
  works; those capabilities are not surfaced.

### Reading and keeping what the agent writes

While a turn is running, the conversation shows what the agent is doing right
now — the running tool's own summary, or "Thinking" between calls — next to a
spinner and the elapsed time. The elapsed time is the useful part: a spinner
only proves the window is alive, while a number that keeps climbing past what
the task should take is the signal to press **Stop**. After 45 seconds it says
so. The spinner holds still if your system is set to reduce motion.

Replies are rendered as Markdown — headings, lists, block quotes and fenced
code with its language. Each reply has **Copy markdown**, which copies the raw
source rather than the rendered text, so pasting into an editor or an issue
reproduces what the model actually wrote. Each code block has **Copy** and
**Save as…**, and the sidebar has **Save transcript…**, which writes the whole
conversation — including tool calls and their output — to a Markdown file.

A saved transcript is named for the project and the time it was saved —
`ledger-2026-12-12-1407.md` — so saving twice keeps both. Overwriting an older
one means typing its name, which is the right way round for the one action
here that cannot be undone.

Note that this is a separate thing from the conversation history above. History
is automatic and is for resuming work; a transcript is a manual export, for
sending to someone or keeping outside the app.

Saving goes through the native save dialog. That dialog *is* the consent step:
you choose the location and the system asks about overwriting. For code that
belongs in your project, prefer letting the agent write it with `edit_file` or
`write_file`, where you approve a diff in context — "Save as…" is for the cases
where the file belongs somewhere else.

#### The renderer does not produce HTML

Model output is text a third party may have influenced, through a file the
agent read, a tool result, or an MCP server's response. Every mainstream
Markdown library renders to an HTML string, which then has to be sanitised
before it reaches the page — putting safety on the correctness of a sanitiser
configuration.

This renderer emits React elements instead. There is no HTML string in it and
no `dangerouslySetInnerHTML` anywhere in the app, so markup in the model's text
cannot become markup on the page. It is not filtered; there is no path by which
it could be interpreted as HTML at all.

Link targets are checked against an allowlist of `http`, `https` and `mailto` —
an allowlist rather than a denylist, so a scheme nobody anticipated is refused
by default. A link with any other scheme is still shown, as the literal text
the model wrote, just not as something clickable.

The cost of that approach is coverage: tables, images and inline HTML are not
supported, and anything unrecognised is shown as written. That is what the app
did for everything before, and it is never wrong, only plain.

### The keychain asks again after every rebuild

A macOS keychain item's access control names the exact binary that created it.
`tauri build` and `cargo install` sign **ad-hoc**, producing a new identity on
every build, so each rebuild looks like a stranger and macOS raises an
authorisation dialog. Leave one unanswered and the app appears to freeze at
startup, because deciding whether a key exists means reading the keychain.

Two things address it:

```sh
scripts/dev-sign.sh     # one self-signed identity, reused by every build
```

After running it once and choosing **Always Allow**, rebuilds stop asking,
because they are signed by the same identity. This is a *development* problem:
someone who downloads one release build and never rebuilds is asked once.

Second, the keychain read is now **bounded**. It cannot wait forever, it says
what it is waiting for after a second, and a blocked keychain reports itself as
blocked rather than as a missing key — those need different responses, and
"no API key" sends people to re-enter a key they already stored. Setting
`CHUTES_API_KEY` skips the keychain completely.

### When a request stalls

A streamed response that stops arriving used to hang forever. `reqwest`'s
request timeout does not cover a body you poll yourself, so a connection that
went quiet after its headers was not a timeout — just a stream that had not
yielded yet. Observed in practice: 57 minutes on one request, 518 KB sent,
3 KB received, nothing moving, and the window saying it was working.

There is now a **five-minute idle timeout**, reset by every chunk, so a slow
generation is not cut off and a stalled one fails. It is generous because
prefill on a very large prompt can legitimately take minutes before the first
token.

The window also reports the silence: after twenty seconds with nothing
arriving, the running indicator says `nothing received for 3m 05s` beside the
elapsed time. A model thinking hard and a dead connection look identical from
the outside — the difference is how long it lasts, so the indicator reports it
rather than guessing.

### What a turn actually did

Every turn ends with a line recording what changed on disk:

```
1 file changed: src/ledger.py · 1 command run: python3 -m pytest -q
```

or, when nothing did:

```
nothing on disk changed, no command ran
```

The file list covers edits made with the file tools. A command can write
anything, and that write never passes through them — so when a command ran, the
summary says so rather than implying the list is complete. Observed in a real
run: it reported two files changed while `git` showed three, because the third
was rewritten by a python heredoc inside `bash`.

This is recorded by the tool layer, not written by the model. That is the whole
point: a reply is the model's account of itself and cannot be checked against
itself. A model that says "I have prepared a complete production package, stand
by" is reporting on its own work, and this line sits directly underneath saying
whether anything happened.

A refused tool call and a failed one are **not** counted. A summary that counted
attempts would be as unreliable as the prose it exists to check. Reads are not
counted either — "read 40 files" buries the only line that matters.

It appears in both frontends and in a saved transcript.

### Choosing a model

Settings lists every model that supports tool calling, with its prices read live
from the API. Each row carries what is actually known about it:

* **Facts** — context, maximum output, vision, cache discount, confidential compute.
  Chutes publishes no description field, so there is deliberately **no prose about
  what a model is "good at"**. That would be invented, and a model table whose job
  is to inform you is the worst place to invent anything.
* **Warnings**, where they apply: a third party having removed the model's safety
  training (these sit next to the originals in the list and are easy to pick by
  accident), and `fp4` quantisation, which is one of the few published facts that
  bears on how reliably a model follows a tool schema.
* **A check you can run.** All 23 models *advertise* tool support, so advertising
  tells you nothing. **Check** sends a two-step exchange: it asks for a fact the
  model cannot know, and sees whether the model calls the tool, sends arguments
  that parse and carry the required field, and then uses the result instead of its
  own guess. It costs a fraction of a cent and never runs on its own.

Results are kept in `~/.tao/verified-models.json`. Being honest about what this
proves: at the time of writing **all 23 models pass**, so it is a floor, not a
ranking. Its value so far was finding a bug in this client, not a bad model.

### Plan mode

Investigate and propose, without changing anything:

```
tao --plan "fix the off-by-one in ledger.py"
```

In the desktop app it is the **Plan mode** button in the sidebar, and while it is on
a `PLAN` badge sits on the project and a banner sits above the conversation.

Reads, searches and git inspection work as usual. Every file change and shell command
is refused — **including ones a saved rule would allow, and including when permission
prompts are turned off**. Plan mode is checked before both, so neither can defeat it.

The agent investigates, then calls `exit_plan_mode` with a plan. You see the plan in
the ordinary permission prompt and approve or reject it. On approval the mode ends and
the agent carries the plan out, in the same turn. On rejection it stays in plan mode
and revises.

### Resuming

Conversations are saved to `.tao/sessions/` after every exchange — including one that
failed on the network or stopped on the spend cap, which is exactly when you want it.
Both frontends write the same format, so a conversation started in the desktop app can
be resumed with `tao -c`, and the other way round.

In the desktop app, **Conversations…** in the sidebar lists them with the first thing
you asked, how long ago, how many exchanges and what it cost. **Resume** reopens one;
**Delete…** removes it, asking once first.

```sh
tao sessions                 # what can be resumed, newest first
tao -c                       # resume the most recent
tao -c "now update the docs"  # resume and continue in one command
tao --resume <id>            # resume a specific one
```

Those files contain the conversation, which includes excerpts of whatever the agent
read: source, config, command output. Deleting one is therefore the only way to get
that content off disk, which is why the desktop app offers it. They are a local cache,
not something to commit,
so Tao Code writes a `.tao/.gitignore` excluding them the first time it saves one. An
existing `.gitignore` is never modified.

The stored system prompt is **not** replayed on resume. It is rebuilt from your current
`TAO.md` and this build's base rules, so a project whose instructions changed — or a Tao
Code that gained a safety rule — does not keep running under the old ones.

### What is not done

The desktop app has no terminal pane — deliberately cut from v0.1. MCP works over stdio
only; there is no HTTP transport. The desktop app can use approved MCP servers and tells
you about unapproved ones, but approving is a CLI action (`tao mcp approve`) by design:
being asked to authorise a subprocess mid-task is pressure to say yes.

The `.dmg` is not built here: `bundle_dmg.sh` drives Finder through AppleScript, which
needs Automation permission that a terminal session does not have by default. The `.app`
builds and runs. If you want the installer, grant your terminal **System Settings →
Privacy & Security → Automation → Finder** and run `pnpm tauri build` again.

---

## Why this exists

Chutes serves open-weight models through an OpenAI-compatible API, with
automatic prompt caching and per-token pricing well below first-party frontier
models. Phase 0 verified that models served there can actually drive a
multi-turn tool loop to a verified fix — three of three tested did it in 6–7
turns with zero tool-schema violations.

Measured, not assumed. The harness is in `spikes/` and you can run it yourself.

---

## Getting a Chutes API key

Tao Code ships with no credentials and no proxy. Every user supplies their own key.

1. Sign up at [chutes.ai](https://chutes.ai).
2. Create an API key in your dashboard. It starts with `cpk_`.
3. Give it to Tao Code one of these ways:
   - Run `tao auth login` and paste it when prompted (stored in your macOS Keychain).
   - In the desktop app, open **Settings** and paste it into the API key field.
   - Set `CHUTES_API_KEY` in your environment, which takes precedence over both.

### You pay for your own usage

Chutes bills **per token, with no free tier.** Every request Tao Code makes is
billed to your key. A long agent session on a large repository costs real money —
budget roughly **$0.50–$1.00 per substantial task** on the default model, and read
[docs/model-eval.md](docs/model-eval.md) for how that was estimated.

The environment variable is deliberately named `CHUTES_API_KEY`, not
`TAO_API_KEY`: it is a Chutes credential, and naming it otherwise would obscure
where it came from and who bills it.

### Where your key is stored

- **macOS Keychain**, as a single entry: service `com.taocode.cli`, account
  `chutes-api-key`. Nothing is sealed on disk, because nothing is written to
  disk — there is one secret to hold, and the Keychain holds it.
- **Never** written to a file in this repository, a dotfile in your home
  directory, a log, or a crash report.
- **Never** transmitted anywhere except `https://llm.chutes.ai`. There is no
  telemetry, no analytics, and no phone-home of any kind.

Honest limit on that: an attacker already running code as your user can ask the
Keychain for that entry exactly as Tao Code does. The security boundary is your
user account, not the storage format. `crates/taocode-core/src/secrets.rs`
records why a wrapped-key vault was considered and rejected: for a single secret
it adds dependencies and a nonce discipline without moving that boundary.

---

## Installation

Not published to crates.io yet. Build from source:

```sh
git clone https://github.com/<owner>/TaoCode && cd TaoCode
cargo build --release
./target/release/tao --help
```

### The desktop app

```sh
cd apps/gui
pnpm install
pnpm tauri dev          # development, with hot reload
pnpm tauri build        # produces target/release/bundle/macos/Tao Code.app
```

Open **Settings** on first run and paste your Chutes key. The app checks it against the
live API before storing it in the macOS Keychain — the same entry `tao auth login` uses,
so the CLI and the app share one key.

The window is a sidebar and a transcript: choose a project folder, pick a model from the
live price table, set a spend cap, and type. Every file change and every shell command
stops the agent and shows you the exact diff or the exact command, with **Refuse**,
**Allow once**, and **Always allow _that specific thing_**. Escape refuses. Closing the
window refuses. A prompt nobody answers is refused automatically after 15 minutes.

The sidebar carries a running cost meter against your cap, because that is the only
continuous signal that the app is spending your money.

### Using the CLI

```sh
tao auth login                      # store your key in the system keychain
tao status                          # what it would use: key, model, instructions
tao models                          # every model, with live prices
tao models glm                      # filter

tao                                 # interactive session
tao "fix the failing test"           # one-shot
tao -m deepseek "explain this repo"  # pick a model by partial id
tao --cap 2.00 "refactor the parser" # spend ceiling for this session
tao --reasoning "why is this slow?"  # show the model's thinking
```

Inside an interactive session: `/cost`, `/rules`, `/help`, `/exit`.

Every file write and every shell command stops and shows you the exact diff or the exact
command before anything happens. `y` allows once, `a` saves a rule for that exact thing,
anything else refuses. **Bare Enter refuses.** If stdin is not a terminal there is nobody
to ask, so everything is refused — which means `tao` is safe to run in a pipeline, but
cannot change anything there unless you pass `--dangerously-skip-permissions`.

### Desktop app and Gatekeeper

The `.dmg` is **unsigned and not notarized.** This project has no Apple Developer
ID, so macOS will refuse to open it on first launch and say the app is damaged or
from an unidentified developer. That warning is expected and is not evidence of
tampering — but it also means macOS has not verified anything about the binary,
so only do this if you trust this source:

```sh
xattr -d com.apple.quarantine "/Applications/Tao Code.app"
```

If you would rather not, build from source instead:

```sh
git clone https://github.com/<owner>/TaoCode && cd TaoCode
cargo build --release
```

---

## Model choice

Default is `zai-org/GLM-5.3` — 1M context, $1.225/M input, $0.245/M cached,
$3.85/M output. Every model the API offers is selectable at runtime; prices are
read live from `/v1/models`, never hardcoded.

The full measured comparison, including which models used how many turns and
how many tokens, is in [docs/model-eval.md](docs/model-eval.md). Prices move
with Bittensor subnet economics, so treat any figure in this repo as a snapshot.

---

## Safety and spend controls

**Permissions.** Reading files, globbing and grepping are auto-approved.
Every file write, every file edit and every shell command prompts first, showing
you the exact diff or the exact command string. "Always allow" persists a rule
into `.tao/settings.json` in your project. A bypass mode exists; it is opt-in per
session and prints a warning.

**Spend cap.** Tao Code computes running cost locally from the `usage` field of
every API response against the live price table, separating cached from uncached
input. A configurable per-session cap (default **$5**) halts the agent loop and
asks before continuing. The agent loop also has an internal maximum iteration
count, so a confused model cannot spin forever.

That cap is a convenience, not a guarantee. It is computed client-side from
self-reported usage and may undercount. Your Chutes dashboard is the only
authoritative record of what you owe.

---

## Configuration

Tao Code uses its own namespace and will not interfere with other tools.

- `TAO.md` — project instructions, loaded into the system prompt. Searched in the
  current directory, then ancestors, then `~/.tao/TAO.md`.
- `.tao/settings.json` — permission rules and preferences.
- `.tao/mcp.json` — MCP servers this project wants. **Requires your approval** before
  any of them runs; see [MCP servers](#mcp-servers).
- `.tao/sessions/` — session history for resuming.
- `~/.tao/mcp.json` — MCP servers you configured yourself. These run without approval,
  because writing that file is the approval.
- `~/.tao/trusted-mcp.json` — which project-supplied servers you have approved. Kept
  outside any repository on purpose.

**Claude Code compatibility.** If no `TAO.md` exists, Tao Code falls back to
reading `CLAUDE.md` and `.claude/` so an existing setup works immediately. That
fallback is strictly **read-only** — Tao Code never writes into `.claude/`, so it
cannot corrupt a Claude Code configuration.

---

## Contributing

Run the test suite:

```sh
cargo test
```

Tests that need network access are gated behind `CHUTES_API_KEY` and skip when
it is unset, so a contributor without a Chutes account still gets a green build.

Install the secret guard before your first commit:

```sh
git config core.hooksPath .githooks
```

It blocks any staged change containing something shaped like a `cpk_` key, and
refuses to commit key files by name. **Never commit a key.** If you leak one,
revoke it in the Chutes dashboard immediately — rewriting git history is not
sufficient, because the key may already have been fetched.

---

## Disclaimer

Tao Code is free software provided **"AS IS", without warranty of any kind**,
express or implied, including but not limited to the warranties of
merchantability, fitness for a particular purpose and non-infringement. See
sections 7 and 8 of the [LICENSE](LICENSE) for the controlling terms.

To the maximum extent permitted by applicable law, the authors and contributors
shall not be liable for any claim, damages, data loss, financial loss, or other
liability arising from or in connection with this software or its use. **You use
it entirely at your own risk.**

Two risks are specific to this project and deserve naming rather than burying:

1. **It executes shell commands and modifies files on your machine.** An agent
   acting on a model's mistaken judgment can delete or corrupt your work. Run it
   only on version-controlled code you have committed. Read the diffs and the
   commands before approving them — the permission prompts are the safety
   mechanism, and bypassing them is your decision and your risk.

2. **It spends your money.** You are solely responsible for all charges incurred
   on your own Chutes API key, including charges from runaway agent loops,
   retried requests, misconfiguration, or a bug in this software. The spend cap
   may undercount.

Tao Code is also not responsible for Chutes' or Bittensor's availability,
pricing changes, model output quality, or data handling practices. Your use of
the Chutes API is governed by Chutes' own terms, which you should read. Anything
you send to the agent — including file contents from your repository — is
transmitted to Chutes for inference.

Nothing in this document is legal advice.

---

## License

[Apache License 2.0](LICENSE). See also [NOTICE](NOTICE).
