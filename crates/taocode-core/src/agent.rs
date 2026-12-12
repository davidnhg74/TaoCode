//! The agent loop: ask the model, run what it asks for, repeat.
//!
//! # Structure
//!
//! One iteration is: send the conversation, receive text and/or tool calls,
//! check permission for each call, run it, append the results, go again.
//! The loop ends when the model stops asking for tools, or when a stop
//! condition fires.
//!
//! # Why there is a [`Completer`] trait
//!
//! So the loop can be tested without a network or an API key. The loop is the
//! most consequential code in this crate — it decides what runs on a user's
//! machine and how much they are charged — and "we tested it by hand against
//! the live API" is not a standard it should be held to. [`ScriptedCompleter`]
//! lets a test specify exactly what the model replies, including the
//! misbehaviour that matters: malformed arguments, invented tool names,
//! repeating a call forever.
//!
//! # Stop conditions, and why each exists
//!
//! * **No tool calls** — the normal finish.
//! * **Spend cap** — Chutes bills per token and the loop spends money on its
//!   own initiative.
//! * **Turn limit** — a loop without a ceiling is a hang. This fires even
//!   when the cap is disabled, because an unpriced infinite loop is still an
//!   infinite loop.
//! * **Repeat detection** — the likeliest real failure mode is a model
//!   calling the same tool with the same arguments forever, each round
//!   costing money and achieving nothing.
//! * **Denial** — a refused tool call is reported to the model, which may
//!   adapt; but a model that keeps asking for refused things is stopped.

use std::future::Future;
use std::pin::Pin;

use crate::cost::{CostTracker, TurnCost};
use crate::errors::{Error, Result};
use crate::http::Completion;
use crate::models::Price;
use crate::permission::{Decision, Grant, PermissionPolicy, PermissionRequest, Risk};
use crate::tools::ToolRegistry;
use crate::wire::{ChatRequest, Message, Role, ToolCall};
use crate::workspace::Workspace;

/// Default ceiling on loop iterations for one user request.
///
/// The Phase 0 gate finished real tasks in 6–7 turns, so this is generous.
/// It is not a tuning knob for capability; it is the hang guard.
pub const DEFAULT_MAX_TURNS: u32 = 50;

/// How many times the same tool call may repeat before the loop gives up.
const REPEAT_LIMIT: usize = 3;

/// Anything that can answer a chat request. Implemented by
/// [`crate::ChutesClient`]; faked in tests.
pub trait Completer: Send + Sync {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>>;

    /// Same, but reporting increments over `tx` as they arrive.
    ///
    /// A channel rather than a callback because the callback would have to be
    /// `Send` to live inside the returned future, and the frontend's event sink
    /// is not — it writes to a terminal or a UI. The channel moves the
    /// `Send` boundary to where it is cheap.
    ///
    /// The default implementation ignores `tx` and delegates to
    /// [`complete`](Completer::complete), so a test fake need not implement
    /// streaming to be useful.
    fn complete_stream<'a>(
        &'a self,
        req: &'a ChatRequest,
        tx: tokio::sync::mpsc::UnboundedSender<crate::client::StreamEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        drop(tx);
        self.complete(req)
    }
}

impl Completer for crate::ChutesClient {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move { self.chat(req).await })
    }

    fn complete_stream<'a>(
        &'a self,
        req: &'a ChatRequest,
        tx: tokio::sync::mpsc::UnboundedSender<crate::client::StreamEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async move {
            // A send failure means the receiver stopped caring; the request
            // should still finish, because it is already being billed.
            self.chat_stream(req, |e| {
                let _ = tx.send(e);
            })
            .await
        })
    }
}

/// Decides permission prompts. Implemented by each frontend.
pub trait Approver: Send {
    fn ask(&mut self, request: &PermissionRequest) -> Decision;
}

/// Approves everything without asking. For tests and `--dangerously-*` modes
/// only; named so that no call site reads as routine.
pub struct ApproveAllDangerously;

impl Approver for ApproveAllDangerously {
    fn ask(&mut self, _r: &PermissionRequest) -> Decision {
        Decision::Allow
    }
}

/// Refuses everything. Useful for a dry run.
pub struct DenyAll;

impl Approver for DenyAll {
    fn ask(&mut self, _r: &PermissionRequest) -> Decision {
        Decision::Deny
    }
}

/// Something the frontend should show the user.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    TurnStarted {
        turn: u32,
    },
    /// Chain-of-thought, separate from the answer so a UI can fold it away.
    ReasoningDelta(String),
    /// Assistant prose.
    Text(String),
    ToolStarted {
        id: String,
        name: String,
        summary: String,
    },
    /// Permission was granted without asking, and why.
    ToolAutoApproved {
        name: String,
        reason: String,
    },
    ToolDenied {
        name: String,
        summary: String,
    },
    /// `is_error` distinguishes "the tool reported a problem the model can fix"
    /// from a successful result.
    ToolFinished {
        id: String,
        name: String,
        output: String,
        is_error: bool,
    },
    CostUpdate {
        turn_usd: f64,
        session_usd: f64,
        cache_hit_rate: f64,
    },
    Finished {
        reason: StopReason,
    },
}

/// Why the loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The model answered without requesting tools. The normal case.
    Completed,
    /// Session spend ceiling reached.
    SpendCap,
    /// Iteration ceiling reached.
    TurnLimit,
    /// The model repeated an identical call too many times.
    RepeatedItself,
    /// The user refused, and the model had nothing else to try.
    Denied,
}

/// What one `run` produced.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub reason: StopReason,
    /// The assistant's final prose.
    pub text: String,
    pub turns: u32,
    pub cost_usd: f64,
    /// What the turn actually did, recorded by the tool layer.
    pub effects: Effects,
}

/// What a turn changed, as the tools report it rather than as the model
/// describes it.
///
/// This exists because of a real session: a model produced 1,996 lines of
/// prose claiming to have built "production packages" and to be continuing
/// work, having written two small files and stopped. Prose is the model's
/// account of itself and cannot be checked against itself. These are recorded
/// where the work happens, so a frontend can show the user what was actually
/// done next to what they were told.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Effects {
    /// Paths of files written or edited, in the order first touched, without
    /// repeats. A file edited five times is one changed file, not five.
    pub files: Vec<String>,
    /// Shell commands that ran, in order. Repeats are kept: running the same
    /// command twice is a fact about the turn.
    pub commands: Vec<String>,
}

impl Effects {
    fn record(&mut self, risk: Risk, subject: &str) {
        match risk {
            // Reads are not effects. Saying "read 40 files" buries the one
            // line that matters, which is what changed.
            Risk::Read => {}
            Risk::Write => {
                if !self.files.iter().any(|f| f == subject) {
                    self.files.push(subject.to_string());
                }
            }
            Risk::Execute => self.commands.push(subject.to_string()),
        }
    }

    /// Whether the turn changed anything at all.
    ///
    /// The case worth naming: a long reply that touched nothing. That is the
    /// shape of a model describing work instead of doing it.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.commands.is_empty()
    }
}

/// The agent.
pub struct Agent<C: Completer> {
    completer: C,
    registry: ToolRegistry,
    workspace: Workspace,
    policy: PermissionPolicy,
    cost: CostTracker,
    model: String,
    price: Price,
    messages: Vec<Message>,
    max_turns: u32,
    max_tokens: Option<u32>,
    effects: Effects,
}

impl<C: Completer> Agent<C> {
    pub fn new(completer: C, workspace: Workspace, model: impl Into<String>, price: Price) -> Self {
        Self {
            completer,
            registry: ToolRegistry::builtin(),
            workspace,
            policy: PermissionPolicy::default(),
            cost: CostTracker::default(),
            model: model.into(),
            price,
            messages: Vec::new(),
            max_turns: DEFAULT_MAX_TURNS,
            max_tokens: Some(8192),
            effects: Effects::default(),
        }
    }

    pub fn with_system_prompt(mut self, prompt: impl Into<String>) -> Self {
        self.messages.insert(0, Message::system(prompt));
        self
    }

    /// Restores a previously saved conversation.
    ///
    /// Any system message in `history` is dropped: the current one, built from
    /// the current `TAO.md` and this build's base rules, is already in place
    /// and must not be replaced by a stored copy. Call this **after**
    /// [`with_system_prompt`](Agent::with_system_prompt), which inserts at
    /// index 0.
    pub fn with_history(mut self, history: Vec<Message>) -> Self {
        self.messages
            .extend(history.into_iter().filter(|m| m.role != Role::System));
        self
    }

    pub fn with_policy(mut self, policy: PermissionPolicy) -> Self {
        self.policy = policy;
        self
    }

    pub fn with_cost_tracker(mut self, cost: CostTracker) -> Self {
        self.cost = cost;
        self
    }

    pub fn with_registry(mut self, registry: ToolRegistry) -> Self {
        self.registry = registry;
        self
    }

    pub fn with_max_turns(mut self, max_turns: u32) -> Self {
        self.max_turns = max_turns.max(1);
        self
    }

    pub fn cost(&self) -> &CostTracker {
        &self.cost
    }

    pub fn policy(&self) -> &PermissionPolicy {
        &self.policy
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Handle one user request, looping until a stop condition.
    pub async fn run(
        &mut self,
        user_input: &str,
        approver: &mut dyn Approver,
        on_event: &mut dyn FnMut(AgentEvent),
    ) -> Result<Outcome> {
        self.messages.push(Message::user(user_input));

        let mut turns = 0u32;
        let mut last_text = String::new();
        let mut recent: Vec<(String, String)> = Vec::new();
        let mut consecutive_denials = 0usize;

        let reason = loop {
            // Checked before spending, so the cap cannot be blown through by
            // one more request after it is already reached.
            if self.cost.over_cap() {
                break StopReason::SpendCap;
            }
            if turns >= self.max_turns {
                break StopReason::TurnLimit;
            }

            turns += 1;
            on_event(AgentEvent::TurnStarted { turn: turns });

            let req = ChatRequest {
                model: self.model.clone(),
                messages: self.messages.clone(),
                tools: self.registry.specs(),
                tool_choice: Some("auto"),
                max_tokens: self.max_tokens,
                temperature: Some(0.0),
                stream: false,
            };

            // Stream the reply, forwarding increments as they arrive so a
            // frontend can show text while the model is still producing it.
            // `join!` rather than `spawn` because `on_event` is not `Send`:
            // it writes to a terminal or a UI, and should not have to be.
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let request = self.completer.complete_stream(&req, tx);
            let mut streamed_any_text = false;
            let drain = async {
                while let Some(event) = rx.recv().await {
                    match event {
                        crate::client::StreamEvent::TextDelta(t) => {
                            streamed_any_text = true;
                            on_event(AgentEvent::Text(t));
                        }
                        crate::client::StreamEvent::ReasoningDelta(r) => {
                            on_event(AgentEvent::ReasoningDelta(r));
                        }
                        _ => {}
                    }
                }
            };
            let (result, ()) = tokio::join!(request, drain);
            let completion = result?;

            let turn_cost = self.cost.record(&completion.usage, &self.price);
            self.emit_cost(on_event, turn_cost);

            // A non-streaming completer (a test fake, or a server that did not
            // stream) produced no deltas, so emit the whole thing once. Guarded
            // so a streamed reply is not shown twice.
            if !streamed_any_text {
                if !completion.reasoning.is_empty() {
                    on_event(AgentEvent::ReasoningDelta(completion.reasoning.clone()));
                }
                if !completion.text.is_empty() {
                    on_event(AgentEvent::Text(completion.text.clone()));
                }
            }
            if !completion.text.is_empty() {
                last_text = completion.text.clone();
            }

            if completion.tool_calls.is_empty() {
                self.messages
                    .push(Message::assistant(Some(completion.text), Vec::new()));
                break StopReason::Completed;
            }

            // Record the assistant turn before the results, or the history is
            // invalid: every tool message must answer a call already present.
            self.messages.push(Message::assistant(
                Some(completion.text.clone()).filter(|t| !t.is_empty()),
                completion.tool_calls.clone(),
            ));

            let mut all_denied = true;
            let mut repeated = false;

            for call in &completion.tool_calls {
                let sig = (call.function.name.clone(), call.function.arguments.clone());
                recent.push(sig.clone());
                if recent.iter().filter(|s| **s == sig).count() > REPEAT_LIMIT {
                    repeated = true;
                }

                let (output, is_error, denied) = self.dispatch(call, approver, on_event);
                if !denied {
                    all_denied = false;
                }
                on_event(AgentEvent::ToolFinished {
                    id: call.id.clone(),
                    name: call.function.name.clone(),
                    output: output.clone(),
                    is_error,
                });
                self.messages.push(Message::tool_result(&call.id, output));
            }

            if repeated {
                break StopReason::RepeatedItself;
            }
            if all_denied {
                consecutive_denials += 1;
                // One refusal is a signal the model should adapt to; a second
                // round where everything is refused means it is not adapting.
                if consecutive_denials >= 2 {
                    break StopReason::Denied;
                }
            } else {
                consecutive_denials = 0;
            }
        };

        on_event(AgentEvent::Finished { reason });
        Ok(Outcome {
            reason,
            text: last_text,
            turns,
            cost_usd: self.cost.spent_usd(),
            effects: std::mem::take(&mut self.effects),
        })
    }

    /// Permission-check and run one tool call.
    ///
    /// Returns the text to show the model, whether it was an error, and
    /// whether it was refused.
    fn dispatch(
        &mut self,
        call: &ToolCall,
        approver: &mut dyn Approver,
        on_event: &mut dyn FnMut(AgentEvent),
    ) -> (String, bool, bool) {
        let name = call.function.name.clone();

        let args = match self.registry.parse_args(&name, &call.function.arguments) {
            Ok(v) => v,
            Err(e) => return (format!("ERROR: {e}"), true, false),
        };

        let Some(tool) = self.registry.get(&name) else {
            return (
                format!(
                    "ERROR: no tool named {name:?}. Available tools: {}",
                    self.registry.names().join(", ")
                ),
                true,
                false,
            );
        };

        // Built before asking, so a call that cannot possibly work is reported
        // to the model instead of being put in front of a user to approve.
        let request = match tool.permission_request(&self.workspace, &args) {
            Ok(r) => r,
            Err(e) => return (format!("ERROR: {e}"), true, false),
        };

        on_event(AgentEvent::ToolStarted {
            id: call.id.clone(),
            name: name.clone(),
            summary: request.summary.clone(),
        });

        match self.policy.evaluate(request.clone()) {
            Grant::AutoApproved => {
                on_event(AgentEvent::ToolAutoApproved {
                    name: name.clone(),
                    reason: "read-only".into(),
                });
            }
            Grant::Rule(pattern) => {
                on_event(AgentEvent::ToolAutoApproved {
                    name: name.clone(),
                    reason: format!("allowed by saved rule {pattern:?}"),
                });
            }
            Grant::Bypassed => {
                on_event(AgentEvent::ToolAutoApproved {
                    name: name.clone(),
                    reason: "permission prompts bypassed for this session".into(),
                });
            }
            Grant::RefusedPlanMode => {
                on_event(AgentEvent::ToolDenied {
                    name: name.clone(),
                    summary: format!("{} (plan mode)", request.summary),
                });
                // Worded so the model's next move is to finish planning, not
                // to try a different tool that changes the same thing.
                return (
                    format!(
                        "REFUSED: plan mode is on, so nothing may change yet. You tried to {}. Keep reading and investigating, then call `{}` with your plan and wait for the user to approve it. Do not attempt any other change until then.",
                        request.summary,
                        crate::permission::EXIT_PLAN_TOOL,
                    ),
                    true,
                    false,
                );
            }
            Grant::MustAsk(req) => {
                let decision = approver.ask(&req);
                self.policy.record(&req, decision);
                if decision == Decision::Deny {
                    on_event(AgentEvent::ToolDenied {
                        name: name.clone(),
                        summary: req.summary.clone(),
                    });
                    return (
                        format!(
                            "DENIED: the user refused permission to {}. Do not retry this; \
                             either take a different approach or explain what you need and why.",
                            req.summary
                        ),
                        true,
                        true,
                    );
                }
            }
        }

        match self.registry.run(&name, &self.workspace, &args) {
            Ok(out) => {
                // Recorded only on success, and only here. A tool that failed
                // or was refused changed nothing, and a summary that counted
                // attempts would be as unreliable as the prose it exists to
                // check.
                self.effects.record(request.risk, &request.subject);
                (out, false, false)
            }
            Err(e) => (format!("ERROR: {e}"), true, false),
        }
    }

    fn emit_cost(&self, on_event: &mut dyn FnMut(AgentEvent), turn: TurnCost) {
        on_event(AgentEvent::CostUpdate {
            turn_usd: turn.total_usd(),
            session_usd: self.cost.spent_usd(),
            cache_hit_rate: self.cost.cache_hit_rate(),
        });
    }
}

/// A [`Completer`] that replays a fixed script. Tests only.
///
/// Exists so the loop's behaviour under model misbehaviour — bad JSON,
/// invented tools, endless repetition — is covered without a network.
pub struct ScriptedCompleter {
    replies: std::sync::Mutex<std::collections::VecDeque<Completion>>,
    /// Returned once the script runs out, so a loop bug shows up as a failing
    /// assertion rather than a panic.
    fallback: Completion,
}

impl ScriptedCompleter {
    pub fn new(replies: Vec<Completion>) -> Self {
        Self {
            replies: std::sync::Mutex::new(replies.into()),
            fallback: Completion {
                text: "script exhausted".into(),
                reasoning: String::new(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                finish_reason: None,
            },
        }
    }
}

impl Completer for ScriptedCompleter {
    fn complete<'a>(
        &'a self,
        _req: &'a ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        let next = self
            .replies
            .lock()
            .expect("script mutex")
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone());
        Box::pin(async move { Ok(next) })
    }
}

/// Build a [`Completion`] for a test script.
pub fn scripted(
    text: &str,
    calls: &[(&str, &str)],
    prompt: u64,
    completion_toks: u64,
) -> Completion {
    Completion {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| ToolCall {
                id: format!("call_{i}"),
                r#type: "function".into(),
                function: crate::wire::FunctionCall {
                    name: (*name).to_string(),
                    arguments: (*args).to_string(),
                },
            })
            .collect(),
        usage: crate::wire::Usage {
            prompt_tokens: prompt,
            completion_tokens: completion_toks,
            total_tokens: prompt + completion_toks,
            prompt_tokens_details: Default::default(),
        },
        finish_reason: None,
    }
}

/// A [`Completer`] that always errors, to check the loop propagates failures.
pub struct FailingCompleter;

impl Completer for FailingCompleter {
    fn complete<'a>(
        &'a self,
        _req: &'a ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        Box::pin(async {
            Err(Error::Api {
                status: 503,
                body: "upstream down".into(),
            })
        })
    }
}

#[cfg(test)]
mod plan_refusal_message_tests {
    /// The refusal text is read by a model, so stray runs of whitespace are a
    /// real defect, not cosmetics. `cargo fmt` once collapsed this string's
    /// line continuations and left twenty-odd spaces mid-sentence; this
    /// catches that happening again.
    #[test]
    fn the_refusal_text_has_no_runs_of_whitespace() {
        let src = include_str!("agent.rs");
        let line = src
            .lines()
            .find(|l| l.contains("REFUSED: plan mode is on"))
            .expect("the refusal message should exist");
        let body = line.trim_start();
        assert!(
            !body.contains("  "),
            "double space in the refusal message: {body}"
        );
    }
}

#[cfg(test)]
mod effects_tests {
    use super::*;

    #[test]
    fn reads_are_not_effects() {
        // A turn that read forty files and changed nothing changed nothing.
        // Counting reads here would bury the only line that matters.
        let mut e = Effects::default();
        e.record(Risk::Read, "src/main.rs");
        e.record(Risk::Read, "src/lib.rs");
        assert!(e.is_empty());
    }

    #[test]
    fn a_file_edited_repeatedly_is_one_changed_file() {
        let mut e = Effects::default();
        e.record(Risk::Write, "src/a.rs");
        e.record(Risk::Write, "src/b.rs");
        e.record(Risk::Write, "src/a.rs");
        assert_eq!(e.files, vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn a_command_run_twice_is_recorded_twice() {
        // Unlike a file, running the same command again is a fact about what
        // happened, not a duplicate.
        let mut e = Effects::default();
        e.record(Risk::Execute, "cargo test");
        e.record(Risk::Execute, "cargo test");
        assert_eq!(e.commands.len(), 2);
    }

    #[test]
    fn files_keep_the_order_they_were_first_touched() {
        let mut e = Effects::default();
        for f in ["z.rs", "a.rs", "m.rs", "a.rs"] {
            e.record(Risk::Write, f);
        }
        assert_eq!(e.files, vec!["z.rs", "a.rs", "m.rs"]);
    }

    #[test]
    fn a_turn_that_only_ran_a_command_is_not_empty() {
        let mut e = Effects::default();
        e.record(Risk::Execute, "ls");
        assert!(!e.is_empty());
    }
}
