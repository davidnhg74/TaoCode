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
| 6 | MCP client and subagents | not started — [tool-count risk now measured](docs/model-eval.md#5-does-a-large-tool-list-break-tool-selection) |

278 tests pass offline with no API key. Nine more run against the live API when
`CHUTES_API_KEY` is set, including end-to-end acceptance tests — one per frontend — in
which the agent fixes a real failing test suite.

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

There is deliberately **no tool for `git reset`, `checkout`, `clean`, `rebase` or
`push`**. Those are reachable through `bash`, where you see the literal command and
have to approve it. A named, schema-described `git_reset` would make destroying
uncommitted work as cheap for the model as reading a file, and it would reach for it.

### Resuming

Conversations are saved to `.tao/sessions/` after every exchange — including one that
failed on the network or stopped on the spend cap, which is exactly when you want it.

```sh
tao sessions                 # what can be resumed, newest first
tao -c                       # resume the most recent
tao -c "now update the docs"  # resume and continue in one command
tao --resume <id>            # resume a specific one
```

Those files contain the conversation, which includes excerpts of whatever the agent
read: source, config, command output. They are a local cache, not something to commit,
so Tao Code writes a `.tao/.gitignore` excluding them the first time it saves one. An
existing `.gitignore` is never modified.

The stored system prompt is **not** replayed on resume. It is rebuilt from your current
`TAO.md` and this build's base rules, so a project whose instructions changed — or a Tao
Code that gained a safety rule — does not keep running under the old ones.

### What is not done

**No MCP, no subagents** (Phase 6). The desktop app has no terminal pane — that was
deliberately cut from v0.1.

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

- **macOS Keychain**, via a single random vault key. Individual secrets are then
  sealed on disk with XChaCha20-Poly1305 under that key.
- **Never** written to a file in this repository, a dotfile in your home
  directory, a log, or a crash report.
- **Never** transmitted anywhere except `https://llm.chutes.ai`. There is no
  telemetry, no analytics, and no phone-home of any kind.

Honest limit on that: an attacker already running code as your user can ask the
Keychain for the vault key exactly as Tao Code does. The security boundary is
your user account, not the file. Encrypting on disk means the secrets file alone
is useless, nothing more.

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
- `.tao/mcp.json` — MCP server definitions.
- `.tao/sessions/` — session history for resuming.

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
