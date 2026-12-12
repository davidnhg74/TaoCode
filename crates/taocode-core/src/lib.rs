//! Core of Tao Code: the Chutes client, the agent loop, tools and cost
//! accounting.
//!
//! This crate deliberately knows nothing about Tauri, terminals, or any UI. It
//! is driven identically by the `tao` CLI and by the desktop app, and its tests
//! run with no network and no display. Anything that needs a window or a TTY
//! belongs in a frontend, not here.
//!
//! # Where the money goes
//!
//! Chutes bills per token with no free tier, so an agent loop spends a user's
//! money on its own initiative. [`cost`] computes running spend from the
//! `usage` every response carries, using prices read live from the API by
//! [`models`] — never a compiled-in table, because Chutes rates move with
//! Bittensor subnet economics.
//!
//! # Safety posture
//!
//! Reads are cheap and reversible; writes and shell commands are not. The
//! permission boundary therefore sits at the tool, not at the request. See the
//! `tools` module (Phase 2).

#![forbid(unsafe_code)]

pub mod agent;
pub mod client;
pub mod config;
pub mod cost;
pub mod errors;
pub mod http;
pub mod mcp;
pub mod models;
pub mod permission;
pub mod secrets;
pub mod session;
pub mod tools;
pub mod verify;
pub mod wire;
pub mod workspace;

pub use agent::{Agent, AgentEvent, Approver, Completer, Outcome, StopReason};
pub use client::{DEFAULT_BASE_URL, StreamAssembler, StreamEvent, endpoint_for};
pub use config::{Instructions, Settings, find_instructions, system_prompt};
pub use cost::{CostTracker, DEFAULT_CAP_USD, TurnCost, turn_cost};
pub use errors::{Error, Result, ToolError};
pub use http::{ChutesClient, Completion};
pub use mcp::{McpHub, McpServer};
pub use models::{Catalog, ModelInfo, Price};
pub use permission::{
    Decision, EXIT_PLAN_TOOL, Grant, PermissionPolicy, PermissionRequest, Risk, RuleSet,
};
pub use secrets::{KeySource, ResolvedKey};
pub use session::{SessionRecord, SessionSummary};
pub use tools::plan::{ExitPlanMode, PLAN_MODE_PROMPT, PlanFlag};
pub use tools::{Tool, ToolRegistry};
pub use wire::{Message, Role, ToolCall, ToolSpec, Usage};
pub use workspace::Workspace;

/// The model Tao Code uses when the user has not chosen one.
///
/// Picked on measured evidence, not vibes: it passed the Phase 0 agentic gate
/// in 7 turns with zero tool-schema violations, carries 1M context, and has
/// the best quality-per-dollar of the capable tier. See `docs/model-eval.md`.
pub const DEFAULT_MODEL: &str = "zai-org/GLM-5.3";

/// Environment variable holding the user's Chutes API key.
///
/// Named for Chutes rather than for this program on purpose: it is a Chutes
/// credential, Chutes bills it, and calling it `TAO_API_KEY` would obscure
/// both facts.
pub const API_KEY_ENV: &str = "CHUTES_API_KEY";
