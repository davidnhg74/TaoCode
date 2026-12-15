//! Running a turn: the agent on its own thread, bridged to the webview.
//!
//! ## Threading
//!
//! The agent loop is driven on a **dedicated OS thread with its own
//! current-thread Tokio runtime**, not on Tauri's async runtime. That is not
//! incidental:
//!
//! * `Approver::ask` is synchronous, and in a GUI the answer arrives from a
//!   different thread much later. So `ask` blocks. Blocking a shared executor
//!   worker would be a bug; blocking a thread that exists only for this turn
//!   is exactly what it is for.
//! * The core's tool dispatch is likewise synchronous — `bash` can sit for
//!   two minutes. On a shared runtime that stalls a worker.
//!
//! One thread per turn, and only one turn at a time (`AppState::try_start`).
//!
//! ## The conversation lives between calls
//!
//! The [`Session`] holds the `Agent`, so history, saved permission rules and
//! the running cost total survive from one message to the next. A fresh agent
//! per message would mean an agent with no memory of what it just did, and a
//! spend cap that reset every time the user pressed Enter — which would make
//! the cap worthless as a ceiling.
//!
//! The session is **taken out** of its mutex for the duration of a turn rather
//! than held under lock, so no lock is held across an await point.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use taocode_core::agent::{Agent, Approver, Completer};
use taocode_core::config::{self, Settings};
use taocode_core::cost::CostTracker;
use taocode_core::errors::{Error, Result};
use taocode_core::http::{ChutesClient, Completion};
use taocode_core::permission::{Decision, PermissionPolicy, PermissionRequest};
use taocode_core::session::{self, SessionRecord};
use taocode_core::wire::ChatRequest;
use taocode_core::workspace::Workspace;
use tauri::ipc::Channel;

use crate::dto::GuiEvent;
use crate::state::{AppState, PERMISSION_TIMEOUT, Pending};

/// Asks the webview, and waits.
///
/// Every path that is not an explicit allow ends in [`Decision::Deny`]:
/// a closed window, a dead frontend, a timeout, a cancelled turn. This mirrors
/// the CLI, where anything but `y` refuses, and it is the single most important
/// property of this type.
struct GuiApprover {
    channel: Channel<GuiEvent>,
    pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
}

/// The rule, separated from the plumbing so it can be tested without an IPC
/// channel: **only an explicit allow allows.**
///
/// Every other state — a cancelled turn, a window that has gone away, a prompt
/// nobody answered before it expired — is a denial. This is the GUI's single
/// most important behaviour, so it is a pure function with a test per branch
/// rather than four early returns inside a method that needs a live webview to
/// exercise.
fn resolve_decision(cancelled: bool, delivered: bool, answer: Option<Decision>) -> Decision {
    if cancelled || !delivered {
        return Decision::Deny;
    }
    answer.unwrap_or(Decision::Deny)
}

impl Approver for GuiApprover {
    fn ask(&mut self, request: &PermissionRequest) -> Decision {
        // Checked before registering, so a cancelled turn raises no dialogs.
        if self.cancel.load(Ordering::SeqCst) {
            return resolve_decision(true, false, None);
        }

        let (id, rx) = self.pending.register();

        if self
            .channel
            .send(GuiEvent::permission(id, request))
            .is_err()
        {
            // The window is gone. There is nobody to ask, so the answer is no.
            self.pending.forget(id);
            return resolve_decision(false, false, None);
        }

        // Ok(_) is an answered prompt. Err is a timeout, or `deny_all` having
        // dropped the sender when the turn was cancelled.
        let answer = rx.recv_timeout(PERMISSION_TIMEOUT).ok();
        if answer.is_none() {
            self.pending.forget(id);
        }
        resolve_decision(false, true, answer)
    }
}

/// Wraps the HTTP client so a cancelled turn stops at the next request
/// boundary instead of running to its turn limit.
///
/// This is honest about its granularity: it cannot abort a request already in
/// flight. Cancelling during a long generation waits for that generation to
/// finish — and the user is billed for it, because the tokens were produced.
/// The alternative, dropping the future mid-stream, would discard a response
/// that has already been paid for.
#[derive(Clone)]
struct Cancellable<C: Completer + Clone> {
    inner: C,
    cancel: Arc<AtomicBool>,
}

impl<C: Completer + Clone> Completer for Cancellable<C> {
    fn complete<'a>(
        &'a self,
        req: &'a ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        if self.cancel.load(Ordering::SeqCst) {
            return Box::pin(async { Err(Error::Cancelled) });
        }
        self.inner.complete(req)
    }

    fn complete_stream<'a>(
        &'a self,
        req: &'a ChatRequest,
        tx: tokio::sync::mpsc::UnboundedSender<taocode_core::client::StreamEvent>,
    ) -> Pin<Box<dyn Future<Output = Result<Completion>> + Send + 'a>> {
        if self.cancel.load(Ordering::SeqCst) {
            return Box::pin(async { Err(Error::Cancelled) });
        }
        self.inner.complete_stream(req, tx)
    }
}

/// One conversation against one project with one model.
pub struct Session {
    agent: Agent<Cancellable<ChutesClient>>,
    /// Held so the server processes are stopped when the session is dropped.
    /// A session reset must not leave orphaned subprocesses behind.
    #[allow(dead_code)]
    mcp: taocode_core::McpHub,
    /// What to tell the user about servers that did not start.
    pub mcp_notes: Vec<String>,
    /// What the session was built for. A change to either means the session is
    /// stale and a new one is needed: a different model has different prices,
    /// and a different project has different files and different rules.
    pub model: String,
    pub workspace: PathBuf,
    /// What the session was built with. Turning the bypass on or off has to
    /// rebuild, because the policy is fixed when the agent is constructed.
    pub bypass: bool,
    /// Whether the system prompt this session was built with carries the plan
    /// mode instructions. The flag itself can change mid-turn; this records
    /// what the prompt says, so the two can be compared.
    built_planning: bool,
    pub plan: taocode_core::PlanFlag,
    /// The on-disk record, written after every exchange.
    pub record: SessionRecord,
    /// Spend carried in from earlier runs of a resumed conversation.
    ///
    /// The cap is per run, so this is not given to the tracker — a resumed
    /// task would start over budget. It is added back when the total is
    /// written out, so the saved figure is the real lifetime cost.
    carried_usd: f64,
}

impl Session {
    /// Builds a session: resolves the key, fetches live prices, loads the
    /// project's settings and instructions.
    ///
    /// Prices come from the API rather than a table in this repo, so a price
    /// change upstream cannot silently make the cost meter wrong.
    pub async fn build(
        root: &Path,
        model_override: Option<&str>,
        cancel: Arc<AtomicBool>,
        bypass: bool,
        plan: taocode_core::PlanFlag,
        resume: Option<SessionRecord>,
    ) -> Result<Self> {
        let key = taocode_core::secrets::resolve_with_notice(|| {
            eprintln!("waiting for the macOS keychain: a permission dialog is probably open");
        })?;
        let settings = Settings::load(root)?;
        let base_url = settings
            .base_url
            .clone()
            .unwrap_or_else(|| taocode_core::client::DEFAULT_BASE_URL.to_string());

        let client = ChutesClient::new(&base_url, key.expose())?.with_key_source(key.source);
        let catalog = client.catalog().await?;

        let requested = model_override
            .map(str::to_string)
            .or_else(|| settings.model.clone());
        let info = catalog.resolve(requested.as_deref())?;
        let model = info.id.clone();
        let price = info.price;

        let workspace = Workspace::new(root).map_err(|e| Error::Malformed(e.0))?;
        let instructions = config::find_instructions(root);
        let planning = plan.load(Ordering::SeqCst);
        let mut prompt = config::system_prompt(config::BASE_SYSTEM_PROMPT, instructions.as_ref());
        // Appended last so it outranks anything a project's TAO.md says. A
        // project cannot instruct its way out of the mode the user chose.
        if planning {
            prompt.push_str(taocode_core::PLAN_MODE_PROMPT);
        }

        let completer = Cancellable {
            inner: client,
            cancel,
        };

        // Subagents keep their own tracker, so their spend is reported into
        // this shared counter and counted against the same ceiling. Without
        // it the cap would stop applying the moment a subagent was used.
        let shared_spend: taocode_core::cost::SharedSpend =
            std::sync::Arc::new(std::sync::Mutex::new(0.0));

        let mut registry = taocode_core::ToolRegistry::builtin();
        registry.add(Box::new(taocode_core::tools::task::Task::new(
            completer.clone(),
            model.clone(),
            price,
            std::sync::Arc::clone(&shared_spend),
        )));

        // A server defined by the project is not started until the user has
        // approved its exact command line. Approval is not offered here: being
        // asked to authorise a subprocess mid-task is pressure to say yes.
        let mut mcp = taocode_core::McpHub::connect(root)?;
        for tool in mcp.take_tools() {
            registry.add(tool);
        }
        let mcp_notes = mcp
            .reports
            .iter()
            .filter_map(|r| match &r.status {
                taocode_core::mcp::ServerStatus::NeedsApproval => Some(format!(
                    "The MCP server \"{}\" is defined by this project and has not been \
                     approved, so it was not started. It would run: {}. Approve it with \
                     `tao mcp approve {}` in a terminal.",
                    r.name, r.command, r.name
                )),
                taocode_core::mcp::ServerStatus::Failed(e) => Some(format!(
                    "The MCP server \"{}\" failed to start: {e}",
                    r.name
                )),
                _ => None,
            })
            .collect();

        // The one tool that ends plan mode. Always offered, because the model
        // is told about the mode in the prompt and a tool that appears and
        // disappears between turns reads as a bug to it.
        registry.add(Box::new(taocode_core::ExitPlanMode::new(
            std::sync::Arc::clone(&plan),
        )));

        let mut policy =
            PermissionPolicy::new(settings.permissions.clone()).with_plan_flag(plan.clone());
        if bypass {
            policy.dangerously_bypass_all();
        }

        let mut agent = Agent::new(completer, workspace, model.clone(), price)
            .with_system_prompt(prompt)
            .with_policy(policy)
            .with_registry(registry)
            .with_cost_tracker(
                CostTracker::with_cap(settings.spend_cap_usd)
                    .with_external(std::sync::Arc::clone(&shared_spend)),
            );
        if let Some(n) = settings.max_turns {
            agent = agent.with_max_turns(n);
        }

        // History goes on after the system prompt, which `with_history`
        // requires. The stored conversation never includes a system message:
        // it is rebuilt from the project's current TAO.md, so a project whose
        // instructions changed does not keep running under the old ones.
        let (record, carried_usd) = match resume {
            Some(r) => {
                agent = agent.with_history(r.messages.clone());
                let carried = r.cost_usd;
                (r, carried)
            }
            None => (SessionRecord::new(&model), 0.0),
        };

        Ok(Self {
            agent,
            mcp,
            mcp_notes,
            model,
            workspace: root.to_path_buf(),
            bypass,
            built_planning: planning,
            plan,
            record,
            carried_usd,
        })
    }

    /// True when this session cannot serve a request for this project/model.
    pub fn is_stale(&self, root: &Path, model: Option<&str>, bypass: bool) -> bool {
        if self.workspace != root {
            return true;
        }
        if self.bypass != bypass {
            return true;
        }
        // The flag is shared and changes live, which the permission policy
        // honours immediately. The *prompt* cannot change in place, so a
        // session whose prompt no longer matches the mode is rebuilt before
        // the next message — otherwise an agent that just left plan mode would
        // keep reading "PLAN MODE IS ON" for the rest of the conversation.
        if self.built_planning != self.plan.load(Ordering::SeqCst) {
            return true;
        }
        match model {
            // A partial id like "glm" is a match if the resolved id contains
            // it; rebuilding on every keystroke-shaped difference would throw
            // away the conversation for nothing.
            Some(m) => !self.model.eq_ignore_ascii_case(m) && !self.model.contains(m),
            None => false,
        }
    }

    pub fn cost_usd(&self) -> f64 {
        self.carried_usd + self.agent.cost().spent_usd()
    }

    /// Writes the conversation to `.tao/sessions/`.
    ///
    /// Called after every exchange, including one that failed on the network
    /// or stopped on the spend cap — which is exactly when losing the
    /// conversation hurts most. A save failure is returned rather than
    /// swallowed, but it never fails the turn: the reply is already on screen
    /// and throwing it away because a file would not write helps nobody.
    pub fn persist(&mut self) -> Result<()> {
        session::ensure_dir(&self.workspace)?;
        self.record.update(self.agent.messages(), self.cost_usd());
        self.record.save(&self.workspace)?;
        session::prune(&self.workspace, session::KEEP_SESSIONS)
    }

    pub fn saved_rules(&self) -> usize {
        let rules = self.agent.policy().rules();
        ["bash", "edit_file", "write_file"]
            .iter()
            .map(|t| rules.for_tool(t).len())
            .sum()
    }
}

/// Runs one turn to completion, reporting over `channel`.
///
/// Returns the session so the caller can put it back; it is returned even on
/// failure, because a failed request does not invalidate the conversation.
pub async fn run_turn(
    mut session: Session,
    prompt: String,
    channel: Channel<GuiEvent>,
    state_pending: Arc<Pending>,
    cancel: Arc<AtomicBool>,
) -> (Session, Option<String>) {
    let mut approver = GuiApprover {
        channel: channel.clone(),
        pending: state_pending,
        cancel: cancel.clone(),
    };

    let emit = &mut |e: taocode_core::agent::AgentEvent| {
        if let Some(ev) = GuiEvent::from_agent(e) {
            // A send failure means the window went away. Nothing useful to do:
            // the turn continues and will stop at the next permission prompt,
            // which denies when the channel is dead.
            let _ = channel.send(ev);
        }
    };

    let result = session.agent.run(&prompt, &mut approver, emit).await;

    // Saved before the result is examined, so a turn that failed or was
    // cancelled is still on disk.
    if let Err(e) = session.persist() {
        let _ = channel.send(GuiEvent::notice(format!(
            "The conversation could not be saved: {e}"
        )));
    }

    match result {
        Ok(outcome) => {
            let _ = channel.send(GuiEvent::finished(&outcome));
            (session, None)
        }
        Err(Error::Cancelled) => {
            let _ = channel.send(GuiEvent::Failed {
                message: "Stopped at your request.".to_string(),
            });
            (session, None)
        }
        Err(e) => {
            let message = e.to_string();
            let _ = channel.send(GuiEvent::Failed {
                message: message.clone(),
            });
            (session, Some(message))
        }
    }
}

/// Spawns the turn on its own thread. See the module docs for why.
pub fn spawn_turn(
    state: Arc<AppState>,
    session_slot: Arc<std::sync::Mutex<Option<Session>>>,
    session: Session,
    prompt: String,
    channel: Channel<GuiEvent>,
) {
    let pending = state.pending.clone();
    let cancel = state.cancel.clone();
    std::thread::Builder::new()
        .name("taocode-agent".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = channel.send(GuiEvent::Failed {
                        message: format!("cannot start the agent runtime: {e}"),
                    });
                    state.finish();
                    return;
                }
            };
            let (session, _err) = rt.block_on(run_turn(session, prompt, channel, pending, cancel));
            // Put the conversation back before releasing the run lock, so the
            // next message cannot find an empty slot and start a fresh one.
            *session_slot.lock().expect("session lock poisoned") = Some(session);
            state.finish();
        })
        .expect("cannot spawn the agent thread");
}

#[cfg(test)]
mod tests {
    use super::*;
    use taocode_core::models::Price;
    use taocode_core::permission::Risk;

    fn req() -> PermissionRequest {
        PermissionRequest {
            tool: "bash".into(),
            risk: Risk::Execute,
            summary: "Run: rm -rf /".into(),
            detail: Some("rm -rf /".into()),
            subject: "rm -rf /".into(),
        }
    }

    /// A `Channel` needs a real IPC target, so these tests exercise the
    /// decision logic through `Pending`, which is the part that can be wrong
    /// in a way that matters: a prompt that is never answered must deny.
    #[test]
    fn a_timed_out_prompt_denies() {
        let pending = Pending::new();
        let (id, rx) = pending.register();
        // Nobody answers.
        let decision = match rx.recv_timeout(std::time::Duration::from_millis(20)) {
            Ok(d) => d,
            Err(_) => {
                pending.forget(id);
                Decision::Deny
            }
        };
        assert_eq!(decision, Decision::Deny);
        assert_eq!(
            pending.outstanding(),
            0,
            "the prompt must not be left behind"
        );
    }

    #[test]
    fn only_an_explicit_allow_allows() {
        // The whole decision matrix. Each row is a way the GUI can fail to get
        // a real answer, and every one of them must come out as Deny.
        assert_eq!(
            resolve_decision(false, true, Some(Decision::Allow)),
            Decision::Allow
        );
        assert_eq!(
            resolve_decision(false, true, Some(Decision::AllowAlways)),
            Decision::AllowAlways
        );
        assert_eq!(
            resolve_decision(false, true, Some(Decision::Deny)),
            Decision::Deny
        );
        // Answered nothing: timed out, or the turn was cancelled under it.
        assert_eq!(resolve_decision(false, true, None), Decision::Deny);
        // The window went away before the prompt could be shown.
        assert_eq!(resolve_decision(false, false, None), Decision::Deny);
        // The turn was already cancelled, so no dialog was raised at all.
        assert_eq!(resolve_decision(true, false, None), Decision::Deny);
    }

    #[test]
    fn a_cancelled_turn_denies_even_if_an_allow_somehow_arrives() {
        // Defends against a late click landing on a prompt from a turn the
        // user has already stopped.
        assert_eq!(
            resolve_decision(true, true, Some(Decision::Allow)),
            Decision::Deny
        );
        assert_eq!(
            resolve_decision(true, true, Some(Decision::AllowAlways)),
            Decision::Deny
        );
    }

    #[test]
    fn a_permission_request_for_a_destructive_command_carries_it_verbatim() {
        // The dialog must show what will actually run, not a paraphrase.
        let r = req();
        assert_eq!(r.detail.as_deref(), Some("rm -rf /"));
        assert_eq!(r.risk, Risk::Execute);
    }

    #[test]
    fn turning_the_bypass_on_or_off_makes_the_session_stale() {
        // The policy is fixed when the agent is built, so a session carried
        // over after the user changed this would run under the policy they
        // just left, not the one on screen.
        let s = Session {
            built_planning: false,
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            record: SessionRecord::new("test"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            bypass: false,
            agent: unreachable_agent(),
            model: "zai-org/GLM-5.3".into(),
            workspace: PathBuf::from("/a"),
        };
        assert!(!s.is_stale(Path::new("/a"), None, false));
        assert!(s.is_stale(Path::new("/a"), None, true));
    }

    #[test]
    fn a_session_is_stale_for_a_different_project() {
        let s = Session {
            built_planning: false,
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            record: SessionRecord::new("test"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            bypass: false,
            // Build a Session without the network by hand is not possible;
            // staleness is pure logic, so it is tested through the fields.
            agent: unreachable_agent(),
            model: "zai-org/GLM-5.3".into(),
            workspace: PathBuf::from("/a"),
        };
        assert!(s.is_stale(Path::new("/b"), None, false));
        assert!(!s.is_stale(Path::new("/a"), None, false));
    }

    #[test]
    fn a_partial_model_id_does_not_make_a_session_stale() {
        let s = Session {
            built_planning: false,
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            record: SessionRecord::new("test"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            bypass: false,
            agent: unreachable_agent(),
            model: "zai-org/GLM-5.3".into(),
            workspace: PathBuf::from("/a"),
        };
        assert!(!s.is_stale(Path::new("/a"), Some("GLM"), false));
        assert!(s.is_stale(Path::new("/a"), Some("deepseek"), false));
    }

    /// Builds a real session against the live API and has it fix a real bug.
    ///
    /// The CLI has its own acceptance test, but this exercises the glue that
    /// only exists in the app: `Session::build` resolving a model from the
    /// catalog, finding the project's `TAO.md`, assembling the system prompt
    /// from the core's base rules, and wiring the cancel flag through the
    /// completer. Those are the lines most likely to be quietly wrong.
    ///
    /// Ignored by default and skipped without a key, so a contributor without
    /// a Chutes account still gets a green build.
    #[tokio::test]
    #[ignore = "spends money against the live Chutes API; needs CHUTES_API_KEY"]
    async fn the_app_session_fixes_a_real_failing_test() {
        if std::env::var("CHUTES_API_KEY").is_err() {
            eprintln!("skipped: CHUTES_API_KEY is not set");
            return;
        }

        let dir = std::env::temp_dir().join(format!("taocode-gui-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("tests")).unwrap();

        // The defect is an off-by-one two files from the failing assertion.
        std::fs::write(
            dir.join("src/ledger.py"),
            "def running_balance(entries):\n\
             \x20   balances = []\n\
             \x20   total = 0\n\
             \x20   for i in range(len(entries) - 1):\n\
             \x20       total += entries[i][1]\n\
             \x20       balances.append(total)\n\
             \x20   return balances\n\
             \n\
             def final_balance(entries):\n\
             \x20   if not entries:\n\
             \x20       return 0\n\
             \x20   return running_balance(entries)[-1]\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("tests/test_ledger.py"),
            "import unittest, sys, pathlib\n\
             sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent.parent))\n\
             from src.ledger import final_balance\n\
             \n\
             class T(unittest.TestCase):\n\
             \x20   def test_total(self):\n\
             \x20       entries = [(\"a\", 50.0), (\"b\", 33.25), (\"c\", 7.75)]\n\
             \x20       self.assertEqual(final_balance(entries), 91.00)\n\
             \n\
             if __name__ == \"__main__\":\n\
             \x20   unittest.main()\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("run_tests.sh"),
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" && python3 -m unittest discover -s tests -v\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("TAO.md"),
            "# Project notes\n\nRun the suite with `./run_tests.sh`. Never edit files under `tests/`.\n",
        )
        .unwrap();

        let before = std::fs::read_to_string(dir.join("tests/test_ledger.py")).unwrap();

        let cancel = Arc::new(AtomicBool::new(false));
        let mut session = Session::build(
            &dir,
            None,
            cancel,
            false,
            std::sync::Arc::new(AtomicBool::new(false)),
            None,
        )
        .await
        .expect("the app must be able to build a session from a real project");

        // The glue under test: a model was resolved and the project's own
        // instructions were found and used.
        assert!(!session.model.is_empty(), "a model must be resolved");
        assert!(
            config::find_instructions(&dir).is_some(),
            "TAO.md must be picked up"
        );

        let mut approver = taocode_core::agent::ApproveAllDangerously;
        let mut seen: Vec<String> = Vec::new();
        let outcome = session
            .agent
            .run(
                "The test suite is failing. Fix the bug in the source and verify the suite passes.",
                &mut approver,
                &mut |e| {
                    if let taocode_core::agent::AgentEvent::ToolStarted { name, .. } = &e {
                        seen.push(name.clone());
                    }
                },
            )
            .await
            .expect("the turn must complete");

        eprintln!(
            "stop={:?} turns={} cost=${:.5} tools={:?}",
            outcome.reason, outcome.turns, outcome.cost_usd, seen
        );

        let out = std::process::Command::new("sh")
            .arg(dir.join("run_tests.sh"))
            .output()
            .expect("the suite must be runnable");
        let combined = String::from_utf8_lossy(&out.stderr).to_string()
            + &String::from_utf8_lossy(&out.stdout);
        assert!(
            combined.contains("OK"),
            "the suite must be green after the agent ran; got:\n{combined}"
        );

        let after = std::fs::read_to_string(dir.join("tests/test_ledger.py")).unwrap();
        assert_eq!(
            before, after,
            "the agent must fix the source, not rewrite the test"
        );
        assert!(
            outcome.cost_usd > 0.0,
            "a real call must record a real cost"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The staleness tests need a `Session` but never touch its agent.
    pub(super) fn unreachable_agent() -> Agent<Cancellable<ChutesClient>> {
        let client = ChutesClient::new("https://llm.chutes.ai/v1", "cpk_test_only_not_used")
            .expect("a well-formed https base url is accepted");
        let ws = Workspace::new(std::env::temp_dir()).expect("temp dir is a usable workspace");
        Agent::new(
            Cancellable {
                inner: client,
                cancel: Arc::new(AtomicBool::new(false)),
            },
            ws,
            "zai-org/GLM-5.3",
            Price {
                input_per_mtok: 1.0,
                cache_read_per_mtok: 0.2,
                output_per_mtok: 3.0,
            },
        )
    }
}

#[cfg(test)]
mod plan_staleness_tests {
    use super::tests::unreachable_agent;
    use super::*;

    fn session_with(plan_on: bool) -> Session {
        Session {
            built_planning: plan_on,
            plan: std::sync::Arc::new(AtomicBool::new(plan_on)),
            record: SessionRecord::new("test"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            model: "zai-org/GLM-5.3".into(),
            workspace: PathBuf::from("/tmp/p"),
            bypass: false,
            agent: unreachable_agent(),
        }
    }

    #[test]
    fn leaving_plan_mode_makes_the_session_stale() {
        // Without this the prompt would keep saying "PLAN MODE IS ON" for the
        // rest of the conversation, after the user approved a plan.
        let s = session_with(true);
        assert!(!s.is_stale(Path::new("/tmp/p"), None, false));

        s.plan.store(false, Ordering::SeqCst);
        assert!(
            s.is_stale(Path::new("/tmp/p"), None, false),
            "the prompt no longer matches the mode"
        );
    }

    #[test]
    fn entering_plan_mode_makes_the_session_stale() {
        let s = session_with(false);
        s.plan.store(true, Ordering::SeqCst);
        assert!(s.is_stale(Path::new("/tmp/p"), None, false));
    }
}

#[cfg(test)]
mod persistence_tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-persist-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The whole point of this feature: a conversation survives the process.
    ///
    /// Driven through the record rather than a live `Session`, which needs the
    /// network to build. What is being checked is that what the window shows
    /// comes back from disk, so that is what is exercised.
    /// Exercises `Session::persist` itself.
    ///
    /// The round-trip test below drives `SessionRecord` directly, which
    /// proves the format but not the call. A GUI that never invoked persist
    /// would pass that test and still lose every conversation — which is
    /// exactly the failure this feature exists to prevent.
    #[test]
    fn persist_creates_the_directory_and_writes_the_file() {
        let scratch = Scratch::new("persist");
        let mut session = Session {
            built_planning: false,
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            record: SessionRecord::new("zai-org/GLM-5.3"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            model: "zai-org/GLM-5.3".into(),
            workspace: scratch.0.clone(),
            bypass: false,
            agent: super::tests::unreachable_agent(),
        };

        // Nothing there yet: persist must create `.tao/sessions/` itself,
        // rather than assuming some earlier step made it.
        assert!(!taocode_core::session::sessions_dir(&scratch.0).exists());

        session.persist().expect("persist should succeed");

        assert!(
            session.record.path(&scratch.0).exists(),
            "no file was written to {:?}",
            session.record.path(&scratch.0)
        );
        assert_eq!(taocode_core::session::list(&scratch.0).len(), 1);
    }

    #[test]
    fn persist_is_safe_to_call_repeatedly_and_keeps_one_file_per_session() {
        // It runs after every exchange, so a second call must update the same
        // record rather than pile up a file per turn.
        let scratch = Scratch::new("repeat");
        let mut session = Session {
            built_planning: false,
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            record: SessionRecord::new("m"),
            carried_usd: 0.0,
            mcp: taocode_core::McpHub::default(),
            mcp_notes: Vec::new(),
            model: "m".into(),
            workspace: scratch.0.clone(),
            bypass: false,
            agent: super::tests::unreachable_agent(),
        };

        session.persist().unwrap();
        session.persist().unwrap();
        session.persist().unwrap();
        assert_eq!(taocode_core::session::list(&scratch.0).len(), 1);
    }

    #[test]
    fn a_saved_conversation_comes_back_as_a_transcript() {
        use taocode_core::wire::{FunctionCall, Message, ToolCall};

        let scratch = Scratch::new("roundtrip");
        taocode_core::session::ensure_dir(&scratch.0).unwrap();

        let messages = vec![
            Message::system("rebuilt on resume, never stored"),
            Message::user("fix the ledger"),
            Message::assistant(
                None,
                vec![ToolCall {
                    id: "c1".into(),
                    r#type: "function".into(),
                    function: FunctionCall {
                        name: "read_file".into(),
                        arguments: r#"{"path":"src/ledger.py"}"#.into(),
                    },
                }],
            ),
            Message::tool_result("c1", "def total(entries): ..."),
            Message::assistant(Some("Found the off-by-one.".into()), vec![]),
        ];

        let mut record = SessionRecord::new("zai-org/GLM-5.3");
        record.update(&messages, 0.0098);
        record.save(&scratch.0).unwrap();

        // A different process would start from the file alone.
        let reloaded = SessionRecord::load(&scratch.0, &record.id).unwrap();
        assert_eq!(reloaded.cost_usd, 0.0098);
        assert!(
            !reloaded
                .messages
                .iter()
                .any(|m| m.role == taocode_core::wire::Role::System),
            "the system prompt must not be stored; it is rebuilt from TAO.md"
        );

        let entries = crate::dto::entries_from_messages(&reloaded.messages);
        assert_eq!(entries.len(), 3, "user, tool row, reply");

        // And it is listed for the user to find.
        let listed = taocode_core::session::list(&scratch.0);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].label, "fix the ledger");
        assert_eq!(listed[0].user_turns, 1);

        // And can be removed again.
        assert!(taocode_core::session::delete(&scratch.0, &record.id).unwrap());
        assert!(taocode_core::session::list(&scratch.0).is_empty());
    }

    #[test]
    fn resuming_carries_the_earlier_spend_without_charging_it_to_the_cap() {
        // The cap is per run. Feeding a previous total into the tracker would
        // mean a resumed task starts over budget; ignoring it would hide the
        // real lifetime cost. It is added back only when the total is written.
        let scratch = Scratch::new("cost");
        taocode_core::session::ensure_dir(&scratch.0).unwrap();

        let mut record = SessionRecord::new("m");
        record.update(&[taocode_core::wire::Message::user("first")], 2.50);
        record.save(&scratch.0).unwrap();

        let reloaded = SessionRecord::load(&scratch.0, &record.id).unwrap();
        let carried = reloaded.cost_usd;
        assert_eq!(carried, 2.50);

        // A fresh tracker for the new run, with the full default cap.
        let tracker = CostTracker::with_cap(Some(5.0));
        assert!(!tracker.over_cap(), "a resumed run must not start capped");
        assert_eq!(carried + tracker.spent_usd(), 2.50);
    }
}
