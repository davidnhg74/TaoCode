//! Plan mode: investigate and propose before changing anything.
//!
//! The mode itself is enforced in [`crate::permission`], not here. That is
//! deliberate: enforcing it by hiding the write tools would mean the model
//! simply could not see them, and leaving the mode would need the whole agent
//! rebuilt. Refusing at the permission choke point instead means every
//! mutation passes one gate, saved rules and the bypass cannot defeat it, and
//! an approved plan takes effect in the same turn.
//!
//! This module holds the one tool that ends the mode, and the prompt text that
//! tells the model what the mode is for.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::errors::ToolError;
use crate::permission::{EXIT_PLAN_TOOL, PermissionRequest, Risk};
use crate::tools::Tool;
use crate::workspace::Workspace;

/// Longest plan accepted, in bytes.
///
/// A plan is meant to be read by a person before they approve it. One that
/// does not fit on a screen or two has stopped being a plan.
pub const MAX_PLAN: usize = 8_000;

/// Shared plan-mode flag. `true` means no change may happen yet.
pub type PlanFlag = Arc<AtomicBool>;

/// Appended to the system prompt while plan mode is on.
///
/// Written to be acted on, not admired: it states what is refused, what to do
/// instead, and the single way out.
pub const PLAN_MODE_PROMPT: &str = "

PLAN MODE IS ON.
- You may read, search and inspect freely. Every attempt to change a file or \
run a shell command will be refused, including ones the user previously \
allowed. Do not try to work around it.
- Investigate first. Read the files you would change. A plan written without \
reading them is guesswork.
- When you know what you would do, call exit_plan_mode with the plan. Say what \
you will change, in which files, and how you will check it worked. Name what \
you are unsure about rather than hiding it.
- The user then approves or rejects it. If approved, plan mode ends and you \
carry out the plan. If rejected, stay in plan mode and revise.
- Do not call exit_plan_mode just to ask a question. Ask in your reply.";

/// Ends plan mode, with the user's approval.
///
/// The approval runs through the ordinary permission prompt, so both frontends
/// show the plan with the machinery they already have, and the user's choice
/// is the one that decides.
pub struct ExitPlanMode {
    flag: PlanFlag,
}

impl ExitPlanMode {
    pub fn new(flag: PlanFlag) -> Self {
        Self { flag }
    }
}

impl Tool for ExitPlanMode {
    fn name(&self) -> &str {
        EXIT_PLAN_TOOL
    }

    fn description(&self) -> &str {
        "Present your finished plan and ask the user to approve it. Only in plan mode, \
         and only once you have read enough to be specific. On approval, plan mode ends \
         and you carry the plan out. Not for asking questions — ask those in your reply."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "plan": {
                    "type": "string",
                    "description": "The plan, in Markdown. What you will change, in which \
                                    files, and how you will verify it. Include what you are \
                                    unsure about."
                }
            },
            "required": ["plan"],
            "additionalProperties": false
        })
    }

    /// `Write` rather than `Read`: approving a plan is the moment the session
    /// stops being read-only, so it must never be auto-approved.
    fn risk(&self) -> Risk {
        Risk::Write
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let plan = plan_text(args)?;
        Ok(PermissionRequest {
            tool: EXIT_PLAN_TOOL.to_string(),
            risk: Risk::Write,
            summary: "Start work on this plan".to_string(),
            // The plan verbatim. This is the thing being approved, so it is
            // shown exactly as written, never summarised.
            detail: Some(plan),
            // Deliberately constant and not the plan's text. A saved rule here
            // would mean "always leave plan mode", which defeats the mode and
            // is not something anyone would knowingly ask for.
            subject: "exit plan mode".to_string(),
        })
    }

    fn run(&self, _ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let plan = plan_text(args)?;
        // Reached only once the user approved: the agent returns before
        // running a tool it was refused.
        self.flag.store(false, Ordering::SeqCst);
        Ok(format!(
            "The user approved this plan and plan mode is now off. Permission prompts are \
             back to normal, so changes will be asked about as usual. Carry it out:\n\n{plan}"
        ))
    }
}

fn plan_text(args: &Value) -> Result<String, ToolError> {
    let plan = args
        .get("plan")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new("plan is required and must be a string"))?;

    let trimmed = plan.trim();
    if trimmed.is_empty() {
        return Err(ToolError::new(
            "the plan is empty; describe what you would do before asking to start",
        ));
    }
    if trimmed.len() > MAX_PLAN {
        return Err(ToolError::new(format!(
            "the plan is {} bytes and the limit is {MAX_PLAN}; a plan this long cannot be \
             reviewed before it is approved, so shorten it to the decisions that matter",
            trimmed.len()
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag(on: bool) -> PlanFlag {
        Arc::new(AtomicBool::new(on))
    }

    fn ws() -> Workspace {
        Workspace::new(std::env::temp_dir()).unwrap()
    }

    #[test]
    fn the_prompt_separates_itself_from_whatever_it_is_appended_to() {
        // It is pushed onto the end of the base prompt. Without a leading
        // blank line it runs straight into the previous sentence, which an
        // escaped newline silently did once.
        assert!(
            PLAN_MODE_PROMPT.starts_with("\n\n"),
            "must start with a blank line, starts with {:?}",
            &PLAN_MODE_PROMPT[..8.min(PLAN_MODE_PROMPT.len())]
        );
        assert!(PLAN_MODE_PROMPT.contains("PLAN MODE IS ON."));
    }

    #[test]
    fn approving_a_plan_turns_the_mode_off() {
        let f = flag(true);
        let tool = ExitPlanMode::new(f.clone());
        let out = tool
            .run(
                &ws(),
                &json!({"plan": "Rename the field, then run the tests."}),
            )
            .unwrap();
        assert!(!f.load(Ordering::SeqCst), "the mode must end on approval");
        assert!(out.contains("Rename the field"), "the plan is echoed back");
    }

    #[test]
    fn the_plan_is_shown_verbatim_in_the_prompt() {
        // The user approves what they read. Any paraphrase here would mean
        // approving something other than what runs.
        let plan = "1. Edit `src/a.rs`\n2. Run `cargo test`";
        let req = ExitPlanMode::new(flag(true))
            .permission_request(&ws(), &json!({ "plan": plan }))
            .unwrap();
        assert_eq!(req.detail.as_deref(), Some(plan));
    }

    #[test]
    fn leaving_plan_mode_is_never_auto_approved() {
        let tool = ExitPlanMode::new(flag(true));
        assert!(
            !tool.risk().is_auto_approved(),
            "approving a plan is the moment writes become possible"
        );
    }

    #[test]
    fn the_saved_rule_subject_does_not_carry_the_plan() {
        // "Always allow" on this tool must not become "always leave plan
        // mode for this exact wording".
        let a = ExitPlanMode::new(flag(true))
            .permission_request(&ws(), &json!({"plan": "first plan"}))
            .unwrap();
        let b = ExitPlanMode::new(flag(true))
            .permission_request(&ws(), &json!({"plan": "a completely different plan"}))
            .unwrap();
        assert_eq!(a.subject, b.subject);
    }

    #[test]
    fn an_empty_or_missing_plan_is_refused_before_the_user_is_asked() {
        let tool = ExitPlanMode::new(flag(true));
        for args in [json!({}), json!({"plan": ""}), json!({"plan": "   \n "})] {
            assert!(tool.permission_request(&ws(), &args).is_err(), "{args}");
        }
    }

    #[test]
    fn a_plan_too_long_to_review_is_refused() {
        let tool = ExitPlanMode::new(flag(true));
        let huge = json!({ "plan": "x".repeat(MAX_PLAN + 1) });
        let err = tool.permission_request(&ws(), &huge).unwrap_err();
        assert!(format!("{err}").contains("reviewed"), "{err}");
    }

    #[test]
    fn a_refused_plan_leaves_the_mode_on() {
        // `run` is never reached when the user denies, so the flag must still
        // be set. This pins the agent's contract, not just this tool's.
        let f = flag(true);
        let tool = ExitPlanMode::new(f.clone());
        let _ = tool.permission_request(&ws(), &json!({"plan": "do a thing"}));
        assert!(f.load(Ordering::SeqCst));
    }
}
