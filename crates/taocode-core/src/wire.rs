//! Serde types for the Chutes `/v1/chat/completions` wire format.
//!
//! Chutes is OpenAI-compatible, so these mirror that shape. Two deviations
//! were found by probing the live API and are handled here rather than being
//! discovered in production:
//!
//! 1. **Streaming chunks can carry an empty `choices` array.** Those chunks
//!    exist only to deliver `usage` at the end of a stream. Any parser that
//!    indexes `choices[0]` unconditionally will panic part-way through a
//!    perfectly normal response. `choices` is therefore a plain `Vec` that
//!    callers must check, and [`crate::client`] skips the empty ones.
//!
//! 2. **`usage.prompt_tokens_details` varies by model.** Some models return
//!    `text_tokens`, some `image_tokens`, some neither. Only `cached_tokens`
//!    is relied on, and it defaults to zero, so a model that omits the block
//!    costs us accuracy in the cost estimate and nothing else.
//!
//! Unknown fields are ignored throughout: this talks to a fleet of
//! independently served models, and a strict parser would turn a harmless new
//! field on one of them into a hard failure for everybody.

use serde::{Deserialize, Deserializer, Serialize};

/// Accept an explicit JSON `null` as the type's default.
///
/// This exists because of a bug that broke streaming completely while every
/// offline test passed. `#[serde(default)]` fires only when a field is
/// *missing*; Chutes sends `"usage": null` on every streaming chunk, which is
/// present and null, so deserialization failed on each one. Combined with a
/// parser that skipped unparseable chunks, the result was a silent total
/// failure: no text, no tool calls, no error.
///
/// Anything that can arrive as null now goes through here.
fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// A role in the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// One message in the conversation.
///
/// The `tool_calls` / `tool_call_id` pairing is load-bearing and easy to get
/// wrong: an assistant message that made tool calls must be followed by one
/// `Tool` message per call, each echoing the matching `id`. Chutes rejects a
/// history where those do not line up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,

    /// Absent on an assistant turn that only made tool calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,

    /// `null` and absent both mean "no calls".
    ///
    /// Several Chutes models send an explicit `"tool_calls": null` on a turn
    /// that made none. `#[serde(default)]` fires only on an *absent* field, so
    /// without this the whole response fails to parse and the model looks
    /// broken. This is the same bug that silently broke streaming in Phase 1,
    /// found again here because five models in the catalog hit it.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tool_calls: Vec<ToolCall>,

    /// Set only on a `Tool` message; must match the `id` of the call it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: Some(text.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Some(text.into()),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// An assistant turn, with any tool calls it made.
    pub fn assistant(text: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: text,
            tool_calls,
            tool_call_id: None,
        }
    }

    /// The result of one tool call, answering `id`.
    pub fn tool_result(id: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Some(body.into()),
            tool_calls: Vec::new(),
            tool_call_id: Some(id.into()),
        }
    }
}

/// A function call the model wants performed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    /// Always `"function"` today. Kept so the field round-trips.
    #[serde(default = "function_type")]
    pub r#type: String,
    pub function: FunctionCall,
}

fn function_type() -> String {
    "function".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    /// A JSON *string*, not an object. Models do emit invalid JSON here, so
    /// this stays unparsed until the agent loop can turn a parse failure into
    /// a message the model can recover from.
    pub arguments: String,
}

/// A tool offered to the model.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    pub r#type: &'static str,
    pub function: FunctionSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FunctionSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments object.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    pub fn function(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            r#type: "function",
            function: FunctionSpec {
                name: name.into(),
                description: description.into(),
                parameters,
            },
        }
    }
}

/// A chat completion request.
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    pub stream: bool,
}

/// Token accounting for one response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u64,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, deserialize_with = "null_as_default")]
    pub prompt_tokens_details: PromptDetails,
}

impl Usage {
    /// Prompt tokens that were *not* served from cache, and so bill at the
    /// full input rate.
    ///
    /// Saturating, because a model reporting more cached tokens than prompt
    /// tokens is nonsense we should absorb rather than panic on.
    pub fn uncached_prompt_tokens(&self) -> u64 {
        self.prompt_tokens
            .saturating_sub(self.prompt_tokens_details.cached_tokens)
    }

    pub fn cached_tokens(&self) -> u64 {
        self.prompt_tokens_details
            .cached_tokens
            .min(self.prompt_tokens)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptDetails {
    #[serde(default)]
    pub cached_tokens: u64,
}

/// A non-streaming chat completion response.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatResponse {
    /// May be empty, absent, or explicitly null. See the module docs.
    #[serde(default, deserialize_with = "null_as_default")]
    pub choices: Vec<Choice>,
    /// Chutes sends `"usage": null` on every streaming chunk until the last.
    #[serde(default, deserialize_with = "null_as_default")]
    pub usage: Usage,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    #[serde(default)]
    pub message: Option<Message>,
    #[serde(default)]
    pub delta: Option<Delta>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// One real streaming chunk, captured from the live API, kept as a test
/// fixture. Hand-written fixtures were what let the null-usage bug through.
#[cfg(test)]
pub(crate) const REAL_CHUNK: &str = r#"{"id":"chatcmpl-445558ae","object":"chat.completion.chunk","created":1797083243,"model":"glm-5.3","choices":[{"index":0,"delta":{"content":"","reasoning_content":"The"},"logprobs":null,"finish_reason":null}],"usage":null}"#;

/// A streaming increment.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Delta {
    #[serde(default)]
    pub content: Option<String>,
    /// Reasoning models (GLM-5.3 among them) stream their chain of thought
    /// here, with `content` left empty until the answer proper begins. These
    /// tokens are billed as output, so dropping them silently would hide both
    /// the model's work and part of the bill.
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub tool_calls: Vec<ToolCallDelta>,
}

/// A partial tool call. The `name` arrives once; `arguments` accumulate across
/// chunks and must be concatenated in `index` order.
#[derive(Debug, Clone, Deserialize)]
pub struct ToolCallDelta {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<FunctionCallDelta>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FunctionCallDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_with_empty_choices_parses() {
        // This is the trap: a real Chutes stream emits usage-only chunks.
        // Parsing must succeed and yield no choices, not error or panic.
        let raw = r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#;
        let r: ChatResponse = serde_json::from_str(raw).unwrap();
        assert!(r.choices.is_empty());
        assert_eq!(r.usage.prompt_tokens, 10);
    }

    #[test]
    fn unknown_fields_are_ignored() {
        // A new field on one model must not break every model.
        let raw = r#"{"choices":[],"usage":{"prompt_tokens":1,
            "prompt_tokens_details":{"cached_tokens":1,"text_tokens":9,"image_tokens":0}},
            "some_new_field":{"nested":true}}"#;
        let r: ChatResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(r.usage.prompt_tokens_details.cached_tokens, 1);
    }

    #[test]
    fn usage_splits_cached_from_uncached() {
        let u = Usage {
            prompt_tokens: 9024,
            prompt_tokens_details: PromptDetails {
                cached_tokens: 6656,
            },
            ..Default::default()
        };
        assert_eq!(u.cached_tokens(), 6656);
        assert_eq!(u.uncached_prompt_tokens(), 2368);
    }

    #[test]
    fn usage_absorbs_nonsense_cached_count() {
        // cached > prompt is not physically meaningful; clamp instead of panic.
        let u = Usage {
            prompt_tokens: 100,
            prompt_tokens_details: PromptDetails { cached_tokens: 500 },
            ..Default::default()
        };
        assert_eq!(u.uncached_prompt_tokens(), 0);
        assert_eq!(u.cached_tokens(), 100);
    }

    #[test]
    fn missing_prompt_details_defaults_to_uncached() {
        let u: Usage = serde_json::from_str(r#"{"prompt_tokens":50}"#).unwrap();
        assert_eq!(u.cached_tokens(), 0);
        assert_eq!(u.uncached_prompt_tokens(), 50);
    }

    #[test]
    fn assistant_tool_call_message_round_trips() {
        let m = Message::assistant(
            None,
            vec![ToolCall {
                id: "call_1".into(),
                r#type: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: r#"{"path":"a"}"#.into(),
                },
            }],
        );
        let json = serde_json::to_string(&m).unwrap();
        // `content: null` must not be emitted; some servers reject it.
        assert!(!json.contains("\"content\""), "got {json}");
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn tool_result_message_carries_its_id() {
        let m = Message::tool_result("call_1", "ok");
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains(r#""tool_call_id":"call_1""#), "got {json}");
        assert!(!json.contains("tool_calls"), "got {json}");
    }
}

#[cfg(test)]
mod null_tool_calls_tests {
    use super::*;

    /// Captured from a real Chutes response. Five of the twenty-three models
    /// in the catalog send `tool_calls: null`; before this was handled, every
    /// one of them failed to parse and was indistinguishable from a model
    /// that cannot call tools at all.
    const REAL_NULL_TOOL_CALLS: &str = r#"{
        "role": "assistant",
        "content": "Here is the answer.",
        "tool_calls": null,
        "reasoning_content": null
    }"#;

    #[test]
    fn a_null_tool_calls_field_parses_as_no_calls() {
        let m: Message = serde_json::from_str(REAL_NULL_TOOL_CALLS).unwrap();
        assert!(m.tool_calls.is_empty());
        assert_eq!(m.content.as_deref(), Some("Here is the answer."));
    }

    #[test]
    fn an_absent_tool_calls_field_still_parses() {
        let m: Message = serde_json::from_str(r#"{"role":"assistant","content":"hi"}"#).unwrap();
        assert!(m.tool_calls.is_empty());
    }

    #[test]
    fn real_tool_calls_still_parse() {
        let m: Message = serde_json::from_str(
            r#"{"role":"assistant","content":null,"tool_calls":[
                 {"id":"c1","type":"function",
                  "function":{"name":"read_file","arguments":"{\"path\":\"a.rs\"}"}}]}"#,
        )
        .unwrap();
        assert_eq!(m.tool_calls.len(), 1);
        assert_eq!(m.tool_calls[0].function.name, "read_file");
    }
}
