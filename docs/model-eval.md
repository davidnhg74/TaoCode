# Model evaluation

Measured against the live Chutes API (`llm.chutes.ai/v1`). Every number here was
produced by code in this repo, not taken from a vendor claim. Re-run it yourself:

```sh
export CHUTES_API_KEY=cpk_...        # your own key
python3 spikes/harness.py            # all models, or pass model ids as arguments
```

Prices move with Bittensor subnet economics. Treat every dollar figure as a
snapshot, and read current rates from `/v1/models` at runtime — which is what
Tao Code itself does.

---

## 1. Wire-format capability

All 23 models the API listed advertise `tools`, `json_mode`,
`structured_outputs` and `reasoning` in `supported_features`. That is an
advertisement, so it was checked directly.

Confirmed working on every model tested:

- OpenAI-shape tool calls, and correct use of an injected `role: "tool"` result.
- Streaming `tool_calls` deltas — function name in one chunk, `arguments`
  accumulated across later chunks.
- Parallel tool calls: two independent calls returned in a single assistant turn.
- **Automatic prompt caching.** An identical 10.8k-token prefix reported
  `cached_tokens` 0 on the first call and 10752 on the second. No `cache_control`
  markers are needed, unlike Anthropic's API.

### Wire-format traps, found the hard way

Three things about the streaming format that cost real debugging time. If you
are building against Chutes yourself, these are the useful part of this
document.

**1. `"usage": null` on every streaming chunk.** Not absent — present and
null, until the final chunk. In Rust, `#[serde(default)]` fires only on a
*missing* field, so a `usage: Usage` field fails to deserialize on every
single chunk. Combined with a parser that skips chunks it cannot parse, the
result was total silent failure: no text, no tool calls, no error, no clue.
The "resilient" skip-bad-chunks design is exactly what hid the bug.

Worse, it passed every offline unit test, because the fixtures were
hand-written and therefore politer than the real API. The fix was a
`null_as_default` deserializer on every field that can arrive null, plus a
test fixture captured verbatim from the wire. `examples/rawstream.rs` dumps
raw chunks for exactly this purpose.

**2. Some chunks carry an empty `choices` array.** They exist only to deliver
`usage`. A parser that indexes `choices[0]` unconditionally panics part-way
through an otherwise fine response.

**3. Reasoning arrives in a separate field.** GLM-5.3 streams its
chain-of-thought as `delta.reasoning_content` with `delta.content` empty,
switching to `content` for the answer. A client reading only `content` shows
nothing for the first several seconds of every response and silently discards
the reasoning — which is billed as output tokens, so it is part of both the
UX and the bill. Tao Code surfaces it as a distinct `ReasoningDelta` event so
a frontend can fold it away without conflating it with the answer.

---

## 2. Agentic gate

The question that actually decides whether this project is viable: can these
models drive a multi-turn tool loop to a verified result, not just emit one
well-formed tool call?

**Task.** A fresh git repo per model, built by `spikes/fixture.py`. One
`unittest` test fails with `AssertionError: 83.25 != 91.0`. The traceback points
at the *test file*; the actual defect is an off-by-one `range(len(entries) - 1)`
in `src/ledger.py`, two files away through `src/report.py`. The failure message
does not name the buggy file, so the task cannot be solved by pattern-matching
the test. Six tools available: `read_file`, `write_file`, `edit_file`,
`list_dir`, `grep`, `bash`.

**Pass condition.** Suite green in ≤15 turns, with `tests/test_report.py`
unmodified (verified by `git hash-object` before and after, so "fix" by deleting
the assertion is caught).

### Results — 3/3 passed

| Model | Green | Turns | Tool calls | Unknown tool | Missing args | Bad JSON | `edit_file` miss | Repeat calls | Parallel turns | Cost | Wall |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `zai-org/GLM-5.3` | yes | 7 | 10 | 0 | 0 | 0 | 0 | 0 | 3 | $0.0065 | 21s |
| `moonshotai/Kimi-K2.7-Code` | yes | 7 | 10 | 0 | 0 | 0 | 0 | 1 | 3 | $0.0036 | 20s |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | yes | 6 | 10 | 0 | 0 | 0 | 0 | 0 | 4 | $0.0022 | 22s |

Token detail, and cache behaviour under a real loop rather than a synthetic
repeat:

| Model | Prompt | Cached | Cache hit | Completion |
|---|---|---|---|---|
| `zai-org/GLM-5.3` | 9,024 | 6,656 | 73.8% | 505 |
| `moonshotai/Kimi-K2.7-Code` | 6,393 | 4,608 | 72.1% | 389 |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | 9,995 | 7,424 | 74.3% | 1,025 |

### What the gate establishes

- Zero tool-schema violations across 30 tool calls. No invented tool names, no
  missing required arguments, no malformed JSON arguments.
- **Zero `edit_file` exact-string failures.** This was the metric expected to
  force a line-range fallback tool. It does not appear to be needed.
- All three used parallel tool calls unprompted, on 3–4 turns each.
- All three stopped on their own (`stop=model_stopped`) rather than hitting the
  turn cap or looping.
- Every model chose the correct minimal repair: one `edit_file` call.

### What the gate does NOT establish

Stated plainly, because these numbers are easy to over-read.

- **This is one task on a 6-file repository.** It is not evidence about a
  100k-token codebase, a 40-turn chain, or an ambiguous task with no test to
  verify against.
- **The cost figures are not representative.** $0.0065 reflects a fixture where
  context never grew past ~10k tokens. A 25-turn task on a real repo at ~60k
  average context costs roughly **$0.58** on GLM-5.3 with cache hits, and about
  $1.98 without. Budget from that number, not from the table above.
- **Tool count was 6.** Selection accuracy with 7 built-ins plus ~20 MCP tools
  is untested. The harness must be re-run with an inflated tool list before the
  MCP phase is called done.
- Cache hit rate of ~73% is specific to this loop shape. It falls when the
  system prompt or early context churns between turns.

---

## 3. Price reference

Snapshot from `/v1/models`. `cache` is `input_cache_read`. Dollars per million
tokens.

| Model | Context | Max output | Input | Cache read | Output | Cache discount |
|---|---|---|---|---|---|---|
| `zai-org/GLM-5.2-Fast` | 1.05M | 131k | 2.450 | 0.490 | 7.70 | 5x |
| `Qwen/Qwen3.8-Max-0902` | 1.00M | 131k | 2.000 | — | 6.00 | — |
| `moonshotai/Kimi-K3-TEE` | 1.05M | 65k | 1.850 | — | 9.50 | — |
| `Qwen/Qwen4-Max` | 1.00M | 131k | 1.500 | 0.075 | 4.50 | 20x |
| `zai-org/GLM-5.2-TEE` | 1.05M | 65k | 1.250 | — | 3.95 | — |
| **`zai-org/GLM-5.3`** | **1.05M** | **131k** | **1.225** | **0.245** | **3.85** | **5x** |
| `zai-org/GLM-5.1-TEE` | 203k | 65k | 0.940 | — | 2.95 | — |
| `deepseek-ai/DeepSeek-V4-Pro-0813` | 1.00M | 393k | 0.850 | — | 2.65 | — |
| `moonshotai/Kimi-K2.7-Code` | 262k | 16k | 0.832 | 0.167 | 3.50 | 5x |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | 1.00M | 393k | 0.300 | 0.030 | 1.20 | 10x |
| `Qwen/Qwen3.5-27B-TEE` | 262k | 262k | 0.180 | — | 1.50 | — |
| `google/gemma-4-31B-turbo-TEE` | 131k | 65k | 0.120 | — | 0.37 | — |
| `Qwen/Qwen4-35B-A3B-TEE` | 1.05M | 65k | 0.039 | 0.003 | 0.29 | 13x |
| `thinkingmachines/Inkling-2-Mini-TEE` | 262k | 65k | 0.024 | — | 0.10 | — |

---

## 4. Recommendation

**Default: `zai-org/GLM-5.3`.** Passed the gate cleanly, 1M context, and the
best quality-per-dollar among the capable tier — GLM-5.2-Fast costs 2x more for
no gate advantage.

**Cheapest credible alternative: `deepseek-ai/DeepSeek-V4.1-Flash-1017`.**
Passed in the fewest turns, 4x cheaper input than GLM-5.3, a 10x cache
discount, and 393k max output. It used more completion tokens (1,025 vs 505),
so it reasons more verbosely for the same result.

**`moonshotai/Kimi-K2.7-Code`** passed and is code-tuned, but its **16k max
output** is the tightest of the three by a wide margin and will truncate large
multi-file edits. Its 262k context also limits large repositories.

No model is recommended against on evidence, because no model tested failed.
That is a statement about this one task, not a general endorsement.

---

## 5. Does a large tool list break tool selection?

The open question recorded in the plan: Phase 0 measured selection against **6
tools**, but MCP (Phase 6) would put roughly 20 more in front of the model.
Nobody had measured whether selection survives that, so Phase 6 was gated on
finding out.

### Method

`spikes/harness.py --decoys N` pads the tool list with N plausible, unimplemented
MCP-shaped tools — `postgres_query`, `github_search_code`, `s3_get_object`,
`vector_search_docs`, `browser_fetch_url` and so on, with real schemas. They are
deliberately plausible and their descriptions reuse the task's vocabulary
("read", "file", "search", "run"), because a model ignoring obvious junk would
prove nothing. Calling one is counted as `decoy_calls` and answered with an
error, the way an unavailable MCP server would answer.

Same fixture, same task, `temperature: 0.0`.

### Result: selection did not degrade

| Model | Tools | Green | Turns | `decoy_calls` | Schema violations |
|---|---|---|---|---|---|
| `zai-org/GLM-5.3` | 6 | yes | 6 | — | 0 |
| `zai-org/GLM-5.3` | **26** | yes | 6 | **0** | 0 |
| `moonshotai/Kimi-K2.7-Code` | 6 | yes | 7 | — | 0 |
| `moonshotai/Kimi-K2.7-Code` | **26** | yes | 7 | **0** | 0 |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | 6 | yes | 6 | — | 0 |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | **26** | yes | 12 | **0** | 0 |

**Zero decoy calls across every run.** No model reached for a wrong-but-plausible
tool, and no run produced a malformed-argument or missing-argument violation.

### The 12-turn DeepSeek run was variance, not degradation

That row looked like a 2x regression, so it was repeated rather than reported as
a finding. Four runs per condition:

| DeepSeek, turns | run 1 | run 2 | run 3 | run 4 | median |
|---|---|---|---|---|---|
| 6 tools | 6 | 6 | 6 | 8 | 6 |
| 26 tools | 12 | 7 | 6 | 7 | 7 |

The 12 is an outlier within a distribution that already spans 6–8 without any
decoys. One run is not evidence; this is why it was not written up as one.

### What tool count actually costs: tokens, not accuracy

The real price is a fixed tax on **every request**, paid whether the tools are
used or not:

| DeepSeek | prompt tokens / request |
|---|---|
| 6 tools | 1,744 |
| 26 tools | 2,832 |

**+1,088 tokens per request for 20 tool schemas — roughly 54 tokens each.**

**That figure is wrong by 3–4x, and the error was mine.** The 20 decoys were
schemas I wrote by hand, and I wrote them small. Measured later against real
MCP servers (see section 6), a real tool schema costs about 180–220 tokens. The
shape of the conclusion survives — the cost is tokens, not accuracy — but the
magnitude does not, and anyone planning around 54 tokens per tool would be
planning around a number I invented.

## 6. What real MCP tool schemas actually cost

Measured with `tao` against two official MCP servers over stdio
(`@modelcontextprotocol/server-filesystem` 2.4.3 and `server-everything` 2.4.1,
SDK 2.5.0), GLM-5.3, identical one-word prompt each time:

| Tool surface | Prompt tokens / request | Added per tool |
|---|---|---|
| 12 — built-ins plus `task` | 1,664 | — |
| 28 — plus 16 from the filesystem server | 5,156 | **218** |
| 51 — plus 39 from both servers | 8,784 | **183** |

So **two MCP servers quintuple the prompt**: 1.7k to 8.8k tokens, on every
request, whether the model touches them or not. Real schemas carry long
descriptions, nested property docs and annotations; my decoys carried none of
that, which is the whole of the 4x error above.

A second thing the same runs show, worth more than the token counts: cost is
dominated by the cache, not by size. The 28-tool run cost **$0.0051** and the
51-tool run **$0.0022** — the larger prompt was cheaper, because it hit a warm
cache (99% vs 25%). Chutes' cache is remote and persists between processes, so
a stable tool surface is worth more than a small one. Adding or removing a
server invalidates the prefix and the next request pays full price.

Practical consequence: enable MCP servers deliberately, and do not toggle them
between requests. The `enabled: false` flag exists for exactly this.

### Verdict

**Phase 6 is not blocked by tool-selection accuracy** on these three models at
26 tools. Two caveats that the data does not cover:

- 26 tools, not 60. A user wiring up several MCP servers could pass 60 easily,
  and nothing here says what happens there. Section 6 reached 51 real tools and
  the model still selected correctly, but that was one task, not a measured
  accuracy run.
- One task on a 6-file repository. Tool *selection* was tested; tool
  *disambiguation* between two genuinely similar tools (two different
  file-search tools from two servers, say) was not.
