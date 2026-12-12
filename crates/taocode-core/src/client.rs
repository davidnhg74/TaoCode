//! The Chutes HTTP client.
//!
//! # Transport policy
//!
//! Plain `http://` is refused unless the host is loopback. The agent sends
//! file contents from the user's repository to the endpoint; that is exactly
//! the kind of thing that should not cross a network in clear, and "the user
//! typed the URL" is not informed consent, because nothing about a pasted URL
//! makes the exposure visible. Loopback is allowed because running a local
//! model is a legitimate and common case and there is no network hop to
//! protect.
//!
//! # Streaming
//!
//! [`StreamAssembler`] is a pure state machine over SSE `data:` payloads, with
//! no I/O of its own, so the awkward parts are tested without a network. The
//! awkward parts, all observed on the live API:
//!
//! * Chunks with an **empty `choices` array**, carrying only `usage`. Indexing
//!   `choices[0]` on these panics mid-response.
//! * Tool-call `arguments` arriving in fragments across many chunks, to be
//!   concatenated per `index`.
//! * A tool call's `name` appearing once, in some chunk other than the first
//!   one that mentions that index.
//! * `[DONE]` as a literal sentinel rather than JSON.

use crate::errors::{Error, Result};
use crate::wire::{FunctionCall, ToolCall, Usage};

/// Default Chutes inference endpoint.
pub const DEFAULT_BASE_URL: &str = "https://llm.chutes.ai/v1";

/// Validate a base URL and return the chat-completions endpoint.
///
/// Split out and pure so the policy is tested without a network, and so the
/// rule lives in one readable place rather than inside a request builder.
pub fn endpoint_for(base_url: &str) -> Result<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(Error::Endpoint("no endpoint is configured".into()));
    }

    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        let host = host_of(r);
        if !is_loopback(host) {
            return Err(Error::Endpoint(format!(
                "refusing to send your code over plain http to {host:?}. \
                 Use https://, or a loopback address for a local model"
            )));
        }
        r
    } else {
        return Err(Error::Endpoint(format!(
            "endpoint must start with https:// (or http:// for a local model), got {:?}",
            redact_if_keylike(trimmed)
        )));
    };

    if host_of(rest).is_empty() {
        return Err(Error::Endpoint(format!(
            "endpoint has no host: {trimmed:?}"
        )));
    }

    Ok(format!("{trimmed}/chat/completions"))
}

/// The models endpoint for a base URL, validated the same way.
pub fn models_endpoint_for(base_url: &str) -> Result<String> {
    let chat = endpoint_for(base_url)?;
    Ok(chat.trim_end_matches("/chat/completions").to_string() + "/models")
}

/// Hides a value that looks like a Chutes API key.
///
/// This error prints the string it was given, which is correct for a
/// mistyped URL and wrong for a key: calling a function with its arguments
/// transposed should not put the user's credential on their terminal, into a
/// log, or into a bug report. Found by doing exactly that.
fn redact_if_keylike(value: &str) -> String {
    if value.starts_with("cpk_") {
        return "cpk_… (an API key was passed where a URL was expected)".to_string();
    }
    value.to_string()
}

fn host_of(after_scheme: &str) -> &str {
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    // Strip userinfo, then the port. Bracketed IPv6 is handled first.
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if let Some(close) = authority.find(']') {
        return authority.get(1..close).unwrap_or("");
    }
    authority.split(':').next().unwrap_or("")
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1" | "0.0.0.0")
        || host.starts_with("127.")
        || host.ends_with(".localhost")
}

/// One increment produced by [`StreamAssembler`].
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Assistant prose, to be shown as it arrives.
    TextDelta(String),
    /// Chain-of-thought from a reasoning model, which arrives in a separate
    /// field from the answer. Surfaced separately so a frontend can fold it
    /// away, and so it is never mistaken for the answer itself.
    ReasoningDelta(String),
    /// A tool call became fully known (its name and complete arguments).
    ToolCallComplete(ToolCall),
    /// Final token accounting. May arrive in a chunk with no choices.
    UsageReady(Usage),
    /// The server sent `[DONE]`.
    Done,
}

#[derive(Debug, Default, Clone)]
struct PartialCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

/// Reassembles a streamed chat completion.
///
/// Feed it each SSE `data:` payload with [`push`](Self::push). Tool calls are
/// emitted by [`finish`](Self::finish), not during the stream, because a call's
/// arguments are not known to be complete until the stream ends.
#[derive(Debug, Default)]
pub struct StreamAssembler {
    text: String,
    reasoning: String,
    /// Keyed by the delta's `index`, which is how fragments are correlated.
    calls: std::collections::BTreeMap<usize, PartialCall>,
    usage: Option<Usage>,
    done: bool,
}

impl StreamAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Consume one SSE payload (the text after `data:`).
    ///
    /// Returns the events it produced. An unparseable chunk is **skipped**
    /// rather than fatal: one bad frame should not discard a response that is
    /// otherwise fine, and the alternative is a user losing a completed answer
    /// to a stray byte.
    pub fn push(&mut self, payload: &str) -> Vec<StreamEvent> {
        let payload = payload.trim();
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            self.done = true;
            return vec![StreamEvent::Done];
        }

        let chunk: crate::wire::ChatResponse = match serde_json::from_str(payload) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };

        let mut out = Vec::new();

        if chunk.usage.prompt_tokens > 0 || chunk.usage.completion_tokens > 0 {
            self.usage = Some(chunk.usage);
            out.push(StreamEvent::UsageReady(chunk.usage));
        }

        // The trap: usage-only chunks have no choices at all.
        for choice in &chunk.choices {
            let Some(delta) = &choice.delta else { continue };

            if let Some(text) = &delta.content
                && !text.is_empty()
            {
                self.text.push_str(text);
                out.push(StreamEvent::TextDelta(text.clone()));
            }

            if let Some(r) = &delta.reasoning_content
                && !r.is_empty()
            {
                self.reasoning.push_str(r);
                out.push(StreamEvent::ReasoningDelta(r.clone()));
            }

            for tc in &delta.tool_calls {
                let slot = self.calls.entry(tc.index).or_default();
                if let Some(id) = &tc.id {
                    slot.id = Some(id.clone());
                }
                if let Some(f) = &tc.function {
                    if let Some(n) = &f.name
                        && !n.is_empty()
                    {
                        slot.name = Some(n.clone());
                    }
                    if let Some(a) = &f.arguments {
                        slot.arguments.push_str(a);
                    }
                }
            }
        }

        out
    }

    /// Accumulated assistant prose.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Accumulated chain-of-thought, if the model produced any.
    pub fn reasoning(&self) -> &str {
        &self.reasoning
    }

    pub fn usage(&self) -> Option<Usage> {
        self.usage
    }

    pub fn saw_done(&self) -> bool {
        self.done
    }

    /// Finish the stream, yielding the completed tool calls in `index` order.
    ///
    /// A fragment with no name is dropped: it cannot be dispatched, and
    /// inventing a name would be worse than not calling anything. A missing
    /// `id` is synthesised from the index, because the API requires *some* id
    /// to correlate the tool result and refusing the whole turn over a server
    /// omission would be a worse outcome than a generated correlator.
    pub fn finish(self) -> (String, Vec<ToolCall>, Option<Usage>) {
        let calls = self
            .calls
            .into_iter()
            .filter_map(|(index, p)| {
                let name = p.name?;
                let arguments = if p.arguments.is_empty() {
                    "{}".to_string()
                } else {
                    p.arguments
                };
                Some(ToolCall {
                    id: p.id.unwrap_or_else(|| format!("call_{index}")),
                    r#type: "function".to_string(),
                    function: FunctionCall { name, arguments },
                })
            })
            .collect();
        (self.text, calls, self.usage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- transport policy -------------------------------------------------

    #[test]
    fn https_is_accepted_and_path_appended() {
        assert_eq!(
            endpoint_for("https://llm.chutes.ai/v1").unwrap(),
            "https://llm.chutes.ai/v1/chat/completions"
        );
    }

    #[test]
    fn trailing_slash_and_whitespace_are_tolerated() {
        assert_eq!(
            endpoint_for("  https://llm.chutes.ai/v1/  ").unwrap(),
            "https://llm.chutes.ai/v1/chat/completions"
        );
    }

    #[test]
    fn plain_http_to_a_remote_host_is_refused() {
        // The rule that protects the user's source code.
        let e = endpoint_for("http://evil.example.com/v1").unwrap_err();
        assert!(matches!(e, Error::Endpoint(_)), "{e:?}");
        assert!(e.to_string().contains("plain http"), "{e}");
    }

    #[test]
    fn plain_http_to_loopback_is_allowed() {
        for url in [
            "http://localhost:8000/v1",
            "http://127.0.0.1:1234/v1",
            "http://127.1.2.3/v1",
            "http://[::1]:8080/v1",
            "http://vllm.localhost/v1",
        ] {
            assert!(endpoint_for(url).is_ok(), "{url} should be allowed");
        }
    }

    #[test]
    fn userinfo_cannot_disguise_a_remote_host_as_loopback() {
        // `http://127.0.0.1@evil.com/` connects to evil.com. Parsing the host
        // naively would have allowed it.
        let e = endpoint_for("http://127.0.0.1@evil.example.com/v1").unwrap_err();
        assert!(e.to_string().contains("plain http"), "{e}");
    }

    #[test]
    fn a_host_that_merely_starts_with_localhost_is_not_loopback() {
        assert!(endpoint_for("http://localhost.evil.example.com/v1").is_err());
    }

    #[test]
    fn other_schemes_and_empties_are_refused() {
        for url in [
            "",
            "   ",
            "ftp://x/v1",
            "llm.chutes.ai/v1",
            "file:///etc/passwd",
        ] {
            assert!(endpoint_for(url).is_err(), "{url:?} should be refused");
        }
    }

    #[test]
    fn scheme_with_no_host_is_refused() {
        assert!(endpoint_for("https://").is_err());
        assert!(endpoint_for("https:///v1").is_err());
    }

    #[test]
    fn models_endpoint_shares_the_policy() {
        assert_eq!(
            models_endpoint_for("https://llm.chutes.ai/v1").unwrap(),
            "https://llm.chutes.ai/v1/models"
        );
        assert!(models_endpoint_for("http://evil.example.com/v1").is_err());
    }

    // --- stream assembly --------------------------------------------------

    fn text_chunk(s: &str) -> String {
        format!(
            r#"{{"choices":[{{"delta":{{"content":{}}}}}]}}"#,
            serde_json::json!(s)
        )
    }

    #[test]
    fn assembles_plain_text() {
        let mut a = StreamAssembler::new();
        let mut events = Vec::new();
        for s in ["Hel", "lo, ", "world"] {
            events.extend(a.push(&text_chunk(s)));
        }
        assert_eq!(events.len(), 3);
        assert_eq!(a.text(), "Hello, world");
    }

    #[test]
    fn usage_only_chunk_with_empty_choices_does_not_panic() {
        // The regression this whole module is shaped around. A real Chutes
        // stream ends with a chunk like this.
        let mut a = StreamAssembler::new();
        a.push(&text_chunk("hi"));
        let events = a.push(
            r#"{"choices":[],"usage":{"prompt_tokens":190,"completion_tokens":13,
                "prompt_tokens_details":{"cached_tokens":128}}}"#,
        );
        assert_eq!(events.len(), 1);
        let Some(StreamEvent::UsageReady(u)) = events.first() else {
            panic!("expected usage, got {events:?}")
        };
        assert_eq!(u.prompt_tokens, 190);
        assert_eq!(u.cached_tokens(), 128);
        assert_eq!(a.text(), "hi");
    }

    #[test]
    fn assembles_a_tool_call_split_across_chunks() {
        let mut a = StreamAssembler::new();
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_abc",
            "function":{"name":"read_file","arguments":""}}]}}]}"#,
        );
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,
            "function":{"arguments":"{\"pa"}}]}}]}"#,
        );
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,
            "function":{"arguments":"th\":\"/etc/hosts\"}"}}]}}]}"#,
        );
        let (_, calls, _) = a.finish();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_abc");
        assert_eq!(calls[0].function.name, "read_file");
        assert_eq!(calls[0].function.arguments, r#"{"path":"/etc/hosts"}"#);
    }

    #[test]
    fn assembles_parallel_tool_calls_in_index_order() {
        // Interleaved indices, and the name for index 1 arrives late.
        let mut a = StreamAssembler::new();
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"c0","function":{"name":"list_dir","arguments":"{\"p"}},
            {"index":1,"id":"c1","function":{"arguments":"{\"path"}}]}}]}"#,
        );
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[
            {"index":1,"function":{"name":"read_file","arguments":"\":\"a.py\"}"}},
            {"index":0,"function":{"arguments":"ath\":\".\"}"}}]}}]}"#,
        );
        let (_, calls, _) = a.finish();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].function.name, "list_dir");
        assert_eq!(calls[0].function.arguments, r#"{"path":"."}"#);
        assert_eq!(calls[1].function.name, "read_file");
        assert_eq!(calls[1].function.arguments, r#"{"path":"a.py"}"#);
    }

    #[test]
    fn done_sentinel_is_recognised() {
        let mut a = StreamAssembler::new();
        assert_eq!(a.push("[DONE]"), vec![StreamEvent::Done]);
        assert!(a.saw_done());
    }

    #[test]
    fn unparseable_chunk_is_skipped_not_fatal() {
        let mut a = StreamAssembler::new();
        a.push(&text_chunk("before "));
        assert!(a.push("{not json").is_empty());
        assert!(a.push("").is_empty());
        a.push(&text_chunk("after"));
        assert_eq!(a.text(), "before after");
    }

    #[test]
    fn tool_call_with_no_arguments_gets_an_empty_object() {
        // Models do this for zero-argument tools; `""` is not valid JSON and
        // would fail at the dispatch site instead.
        let mut a = StreamAssembler::new();
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c",
            "function":{"name":"status"}}]}}]}"#,
        );
        let (_, calls, _) = a.finish();
        assert_eq!(calls[0].function.arguments, "{}");
    }

    #[test]
    fn nameless_tool_fragment_is_dropped() {
        // Undispatchable; emitting it would mean inventing a tool name.
        let mut a = StreamAssembler::new();
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,
            "function":{"arguments":"{}"}}]}}]}"#,
        );
        let (_, calls, _) = a.finish();
        assert!(calls.is_empty());
    }

    #[test]
    fn missing_id_is_synthesised_from_the_index() {
        let mut a = StreamAssembler::new();
        a.push(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":3,
            "function":{"name":"grep","arguments":"{}"}}]}}]}"#,
        );
        let (_, calls, _) = a.finish();
        assert_eq!(calls[0].id, "call_3");
    }

    #[test]
    fn real_chunk_with_null_usage_parses() {
        // THE regression. Chutes sends `"usage": null` on every streaming
        // chunk. `#[serde(default)]` does not cover an explicit null, so this
        // used to fail to deserialize, and the skip-bad-chunks behaviour then
        // hid it: streaming produced nothing at all, with no error anywhere.
        let mut a = StreamAssembler::new();
        let events = a.push(crate::wire::REAL_CHUNK);
        assert!(
            !events.is_empty(),
            "real chunk produced no events — null `usage` is breaking deserialization again"
        );
        assert_eq!(events, vec![StreamEvent::ReasoningDelta("The".into())]);
    }

    #[test]
    fn null_valued_fields_do_not_break_a_chunk() {
        let mut a = StreamAssembler::new();
        let events = a.push(
            r#"{"choices":[{"index":0,"delta":{"content":"hi","tool_calls":null},
                "logprobs":null,"finish_reason":null}],"usage":null}"#,
        );
        assert_eq!(events, vec![StreamEvent::TextDelta("hi".into())]);
    }

    #[test]
    fn null_choices_array_is_tolerated() {
        let mut a = StreamAssembler::new();
        assert!(a.push(r#"{"choices":null,"usage":null}"#).is_empty());
    }

    #[test]
    fn reasoning_is_kept_separate_from_the_answer() {
        // A frontend must be able to fold thinking away, and reasoning must
        // never be concatenated into the answer text.
        let mut a = StreamAssembler::new();
        a.push(r#"{"choices":[{"delta":{"content":"","reasoning_content":"Let me think. "}}],"usage":null}"#);
        a.push(
            r#"{"choices":[{"delta":{"content":"","reasoning_content":"Done."}}],"usage":null}"#,
        );
        a.push(
            r#"{"choices":[{"delta":{"content":"1 2 3","reasoning_content":""}}],"usage":null}"#,
        );
        assert_eq!(a.reasoning(), "Let me think. Done.");
        assert_eq!(a.text(), "1 2 3");
    }

    #[test]
    fn empty_stream_finishes_cleanly() {
        let (text, calls, usage) = StreamAssembler::new().finish();
        assert!(text.is_empty());
        assert!(calls.is_empty());
        assert!(usage.is_none());
    }
}

#[cfg(test)]
mod endpoint_redaction_tests {
    use super::*;

    #[test]
    fn an_api_key_passed_as_a_url_is_not_echoed_back() {
        // A transposed argument must not put the user's credential into an
        // error message, a log, or a pasted bug report.
        let err = endpoint_for("cpk_aaaaaaaa.bbbb").unwrap_err();
        let text = err.to_string();
        assert!(!text.contains("aaaaaaaa"), "the key leaked: {text}");
        assert!(text.contains("an API key was passed"), "{text}");
    }

    #[test]
    fn an_ordinary_bad_url_is_still_shown_so_the_mistake_is_findable() {
        let err = endpoint_for("ftp://example.com").unwrap_err();
        assert!(err.to_string().contains("ftp://example.com"));
    }
}
