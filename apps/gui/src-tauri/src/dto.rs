//! Serializable mirrors of the core's types.
//!
//! The core crate knows nothing about Tauri or serde-for-IPC, and that is
//! deliberate: it is driven by the CLI and the test suite as well as by this
//! app. So the shapes the webview sees are declared here and mapped across.
//! The duplication is the price of keeping IPC concerns out of the agent.
//!
//! Two rules hold for everything in this file:
//!
//! * **No secret ever gets a field here.** The key is represented as
//!   `hasKey: bool` and nothing else. There is no DTO that can carry it, so
//!   there is no accidental path to the webview, to a devtools inspector, or
//!   to a frontend error report.
//! * **`detail` is passed through verbatim.** It is the diff or the exact
//!   command the user is being asked to approve. Summarising it here would
//!   mean the user approves one thing and another happens.

use serde::{Deserialize, Serialize};
use taocode_core::agent::{AgentEvent, Outcome, StopReason};
use taocode_core::models::ModelInfo;
use taocode_core::permission::{Decision, PermissionRequest, Risk};

/// Where the app will send, which model it will use, and whether a key exists.
///
/// Mirrors the CLI's view of the same state so the two cannot drift: both read
/// `.tao/settings.json` and the same keychain entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiSettings {
    pub base_url: String,
    pub model: String,
    /// Whether a key is stored. **Never the key.**
    pub has_key: bool,
    /// Where the stored key came from, for display: the environment wins over
    /// the keychain, and a user who set the variable should be told that
    /// rather than wondering why Settings looks empty.
    pub key_source: Option<String>,
    /// Redacted form, e.g. `cpk_cc19…NP5D`. First four and last four only.
    pub key_hint: Option<String>,
    pub spend_cap_usd: Option<f64>,
    pub max_turns: u32,
    /// Absolute path of the project the agent will act on, if one is chosen.
    pub workspace: Option<String>,
    /// Which instructions file was found, if any — `TAO.md` or `CLAUDE.md`.
    pub instructions: Option<String>,
    /// How many saved permission rules exist, so the user can see that the
    /// app has standing permission it was granted earlier.
    pub saved_rules: usize,
    /// Whether every permission prompt is being skipped for this session.
    ///
    /// Session state, not a setting: it is deliberately absent from
    /// `.tao/settings.json` and resets when the app is relaunched. A mode that
    /// turns off the app's only safety mechanism should not be something the
    /// user can leave on months ago and forget about.
    pub bypass_permissions: bool,
}

/// One row of the model picker.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRow {
    pub id: String,
    pub context_length: u64,
    pub max_output: u64,
    /// Dollars per million input tokens.
    pub input_per_mtok: f64,
    /// Dollars per million cached input tokens. Equal to `input_per_mtok`
    /// when the API did not report a cache rate — see `models.rs` for why
    /// that fallback overestimates on purpose.
    pub cache_read_per_mtok: f64,
    pub output_per_mtok: f64,
    pub supports_tools: bool,
}

impl ModelRow {
    pub fn from_info(m: &ModelInfo) -> Self {
        Self {
            id: m.id.clone(),
            context_length: m.context_length,
            max_output: m.max_output,
            input_per_mtok: m.price.input_per_mtok,
            cache_read_per_mtok: m.price.cache_read_per_mtok,
            output_per_mtok: m.price.output_per_mtok,
            supports_tools: m.supports_tools(),
        }
    }
}

/// What the user clicked on a permission prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GuiDecision {
    Allow,
    AllowAlways,
    Deny,
}

impl From<GuiDecision> for Decision {
    fn from(d: GuiDecision) -> Self {
        match d {
            GuiDecision::Allow => Decision::Allow,
            GuiDecision::AllowAlways => Decision::AllowAlways,
            GuiDecision::Deny => Decision::Deny,
        }
    }
}

fn risk_name(r: Risk) -> &'static str {
    match r {
        Risk::Read => "read",
        Risk::Write => "write",
        Risk::Execute => "execute",
    }
}

fn stop_name(r: StopReason) -> &'static str {
    match r {
        StopReason::Completed => "completed",
        StopReason::SpendCap => "spendCap",
        StopReason::TurnLimit => "turnLimit",
        StopReason::RepeatedItself => "repeatedItself",
        StopReason::Denied => "denied",
    }
}

/// Everything the webview is told while a turn runs.
///
/// Sent over a Tauri `Channel`, which is point-to-point: a global event would
/// be delivered to every window and is harder to reason about when one of the
/// payloads is a diff awaiting approval.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GuiEvent {
    /// Something the user needs to know that is not the model talking — an
    /// MCP server that was not started, for example. Kept distinct from
    /// `Text` so the UI can style it as the app speaking rather than the
    /// model, and so it is never mistaken for an answer.
    Notice {
        text: String,
    },
    TurnStarted {
        turn: u32,
    },
    /// Chain-of-thought. Kept separate from `Text` so the UI can fold it away;
    /// it is also billed, which is why it is shown at all rather than dropped.
    Reasoning {
        text: String,
    },
    Text {
        text: String,
    },
    ToolStarted {
        id: String,
        name: String,
        summary: String,
    },
    ToolAutoApproved {
        name: String,
        reason: String,
    },
    ToolDenied {
        name: String,
        summary: String,
    },
    #[serde(rename_all = "camelCase")]
    ToolFinished {
        id: String,
        name: String,
        output: String,
        is_error: bool,
    },
    #[serde(rename_all = "camelCase")]
    Cost {
        turn_usd: f64,
        session_usd: f64,
        cache_hit_rate: f64,
    },
    /// The agent is blocked until `permission_respond` is called with this id.
    #[serde(rename_all = "camelCase")]
    Permission {
        id: u64,
        tool: String,
        risk: &'static str,
        summary: String,
        /// The diff, or the exact command. Shown verbatim.
        detail: Option<String>,
        subject: String,
    },
    #[serde(rename_all = "camelCase")]
    Finished {
        reason: &'static str,
        text: String,
        turns: u32,
        cost_usd: f64,
    },
    /// The turn ended in an error rather than a stop reason.
    Failed {
        message: String,
    },
}

impl GuiEvent {
    /// Maps a core event, or `None` for ones the UI has no use for.
    pub fn from_agent(e: AgentEvent) -> Option<Self> {
        Some(match e {
            AgentEvent::TurnStarted { turn } => Self::TurnStarted { turn },
            AgentEvent::ReasoningDelta(text) => Self::Reasoning { text },
            AgentEvent::Text(text) => Self::Text { text },
            AgentEvent::ToolStarted { id, name, summary } => {
                Self::ToolStarted { id, name, summary }
            }
            AgentEvent::ToolAutoApproved { name, reason } => {
                Self::ToolAutoApproved { name, reason }
            }
            AgentEvent::ToolDenied { name, summary } => Self::ToolDenied { name, summary },
            AgentEvent::ToolFinished {
                id,
                name,
                output,
                is_error,
            } => Self::ToolFinished {
                id,
                name,
                output,
                is_error,
            },
            AgentEvent::CostUpdate {
                turn_usd,
                session_usd,
                cache_hit_rate,
            } => Self::Cost {
                turn_usd,
                session_usd,
                cache_hit_rate,
            },
            // The loop's own Finished carries only a reason; the app sends its
            // own richer Finished once `run` returns with the outcome.
            AgentEvent::Finished { .. } => return None,
        })
    }

    pub fn permission(id: u64, req: &PermissionRequest) -> Self {
        Self::Permission {
            id,
            tool: req.tool.clone(),
            risk: risk_name(req.risk),
            summary: req.summary.clone(),
            detail: req.detail.clone(),
            subject: req.subject.clone(),
        }
    }

    pub fn notice(text: impl Into<String>) -> Self {
        GuiEvent::Notice { text: text.into() }
    }

    pub fn finished(o: &Outcome) -> Self {
        Self::Finished {
            reason: stop_name(o.reason),
            text: o.text.clone(),
            turns: o.turns,
            cost_usd: o.cost_usd,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_serialise_as_camel_case_and_carry_no_key_field() {
        let s = GuiSettings {
            bypass_permissions: false,
            base_url: "https://llm.chutes.ai/v1".into(),
            model: "zai-org/GLM-5.3".into(),
            has_key: true,
            key_source: Some("keychain".into()),
            key_hint: Some("cpk_abcd…wxyz".into()),
            spend_cap_usd: Some(5.0),
            max_turns: 50,
            workspace: Some("/tmp/p".into()),
            instructions: Some("TAO.md".into()),
            saved_rules: 2,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"hasKey\":true"));
        assert!(json.contains("\"spendCapUsd\":5.0"));
        // The only representation of the key is the boolean and the hint.
        // A field literally named "key" would be a leak.
        assert!(!json.contains("\"key\":"));
    }

    #[test]
    fn a_permission_event_passes_the_detail_through_byte_for_byte() {
        // The user approves what this string says. If the mapping altered it,
        // the prompt and the action would disagree.
        let diff = "--- a\n+++ b\n-  old line\n+  new line\n";
        let req = PermissionRequest {
            tool: "edit_file".into(),
            risk: Risk::Write,
            summary: "Edit src/main.rs".into(),
            detail: Some(diff.to_string()),
            subject: "src/main.rs".into(),
        };
        let GuiEvent::Permission { detail, risk, .. } = GuiEvent::permission(7, &req) else {
            panic!("wrong variant");
        };
        assert_eq!(detail.as_deref(), Some(diff));
        assert_eq!(risk, "write");
    }

    #[test]
    fn the_loops_own_finished_is_dropped_so_it_cannot_arrive_twice() {
        assert!(
            GuiEvent::from_agent(AgentEvent::Finished {
                reason: StopReason::Completed
            })
            .is_none()
        );
    }

    #[test]
    fn events_are_tagged_by_kind_so_the_frontend_can_switch_on_one_field() {
        let e = GuiEvent::ToolFinished {
            id: "1".into(),
            name: "bash".into(),
            output: "ok".into(),
            is_error: false,
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"kind\":\"toolFinished\""), "{json}");
        assert!(json.contains("\"isError\":false"), "{json}");
    }

    #[test]
    fn every_decision_maps_to_the_core_enum() {
        assert_eq!(Decision::from(GuiDecision::Allow), Decision::Allow);
        assert_eq!(
            Decision::from(GuiDecision::AllowAlways),
            Decision::AllowAlways
        );
        assert_eq!(Decision::from(GuiDecision::Deny), Decision::Deny);
    }
}
