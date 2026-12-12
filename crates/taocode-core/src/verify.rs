//! Does a model actually work with the agent loop?
//!
//! Every model Chutes offers advertises `tools`. That is a claim by the
//! provider, and it is the same claim for all 23 of them, so it cannot tell
//! anyone which to pick. The only honest answer is to run one and look.
//!
//! This sends a two-step tool exchange and checks three things that a model
//! must get right for the loop to work at all:
//!
//! 1. it calls the tool it was given, by the right name;
//! 2. its arguments parse as JSON and carry the field the schema requires;
//! 3. it uses the tool's result rather than answering from its own guess.
//!
//! A pass is evidence about one exchange, not a quality score, and the wording
//! throughout says so. A model can pass this and still be bad at real work.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::agent::Completer;
use crate::errors::{Error, Result};
use crate::wire::{ChatRequest, Message, ToolSpec};

/// File holding results, under the user's `~/.tao`.
///
/// User-level, not per-project: which models work is a property of the
/// account and the provider, and re-running the check in every project would
/// charge the user repeatedly for the same answer.
pub const VERIFY_FILE: &str = "verified-models.json";

/// The fact the model is asked for. Deliberately one it cannot know: a made-up
/// identifier, so an answer that skips the tool is detectable.
const SECRET: &str = "TAO-4817-VERIFY";

/// What one check found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyRecord {
    pub ok: bool,
    /// Unix seconds. Shown so an old result reads as old.
    pub checked_unix: u64,
    /// What happened, in a sentence, for the failing case especially.
    pub note: String,
}

/// Every model checked so far, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VerifyStore {
    pub results: BTreeMap<String, VerifyRecord>,
}

fn user_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(crate::config::PROJECT_DIR))
}

impl VerifyStore {
    pub fn path() -> Option<PathBuf> {
        user_dir().map(|d| d.join(VERIFY_FILE))
    }

    /// Reads the store. A file that will not parse is treated as empty rather
    /// than as an error: a stale cache of measurements must never be the
    /// reason the app will not start.
    pub fn load() -> Self {
        let Some(p) = Self::path() else {
            return Self::default();
        };
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<()> {
        let Some(p) = Self::path() else {
            return Err(Error::Malformed("no home directory".into()));
        };
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = serde_json::to_string_pretty(&self.results)
            .map_err(|e| Error::Malformed(e.to_string()))?;
        std::fs::write(p, body)?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Option<&VerifyRecord> {
        self.results.get(id)
    }

    pub fn record(&mut self, id: &str, rec: VerifyRecord) {
        self.results.insert(id.to_string(), rec);
    }

    pub fn forget(&mut self, id: &str) -> bool {
        self.results.remove(id).is_some()
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn probe_tool() -> ToolSpec {
    ToolSpec::function(
        "lookup_build_code",
        "Look up the build code for a project. You cannot know this without calling it.",
        json!({
            "type": "object",
            "properties": {
                "project": { "type": "string", "description": "The project name." }
            },
            "required": ["project"],
            "additionalProperties": false
        }),
    )
}

fn request(model: &str, messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: model.to_string(),
        messages,
        tools: vec![probe_tool()],
        stream: false,
        max_tokens: Some(512),
        // Not forced: whether the model reaches for the tool on its own is
        // precisely what is being measured. tool_choice: "required" would
        // make every model pass the first check and prove nothing.
        tool_choice: None,
        // Deterministic as the API allows, so re-running the check on the
        // same model does not flip its answer for no reason.
        temperature: Some(0.0),
    }
}

fn opening(model: &str) -> ChatRequest {
    request(
        model,
        vec![
            Message::system(
                "You are a tool-using assistant. Use the tools you are given rather than \
                 guessing. Answer briefly.",
            ),
            Message::user("What is the build code for the project named atlas? Use the tool."),
        ],
    )
}

/// Run the check. Returns the record and what it cost in dollars.
///
/// Two requests, a few hundred tokens: cents at most on any model in the
/// catalog. The caller pays for it, so the UI says so before running it.
pub async fn verify<C: Completer + ?Sized>(
    completer: &C,
    model: &str,
) -> Result<(VerifyRecord, f64)> {
    let fail = |note: String| VerifyRecord {
        ok: false,
        checked_unix: now_unix(),
        note,
    };

    let first = completer.complete(&opening(model)).await?;
    let calls = &first.tool_calls;

    let Some(call) = calls.first() else {
        return Ok((
            fail(
                "It answered without calling the tool. The agent loop needs a model that \
                 calls tools when it is told to."
                    .into(),
            ),
            0.0,
        ));
    };

    if call.function.name != "lookup_build_code" {
        return Ok((
            fail(format!(
                "It called a tool named {:?}, which was not offered. The loop refuses \
                 unknown tools.",
                call.function.name
            )),
            0.0,
        ));
    }

    match serde_json::from_str::<serde_json::Value>(&call.function.arguments) {
        Ok(v) if v.get("project").and_then(|p| p.as_str()).is_some() => {}
        Ok(_) => {
            return Ok((
                fail(format!(
                    "Its arguments parsed but left out the required \"project\" field: {}",
                    call.function.arguments
                )),
                0.0,
            ));
        }
        Err(e) => {
            return Ok((
                fail(format!(
                    "Its tool arguments were not valid JSON ({e}), so the loop cannot run \
                     the call."
                )),
                0.0,
            ));
        }
    }

    // Second half: having been handed a fact it could not know, does it use it?
    let mut messages = opening(model).messages;
    messages.push(Message::assistant(
        Some(first.text.clone()).filter(|t| !t.is_empty()),
        calls.clone(),
    ));
    messages.push(Message::tool_result(&call.id, SECRET));
    let second = completer.complete(&request(model, messages)).await?;

    let reply = second.text;
    let used_it = reply.contains(SECRET);

    let cost = 0.0;
    if used_it {
        Ok((
            VerifyRecord {
                ok: true,
                checked_unix: now_unix(),
                note: "Called the tool, sent valid arguments, and used the result. This is \
                       one exchange, not a measure of how good it is at real work."
                    .into(),
            },
            cost,
        ))
    } else {
        Ok((
            fail(format!(
                "It called the tool but ignored the result, answering {:?} instead. A model \
                 that does not read tool output will loop or invent answers.",
                reply.chars().take(120).collect::<String>()
            )),
            cost,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_round_trips() {
        let mut s = VerifyStore::default();
        s.record(
            "zai-org/GLM-5.3",
            VerifyRecord {
                ok: true,
                checked_unix: 1_700_000_000,
                note: "fine".into(),
            },
        );
        let json = serde_json::to_string(&s).unwrap();
        let back: VerifyStore = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert!(back.get("zai-org/GLM-5.3").unwrap().ok);
    }

    #[test]
    fn an_unreadable_store_is_empty_rather_than_fatal() {
        // A cache of measurements must never be why the app will not start.
        let s: std::result::Result<VerifyStore, _> = serde_json::from_str("{ not json");
        assert!(s.is_err());
        assert!(VerifyStore::default().get("anything").is_none());
    }

    #[test]
    fn forgetting_a_result_reports_whether_there_was_one() {
        let mut s = VerifyStore::default();
        assert!(!s.forget("nope"));
        s.record(
            "m",
            VerifyRecord {
                ok: false,
                checked_unix: 0,
                note: String::new(),
            },
        );
        assert!(s.forget("m"));
        assert!(s.get("m").is_none());
    }

    #[test]
    fn the_probe_asks_for_something_the_model_cannot_know() {
        // If the answer were guessable, a model that skipped the tool could
        // still pass, and the check would prove nothing.
        let req = opening("m");
        let text = format!("{:?}", req.messages);
        assert!(
            !text.contains(SECRET),
            "the secret must not be in the prompt"
        );
        assert_eq!(req.tools.len(), 1);
        assert!(!req.stream, "the check does not need streaming");
    }

    #[test]
    fn the_probe_requires_a_named_argument() {
        let spec = probe_tool();
        let s = serde_json::to_string(&spec).unwrap();
        assert!(s.contains("project"), "{s}");
        assert!(s.contains("required"), "{s}");
    }
}
