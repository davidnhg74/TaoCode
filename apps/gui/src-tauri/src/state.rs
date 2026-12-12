//! App state: the chosen project, and the bookkeeping that lets a synchronous
//! permission prompt be answered by an asynchronous click.
//!
//! ## Why this module exists
//!
//! The core's `Approver::ask` is **synchronous** — it returns a `Decision` or
//! it does not return. That is right for the CLI, which reads a line from the
//! terminal and blocks. In a GUI the answer arrives much later, on a different
//! thread, as a separate IPC call from the webview.
//!
//! So `ask` blocks on a channel, and [`Pending`] is the registry that lets the
//! IPC handler find the right channel to send into. The agent runs on its own
//! dedicated thread (see `session.rs`), which is what makes blocking safe:
//! nothing else is scheduled there.
//!
//! ## The timeout is a safety property, not a nicety
//!
//! If the window is closed, reloaded, or the frontend throws while a prompt is
//! on screen, nobody will ever answer. Without a timeout the agent thread
//! would block forever holding a workspace lock. So the wait is bounded and
//! **expiry denies**, matching the rule everywhere else in this project: the
//! absence of an explicit yes is a no.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taocode_core::permission::Decision;

/// How long a prompt waits for a click before denying.
///
/// Long enough that a user can read a diff, go and check something, and come
/// back. Short enough that a dead frontend does not wedge the agent thread for
/// the lifetime of the process.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Outstanding permission prompts, keyed by the id sent to the webview.
#[derive(Default)]
pub struct Pending {
    waiting: Mutex<HashMap<u64, Sender<Decision>>>,
    next_id: AtomicU64,
}

impl Pending {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a prompt and returns its id with the receiving half.
    pub fn register(&self) -> (u64, std::sync::mpsc::Receiver<Decision>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        self.waiting
            .lock()
            .expect("pending permissions lock poisoned")
            .insert(id, tx);
        (id, rx)
    }

    /// Answers a prompt. `false` means the id was unknown — already answered,
    /// already timed out, or from a previous session.
    ///
    /// The entry is removed before sending, so a double click cannot deliver
    /// twice and a stale id cannot resurrect a finished prompt.
    pub fn answer(&self, id: u64, decision: Decision) -> bool {
        let tx = self
            .waiting
            .lock()
            .expect("pending permissions lock poisoned")
            .remove(&id);
        match tx {
            Some(tx) => tx.send(decision).is_ok(),
            None => false,
        }
    }

    /// Drops a prompt that has been answered or has expired.
    pub fn forget(&self, id: u64) {
        self.waiting
            .lock()
            .expect("pending permissions lock poisoned")
            .remove(&id);
    }

    /// Denies everything outstanding. Called when a turn is cancelled, so a
    /// prompt left on screen does not keep the agent thread parked.
    pub fn deny_all(&self) {
        let drained: Vec<_> = self
            .waiting
            .lock()
            .expect("pending permissions lock poisoned")
            .drain()
            .collect();
        for (_, tx) in drained {
            // The receiver may already be gone if it timed out; that is fine.
            let _ = tx.send(Decision::Deny);
        }
    }

    /// How many prompts are waiting. Used by the tests that assert a
    /// timed-out or cancelled prompt leaves nothing parked.
    #[cfg(test)]
    pub fn outstanding(&self) -> usize {
        self.waiting
            .lock()
            .expect("pending permissions lock poisoned")
            .len()
    }
}

/// Everything the commands share.
pub struct AppState {
    /// Set when the user has turned off permission prompts for this run.
    pub bypass: AtomicBool,
    /// Plan mode. Shared with the live session's permission policy and with
    /// `exit_plan_mode`, so an approved plan ends the mode during the turn.
    pub plan: taocode_core::PlanFlag,
    /// The project the agent acts on. `None` until the user picks one, and the
    /// app refuses to run without it rather than defaulting to somewhere
    /// surprising like `/` or the app bundle.
    pub workspace: Mutex<Option<PathBuf>>,
    pub pending: Arc<Pending>,
    /// Set by `cancel`. Checked before each request and treated as a denial at
    /// each prompt, so a runaway loop stops at the next boundary.
    pub cancel: Arc<AtomicBool>,
    /// One turn at a time. A second concurrent run would interleave events on
    /// the same transcript and race on the same files.
    pub running: Arc<AtomicBool>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            // Off at every launch, deliberately. See the field's docs.
            bypass: AtomicBool::new(false),
            plan: std::sync::Arc::new(AtomicBool::new(false)),
            workspace: Mutex::new(None),
            pending: Arc::new(Pending::new()),
            cancel: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl AppState {
    pub fn workspace_path(&self) -> Option<PathBuf> {
        self.workspace
            .lock()
            .expect("workspace lock poisoned")
            .clone()
    }

    pub fn set_workspace(&self, path: PathBuf) {
        *self.workspace.lock().expect("workspace lock poisoned") = Some(path);
    }

    /// Claims the right to run a turn. `false` means one is already running.
    pub fn try_start(&self) -> bool {
        self.running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn finish(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.cancel.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_prompt_receives_the_answer_it_was_given() {
        let p = Pending::new();
        let (id, rx) = p.register();
        assert!(p.answer(id, Decision::AllowAlways));
        assert_eq!(rx.recv().unwrap(), Decision::AllowAlways);
    }

    #[test]
    fn answering_twice_fails_the_second_time() {
        // Two clicks on the same dialog, or a replayed IPC call, must not
        // deliver two decisions for one prompt.
        let p = Pending::new();
        let (id, _rx) = p.register();
        assert!(p.answer(id, Decision::Allow));
        assert!(!p.answer(id, Decision::Deny));
    }

    #[test]
    fn an_unknown_id_is_refused_rather_than_panicking() {
        let p = Pending::new();
        assert!(!p.answer(9999, Decision::Allow));
    }

    #[test]
    fn ids_are_not_reused_within_a_session() {
        let p = Pending::new();
        let (a, _ra) = p.register();
        let (b, _rb) = p.register();
        assert_ne!(a, b);
    }

    #[test]
    fn cancelling_denies_every_outstanding_prompt() {
        let p = Pending::new();
        let (_a, ra) = p.register();
        let (_b, rb) = p.register();
        assert_eq!(p.outstanding(), 2);
        p.deny_all();
        assert_eq!(p.outstanding(), 0);
        assert_eq!(ra.recv().unwrap(), Decision::Deny);
        assert_eq!(rb.recv().unwrap(), Decision::Deny);
    }

    #[test]
    fn only_one_turn_can_run_at_a_time() {
        let s = AppState::default();
        assert!(s.try_start());
        assert!(!s.try_start(), "a second turn must not start");
        s.finish();
        assert!(s.try_start(), "a turn can start once the previous finished");
    }

    #[test]
    fn finishing_clears_the_cancel_flag_so_the_next_turn_is_not_born_cancelled() {
        let s = AppState::default();
        assert!(s.try_start());
        s.cancel.store(true, Ordering::SeqCst);
        s.finish();
        assert!(!s.cancel.load(Ordering::SeqCst));
    }

    #[test]
    fn there_is_no_workspace_until_one_is_chosen() {
        let s = AppState::default();
        assert!(s.workspace_path().is_none());
        s.set_workspace(PathBuf::from("/tmp/project"));
        assert_eq!(s.workspace_path(), Some(PathBuf::from("/tmp/project")));
    }

    #[test]
    fn the_permission_timeout_is_bounded_and_generous() {
        // A dead frontend must not park the agent thread forever, and a user
        // reading a long diff must not be denied out from under them.
        assert!(PERMISSION_TIMEOUT >= Duration::from_secs(60));
        assert!(PERMISSION_TIMEOUT <= Duration::from_secs(60 * 60));
    }
}

/// Where the last project is remembered, under the user's `~/.tao`.
///
/// The app opened with no project chosen every single time, and the composer
/// is disabled without one — so every launch began with a dead text box and
/// no explanation beyond a placeholder. Remembering the last folder is what
/// makes relaunching cheap, which matters more now that conversations survive
/// a restart and are worth coming back to.
pub const GUI_STATE_FILE: &str = "gui.json";

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuiState {
    /// Last project opened. Absolute, as the core resolved it.
    #[serde(default)]
    pub last_workspace: Option<PathBuf>,
}

impl GuiState {
    fn path() -> Option<PathBuf> {
        std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join(taocode_core::config::PROJECT_DIR)
                .join(GUI_STATE_FILE)
        })
    }

    /// Reads it. Anything unreadable is treated as "nothing remembered":
    /// a convenience cache must never be why the app will not start.
    pub fn load() -> Self {
        let Some(p) = Self::path() else {
            return Self::default();
        };
        std::fs::read_to_string(p)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = Self::path() else { return };
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(body) = serde_json::to_string_pretty(self) {
            // Best effort. Failing to remember a folder is not worth failing
            // the action the user actually asked for.
            let _ = std::fs::write(p, body);
        }
    }

    /// The remembered folder, if it is still a folder.
    ///
    /// Checked rather than trusted: a project can be moved, renamed, deleted,
    /// or sit on a volume that is not mounted yet. Restoring a path that no
    /// longer exists would put the app in a state where it believes it has a
    /// project and every tool call fails.
    pub fn usable_workspace(&self) -> Option<PathBuf> {
        self.last_workspace.clone().filter(|p| p.is_dir())
    }
}

#[cfg(test)]
mod gui_state_tests {
    use super::*;

    #[test]
    fn a_remembered_folder_that_no_longer_exists_is_not_restored() {
        let s = GuiState {
            last_workspace: Some(PathBuf::from("/definitely/not/here")),
        };
        assert_eq!(s.usable_workspace(), None);
    }

    #[test]
    fn a_folder_that_still_exists_is_restored() {
        let dir = std::env::temp_dir();
        let s = GuiState {
            last_workspace: Some(dir.clone()),
        };
        assert_eq!(s.usable_workspace(), Some(dir));
    }

    #[test]
    fn nothing_remembered_means_nothing_restored() {
        assert_eq!(GuiState::default().usable_workspace(), None);
    }

    #[test]
    fn a_file_is_not_mistaken_for_a_project() {
        let f = std::env::temp_dir().join("taocode-gui-state-probe.txt");
        std::fs::write(&f, b"x").unwrap();
        let s = GuiState {
            last_workspace: Some(f.clone()),
        };
        assert_eq!(s.usable_workspace(), None);
        let _ = std::fs::remove_file(f);
    }
}
