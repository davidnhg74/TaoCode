//! The `task` tool: a subagent with its own context.
//!
//! # What it is for
//!
//! Investigation. "Find every place this setting is read", "work out how
//! authentication flows through this repository" — questions whose answer is
//! short but whose working is thousands of tokens of file contents. Done in
//! the main loop, that working stays in the context for the rest of the
//! session and is paid for on every subsequent request. Done in a subagent,
//! only the answer comes back.
//!
//! # The subagent cannot change anything, and that is the design
//!
//! Its tool set is the read-only one: `read_file`, `list_dir`, `glob`,
//! `grep`, `git_status`, `git_diff`, `git_log`. No `edit_file`, no
//! `write_file`, no `bash`, no `git_commit`, and no MCP tools.
//!
//! This is not a limitation that was easier to build. A subagent's tool calls
//! never reach the user's permission prompt — there is no sensible way to
//! surface a nested agent's diff for approval while the parent is mid-turn,
//! and an approval dialog that cannot say which agent is asking is worse than
//! none. So a writing subagent would be a path by which files get modified
//! with no diff shown to anyone. Read-only means every tool it has is one the
//! permission system auto-approves anyway, so nothing is being bypassed.
//!
//! If the parent needs a change made, it makes it. The subagent tells it what
//! to change.
//!
//! # Budget
//!
//! A subagent spends the user's money without the user watching. Three limits
//! apply: its own turn ceiling, a per-call dollar ceiling, and — through
//! [`crate::cost::SharedSpend`] — the parent's session cap, which it reports
//! into so the ceiling the user set still holds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::{Tool, ToolRegistry, req_str};
use crate::agent::{Agent, ApproveAllDangerously, Completer};
use crate::cost::{CostTracker, SharedSpend};
use crate::errors::ToolError;
use crate::models::Price;
use crate::permission::{PermissionRequest, Risk};
use crate::workspace::Workspace;

/// Turn ceiling for one subagent.
pub const DEFAULT_SUBAGENT_TURNS: u32 = 20;

/// Dollar ceiling for one subagent call.
///
/// Separate from the session cap so a single runaway investigation cannot eat
/// the whole budget before the parent gets a chance to stop.
pub const DEFAULT_SUBAGENT_CAP_USD: f64 = 1.00;

/// Longest answer returned to the parent.
///
/// The point of a subagent is to return a conclusion rather than its working.
/// A subagent that returns 30k characters has defeated its own purpose, so
/// this is much tighter than the normal tool limit.
pub const MAX_ANSWER: usize = 8_000;

const SUBAGENT_PROMPT: &str = "\
You are a research subagent. You have been given one question by another agent.

- You can only read. You have no ability to edit files, run commands, or change \
anything, and asking for one will not produce it.
- Investigate, then answer the question that was asked and nothing else.
- Be specific: name files and line numbers. The agent that asked cannot see \
anything you looked at, only what you write.
- If you cannot determine something, say so plainly. Do not guess — a confident \
wrong answer is worse than an admitted gap, because the agent that asked will act \
on it.
- Answer in a few hundred words at most. Your working is not wanted, only the \
conclusion and the evidence for it.";

/// The tools a subagent gets: exactly those that change nothing.
///
/// Built by filtering on [`Risk::is_auto_approved`] rather than by listing
/// names, so a tool added later is included only if it is genuinely read-only.
/// A new writing tool cannot reach a subagent by someone forgetting to
/// exclude it here.
pub fn read_only_registry() -> ToolRegistry {
    let mut out = ToolRegistry::empty();
    for tool in ToolRegistry::builtin().into_tools() {
        if tool.risk().is_auto_approved() {
            out.add(tool);
        }
    }
    out
}

/// Spawns a nested read-only agent.
pub struct Task<C: Completer + Clone + 'static> {
    completer: C,
    model: String,
    price: Price,
    shared_spend: SharedSpend,
    max_turns: u32,
    cap_usd: f64,
    /// Set when the user cancels, so a subagent does not outlive the turn.
    cancel: Arc<AtomicBool>,
}

impl<C: Completer + Clone + 'static> Task<C> {
    pub fn new(completer: C, model: impl Into<String>, price: Price, shared: SharedSpend) -> Self {
        Self {
            completer,
            model: model.into(),
            price,
            shared_spend: shared,
            max_turns: DEFAULT_SUBAGENT_TURNS,
            cap_usd: DEFAULT_SUBAGENT_CAP_USD,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_cap(mut self, cap_usd: f64) -> Self {
        self.cap_usd = cap_usd;
        self
    }

    pub fn with_max_turns(mut self, turns: u32) -> Self {
        self.max_turns = turns;
        self
    }

    /// Shares a cancellation flag with the frontend.
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }
}

impl<C: Completer + Clone + 'static> Tool for Task<C> {
    fn name(&self) -> &str {
        "task"
    }

    fn description(&self) -> &str {
        "Delegate a self-contained research question to a subagent that can read the \
         project but cannot change it. Use this when answering something would mean \
         reading many files whose contents you do not need to keep — the subagent \
         returns only its conclusion. Give it one specific question and all the context \
         it needs: it cannot see this conversation. It cannot edit files or run \
         commands, so do not ask it to."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "question": {
                    "type": "string",
                    "description": "The self-contained question, including any context \
                                    the subagent needs. It cannot see this conversation."
                }
            },
            "required": ["question"]
        })
    }

    /// Reading only, so no prompt.
    ///
    /// Every tool the subagent can reach is one the permission system would
    /// auto-approve if the parent called it directly, so asking here would be
    /// asking about nothing.
    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let question = req_str(args, "question")?;
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Research: {}", first_line(&question)),
            detail: None,
            subject: String::new(),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let question = req_str(args, "question")?;
        if question.trim().is_empty() {
            return Err(ToolError::new("a subagent needs a question"));
        }
        if self.cancel.load(Ordering::SeqCst) {
            return Err(ToolError::new("cancelled"));
        }

        // Fail early if the shared counter is poisoned: a subagent whose
        // spend cannot be reported back would be spending outside the cap.
        drop(
            self.shared_spend
                .lock()
                .map_err(|_| ToolError::new("the shared spend counter is unusable"))?,
        );

        let completer = self.completer.clone();
        let model = self.model.clone();
        let price = self.price;
        let root = ws.root().to_path_buf();
        let max_turns = self.max_turns;
        let cap = self.cap_usd;
        let question_for_thread = question.clone();

        // A dedicated thread with its own runtime. `Tool::run` is synchronous
        // and is itself called from inside the parent's async loop, so
        // `block_on` here would panic; a separate thread is the one shape that
        // works without restructuring the agent.
        let handle = std::thread::Builder::new()
            .name("taocode-subagent".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| format!("cannot start a runtime for the subagent: {e}"))?;

                let workspace = Workspace::new(&root).map_err(|e| e.0)?;
                let mut agent = Agent::new(completer, workspace, model, price)
                    .with_system_prompt(SUBAGENT_PROMPT)
                    .with_registry(read_only_registry())
                    .with_cost_tracker(CostTracker::with_cap(Some(cap)))
                    .with_max_turns(max_turns);

                // Everything it can do is auto-approved anyway, so there is
                // no decision for a user to make and nothing to bypass.
                let mut approver = ApproveAllDangerously;
                let outcome = rt
                    .block_on(agent.run(&question_for_thread, &mut approver, &mut |_| {}))
                    .map_err(|e| e.to_string())?;

                Ok::<_, String>((outcome, agent.cost().own_usd()))
            })
            .map_err(|e| ToolError::new(format!("cannot start the subagent: {e}")))?;

        let joined = handle
            .join()
            .map_err(|_| ToolError::new("the subagent panicked"))?;

        match joined {
            Ok((outcome, spent)) => {
                // Recorded before returning, so the parent's next cap check
                // sees it even if this call is the one that blows the budget.
                if let Ok(mut total) = self.shared_spend.lock() {
                    *total += spent;
                }

                let mut answer = outcome.text.trim().to_string();
                if answer.is_empty() {
                    answer = "The subagent returned no answer.".to_string();
                }
                let mut out = truncate_answer(answer);
                // The parent should know what this cost and whether the
                // subagent actually finished, because a truncated
                // investigation reported as fact is a trap.
                out.push_str(&format!(
                    "\n\n[subagent: {} turns, ${:.4}, stopped because {}]",
                    outcome.turns,
                    spent,
                    describe(outcome.reason)
                ));
                Ok(out)
            }
            Err(message) => Err(ToolError::new(format!("the subagent failed: {message}"))),
        }
    }
}

fn describe(reason: crate::agent::StopReason) -> &'static str {
    use crate::agent::StopReason::*;
    match reason {
        Completed => "it finished",
        SpendCap => "it hit its own spending limit, so its answer may be incomplete",
        TurnLimit => "it ran out of steps, so its answer may be incomplete",
        RepeatedItself => "it got stuck repeating itself, so treat its answer with caution",
        Denied => "a tool was refused",
    }
}

fn truncate_answer(mut s: String) -> String {
    if s.chars().count() <= MAX_ANSWER {
        return s;
    }
    s = s.chars().take(MAX_ANSWER).collect();
    s.push_str("\n…[the subagent's answer was cut off here]");
    s
}

fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() > 70 {
        let mut short: String = line.chars().take(69).collect();
        short.push('…');
        short
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subagent_gets_no_tool_that_can_change_anything() {
        // The central property. If this fails, files can be modified with no
        // diff shown to anyone.
        let registry = read_only_registry();
        for name in registry.names() {
            assert!(
                !["edit_file", "write_file", "bash", "git_commit"].contains(&name),
                "{name} must not be available to a subagent"
            );
        }
    }

    #[test]
    fn a_subagent_still_gets_the_tools_it_needs_to_investigate() {
        let registry = read_only_registry();
        let names = registry.names();
        for needed in [
            "read_file",
            "list_dir",
            "glob",
            "grep",
            "git_status",
            "git_diff",
        ] {
            assert!(names.contains(&needed), "{needed} is missing: {names:?}");
        }
    }

    #[test]
    fn the_read_only_set_is_derived_from_risk_not_from_a_hardcoded_list() {
        // So a writing tool added later cannot reach a subagent by being
        // forgotten about here.
        let registry = read_only_registry();
        assert!(
            registry
                .into_tools()
                .iter()
                .all(|t| t.risk().is_auto_approved()),
            "every subagent tool must be auto-approved by risk"
        );
    }

    #[test]
    fn the_subagent_prompt_tells_it_not_to_guess() {
        // The parent acts on this answer and cannot see the working, so a
        // confident fabrication is the expensive failure.
        assert!(SUBAGENT_PROMPT.contains("Do not guess"));
        assert!(SUBAGENT_PROMPT.contains("cannot see"));
    }

    #[test]
    fn the_description_tells_the_model_the_subagent_is_blind_and_cannot_write() {
        let t = task_for_test();
        let d = t.description();
        assert!(d.contains("cannot see this conversation"), "{d}");
        assert!(d.contains("cannot edit files"), "{d}");
    }

    #[test]
    fn an_empty_question_is_refused() {
        let t = task_for_test();
        let ws = Workspace::new(std::env::temp_dir()).unwrap();
        let err = t.run(&ws, &json!({"question": "   "})).unwrap_err();
        assert!(err.0.contains("needs a question"), "{}", err.0);
    }

    #[test]
    fn a_long_answer_is_cut_on_a_character_boundary() {
        let long = "é".repeat(MAX_ANSWER + 500);
        let out = truncate_answer(long);
        assert!(out.contains("cut off here"));
    }

    #[test]
    fn a_short_answer_is_left_exactly_as_it_is() {
        assert_eq!(truncate_answer("fine".into()), "fine");
    }

    #[test]
    fn an_incomplete_subagent_says_so_rather_than_looking_finished() {
        // A truncated investigation reported as fact is a trap for the parent.
        use crate::agent::StopReason;
        assert!(describe(StopReason::TurnLimit).contains("incomplete"));
        assert!(describe(StopReason::SpendCap).contains("incomplete"));
        assert!(describe(StopReason::RepeatedItself).contains("caution"));
        assert_eq!(describe(StopReason::Completed), "it finished");
    }

    #[test]
    fn delegating_reads_so_it_does_not_interrupt_the_user() {
        let t = task_for_test();
        assert!(t.risk().is_auto_approved());
    }

    #[test]
    fn the_subagent_budget_is_bounded_by_default() {
        let t = task_for_test();
        assert!(t.cap_usd > 0.0 && t.cap_usd <= 2.0);
        assert!(t.max_turns > 0 && t.max_turns <= 30);
    }

    #[test]
    fn a_cancelled_turn_does_not_start_a_subagent() {
        let t = task_for_test().with_cancel(Arc::new(AtomicBool::new(true)));
        let ws = Workspace::new(std::env::temp_dir()).unwrap();
        let err = t.run(&ws, &json!({"question": "anything"})).unwrap_err();
        assert!(err.0.contains("cancelled"), "{}", err.0);
    }

    /// A completer that is never actually called by these tests. `Clone` is
    /// the only thing they need from it, and `ScriptedCompleter` holds a
    /// `Mutex` so it cannot provide that.
    #[derive(Clone)]
    struct Unused;

    impl Completer for Unused {
        fn complete<'a>(
            &'a self,
            _req: &'a crate::wire::ChatRequest,
        ) -> std::pin::Pin<
            Box<dyn Future<Output = crate::errors::Result<crate::http::Completion>> + Send + 'a>,
        > {
            Box::pin(async {
                Err(crate::errors::Error::Malformed(
                    "this completer is never called".into(),
                ))
            })
        }
    }

    fn task_for_test() -> Task<Unused> {
        Task::new(
            Unused,
            "test-model",
            Price {
                input_per_mtok: 1.0,
                cache_read_per_mtok: 0.1,
                output_per_mtok: 2.0,
            },
            Arc::new(std::sync::Mutex::new(0.0)),
        )
    }
}
