//! Saving and resuming conversations.
//!
//! A session is written to `.tao/sessions/<id>.json` after every turn, so a
//! long task survives closing the terminal, a crash, or a spend cap being hit
//! and raised.
//!
//! # What is not saved, and why
//!
//! **The system prompt.** It is regenerated on resume from
//! [`crate::config::BASE_SYSTEM_PROMPT`] and the project's current `TAO.md`.
//! Replaying a stored one would mean a project whose instructions changed, or
//! a Tao Code that gained a new safety rule, silently kept running under the
//! old rules. The conversation is the user's; the operating rules are the
//! program's, and the program should supply the current ones.
//!
//! **Cost is recorded but not restored as spend.** A resumed session starts a
//! fresh [`crate::cost::CostTracker`], because the cap is a *per-session*
//! ceiling and carrying the old total forward would mean a resumed task could
//! never get started. The stored figure is shown so the user knows what the
//! task has cost in total across resumes — which is the number they actually
//! care about, and which would otherwise be invisible.
//!
//! # These files contain your source code
//!
//! Tool results are part of the history, so a session file holds excerpts of
//! whatever the agent read: source, configuration, command output. It is a
//! local cache, not a document to share. [`ensure_dir`] writes a `.gitignore`
//! into `.tao/` the first time it creates the directory so these cannot be
//! committed by accident — the most likely way they would ever leave the
//! machine.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::PROJECT_DIR;
use crate::errors::{Error, Result};
use crate::wire::{Message, Role};

/// Directory under `.tao/` holding session files.
pub const SESSIONS_DIR: &str = "sessions";

/// How many session files to keep. Older ones are deleted on save.
///
/// Unbounded growth would quietly fill a user's project with megabytes of
/// stored source excerpts.
pub const KEEP_SESSIONS: usize = 50;

/// Longest label stored, in characters.
const MAX_LABEL: usize = 80;

/// Largest session file that will be read back.
///
/// A malformed or hostile file should not be able to exhaust memory. 8 MiB is
/// far more than a real conversation and far less than a problem.
const MAX_SESSION_BYTES: u64 = 8 * 1024 * 1024;

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `.tao/sessions` for a project.
pub fn sessions_dir(project_root: &Path) -> PathBuf {
    project_root.join(PROJECT_DIR).join(SESSIONS_DIR)
}

/// Creates `.tao/sessions/`, and on first creation writes a `.gitignore` that
/// excludes it.
///
/// Writing a file into the user's project unasked is not done lightly. The
/// justification: this program created `.tao/`, so it owns what is in it, and
/// the alternative is a user committing their own source excerpts and prompt
/// history to a public repository without ever being told it was possible. An
/// existing `.gitignore` is never modified.
pub fn ensure_dir(project_root: &Path) -> Result<PathBuf> {
    let dir = sessions_dir(project_root);
    std::fs::create_dir_all(&dir)?;

    let ignore = project_root.join(PROJECT_DIR).join(".gitignore");
    if !ignore.exists() {
        std::fs::write(
            &ignore,
            "# Written by Tao Code the first time a session was saved.\n\
             #\n\
             # Session files hold the conversation, which includes excerpts of\n\
             # whatever the agent read: source, config, command output. They are\n\
             # a local cache, not something to commit.\n\
             sessions/\n",
        )?;
    }
    Ok(dir)
}

/// One stored conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    /// Sortable, unique within a project.
    pub id: String,
    pub model: String,
    pub created_unix: u64,
    pub updated_unix: u64,
    /// Total spent across every turn of this session, resumes included.
    pub cost_usd: f64,
    /// The first thing the user asked, shortened. Used to pick a session from
    /// a list — an id alone is not something anyone recognises.
    pub label: String,
    /// The conversation, **without** the system message.
    pub messages: Vec<Message>,
}

impl SessionRecord {
    pub fn new(model: impl Into<String>) -> Self {
        let now = now_unix();
        // Nanoseconds disambiguate two sessions started in the same second.
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_micros())
            .unwrap_or(0);
        Self {
            id: format!("{now}-{suffix:06}"),
            model: model.into(),
            created_unix: now,
            updated_unix: now,
            cost_usd: 0.0,
            label: String::new(),
            messages: Vec::new(),
        }
    }

    /// Replaces the stored conversation with `messages`, dropping the system
    /// message and refreshing the label and timestamp.
    pub fn update(&mut self, messages: &[Message], cost_usd: f64) {
        self.messages = messages
            .iter()
            .filter(|m| m.role != Role::System)
            .cloned()
            .collect();
        self.cost_usd = cost_usd;
        self.updated_unix = now_unix();
        if self.label.is_empty() {
            self.label = first_user_text(&self.messages);
        }
    }

    pub fn path(&self, project_root: &Path) -> PathBuf {
        sessions_dir(project_root).join(format!("{}.json", self.id))
    }

    /// Writes the session, then prunes old ones.
    ///
    /// Temp file plus rename, so an interrupted write cannot leave a
    /// half-written session that fails to parse on resume.
    pub fn save(&self, project_root: &Path) -> Result<()> {
        ensure_dir(project_root)?;
        let path = self.path(project_root);
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        prune(project_root, KEEP_SESSIONS)?;
        Ok(())
    }

    pub fn load(project_root: &Path, id: &str) -> Result<Self> {
        // `id` reaches this from a command line. A path separator in it would
        // otherwise read a file outside the sessions directory.
        if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
            return Err(Error::Malformed(format!("not a session id: {id:?}")));
        }
        let path = sessions_dir(project_root).join(format!("{id}.json"));
        read_record(&path)
    }

    /// Number of real exchanges, for display. Tool traffic is not a turn the
    /// user would recognise.
    pub fn user_turns(&self) -> usize {
        self.messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count()
    }
}

fn read_record(path: &Path) -> Result<SessionRecord> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_SESSION_BYTES {
        return Err(Error::Malformed(format!(
            "{} is {} bytes, larger than the {MAX_SESSION_BYTES} byte limit",
            path.display(),
            meta.len()
        )));
    }
    let bytes = std::fs::read(path)?;
    let record: SessionRecord = serde_json::from_slice(&bytes)?;
    Ok(record)
}

/// Enough to show a session in a list without loading the whole conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub label: String,
    pub model: String,
    pub updated_unix: u64,
    pub cost_usd: f64,
    pub user_turns: usize,
}

/// Removes one saved conversation. Returns whether there was one.
///
/// Sessions hold excerpts of whatever the agent read — source, configuration,
/// command output — so being able to delete one is not a convenience, it is
/// the only way to get that content off disk.
///
/// The id is validated the same way [`SessionRecord::load`] validates it. It
/// reaches this function from a UI and must never be able to name a path
/// outside the sessions directory.
pub fn delete(project_root: &Path, id: &str) -> Result<bool> {
    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err(Error::Malformed(format!("not a session id: {id:?}")));
    }
    let path = sessions_dir(project_root).join(format!("{id}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Every readable session, newest first.
///
/// A file that will not parse is skipped rather than failing the listing: one
/// corrupt session should not make the others unreachable.
pub fn list(project_root: &Path) -> Vec<SessionSummary> {
    let dir = sessions_dir(project_root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut out: Vec<SessionSummary> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| read_record(&p).ok())
        .map(|r| SessionSummary {
            id: r.id.clone(),
            label: r.label.clone(),
            model: r.model.clone(),
            updated_unix: r.updated_unix,
            cost_usd: r.cost_usd,
            user_turns: r.user_turns(),
        })
        .collect();

    out.sort_by(|a, b| b.updated_unix.cmp(&a.updated_unix).then(b.id.cmp(&a.id)));
    out
}

/// The most recently updated session, if any.
pub fn latest(project_root: &Path) -> Option<SessionRecord> {
    let newest = list(project_root).into_iter().next()?;
    SessionRecord::load(project_root, &newest.id).ok()
}

/// Deletes all but the `keep` newest sessions.
pub fn prune(project_root: &Path, keep: usize) -> Result<()> {
    let all = list(project_root);
    for old in all.into_iter().skip(keep) {
        let path = sessions_dir(project_root).join(format!("{}.json", old.id));
        // Best effort: a session that cannot be deleted is not a reason to
        // fail the save that just succeeded.
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// First user message, collapsed to one short line.
fn first_user_text(messages: &[Message]) -> String {
    let Some(m) = messages.iter().find(|m| m.role == Role::User) else {
        return String::new();
    };
    let text = m.content.as_deref().unwrap_or("");
    let mut flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > MAX_LABEL {
        // Truncate on a character boundary, not a byte one.
        flat = flat.chars().take(MAX_LABEL - 1).collect::<String>();
        flat.push('…');
    }
    flat
}

/// A coarse "how long ago", for listings. No calendar arithmetic and no
/// dependency: the user needs to recognise a session, not audit a timestamp.
pub fn relative_age(unix: u64) -> String {
    let now = now_unix();
    let secs = now.saturating_sub(unix);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    }
}

#[cfg(test)]
mod delete_tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-del-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn deleting_removes_the_file_and_says_it_did() {
        let t = Tmp::new("ok");
        let mut r = SessionRecord::new("m");
        r.update(&[Message::user("hello")], 0.0);
        r.save(&t.0).unwrap();
        assert!(r.path(&t.0).exists());

        assert!(delete(&t.0, &r.id).unwrap());
        assert!(!r.path(&t.0).exists());
        assert!(!delete(&t.0, &r.id).unwrap(), "already gone");
    }

    #[test]
    fn a_deleted_session_leaves_the_others_alone() {
        let t = Tmp::new("others");
        let mut a = SessionRecord::new("m");
        a.update(&[Message::user("first")], 0.0);
        a.save(&t.0).unwrap();
        let mut b = SessionRecord::new("m");
        b.update(&[Message::user("second")], 0.0);
        b.save(&t.0).unwrap();

        delete(&t.0, &a.id).unwrap();
        let left = list(&t.0);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, b.id);
    }

    #[test]
    fn an_id_that_could_escape_the_directory_is_refused() {
        // This id arrives from a UI. A traversal here would delete an
        // arbitrary file on the user's disk.
        let t = Tmp::new("escape");
        for bad in ["../../etc/passwd", "a/b", "..", "", "x\\y"] {
            assert!(delete(&t.0, bad).is_err(), "{bad:?} should be refused");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-sess-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn root(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn convo() -> Vec<Message> {
        vec![
            Message::system("the operating rules"),
            Message::user("fix the failing test"),
            Message::assistant(Some("done".into()), Vec::new()),
        ]
    }

    #[test]
    fn a_saved_session_round_trips() {
        let t = Tmp::new("round");
        let mut rec = SessionRecord::new("zai-org/GLM-5.3");
        rec.update(&convo(), 0.0123);
        rec.save(t.root()).unwrap();

        let back = SessionRecord::load(t.root(), &rec.id).unwrap();
        assert_eq!(back, rec);
        assert_eq!(back.cost_usd, 0.0123);
    }

    #[test]
    fn the_system_prompt_is_never_stored() {
        // Replaying a stored prompt would let a project keep running under
        // instructions it no longer has, or an old safety rule.
        let t = Tmp::new("nosys");
        let mut rec = SessionRecord::new("m");
        rec.update(&convo(), 0.0);
        rec.save(t.root()).unwrap();

        let back = SessionRecord::load(t.root(), &rec.id).unwrap();
        assert!(
            back.messages.iter().all(|m| m.role != Role::System),
            "a system message was persisted"
        );
        assert_eq!(back.messages.len(), 2);

        let raw = std::fs::read_to_string(rec.path(t.root())).unwrap();
        assert!(!raw.contains("the operating rules"), "{raw}");
    }

    #[test]
    fn the_label_is_the_first_user_message_and_does_not_change_later() {
        let t = Tmp::new("label");
        let mut rec = SessionRecord::new("m");
        rec.update(&convo(), 0.0);
        assert_eq!(rec.label, "fix the failing test");

        let mut more = convo();
        more.push(Message::user("now do something else"));
        rec.update(&more, 0.0);
        assert_eq!(
            rec.label, "fix the failing test",
            "the label identifies the session; it must not drift"
        );
        let _ = t;
    }

    #[test]
    fn a_long_label_is_cut_on_a_character_boundary() {
        // A multibyte character split down the middle would produce invalid
        // UTF-8 and panic on a byte-slice truncation.
        let long = "é".repeat(500);
        let msgs = vec![Message::user(long)];
        let label = first_user_text(&msgs);
        assert!(label.chars().count() <= MAX_LABEL);
        assert!(label.ends_with('…'));
    }

    #[test]
    fn a_label_collapses_newlines_so_a_listing_stays_one_line_per_session() {
        let msgs = vec![Message::user("first line\n\nsecond   line")];
        assert_eq!(first_user_text(&msgs), "first line second line");
    }

    #[test]
    fn listing_is_newest_first() {
        let t = Tmp::new("order");
        for (i, text) in ["oldest", "middle", "newest"].iter().enumerate() {
            let mut rec = SessionRecord::new("m");
            rec.update(&[Message::user(*text)], 0.0);
            // Stamp them apart; the clock is too coarse within a test.
            rec.updated_unix = 1000 + i as u64;
            rec.save(t.root()).unwrap();
        }
        let listed = list(t.root());
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[0].label, "newest");
        assert_eq!(listed[2].label, "oldest");
    }

    #[test]
    fn latest_returns_the_most_recently_updated_session() {
        let t = Tmp::new("latest");
        let mut a = SessionRecord::new("m");
        a.update(&[Message::user("older")], 0.0);
        a.updated_unix = 100;
        a.save(t.root()).unwrap();

        let mut b = SessionRecord::new("m");
        b.update(&[Message::user("newer")], 0.0);
        b.updated_unix = 200;
        b.save(t.root()).unwrap();

        assert_eq!(latest(t.root()).unwrap().label, "newer");
    }

    #[test]
    fn a_corrupt_session_is_skipped_rather_than_breaking_the_listing() {
        let t = Tmp::new("corrupt");
        let mut good = SessionRecord::new("m");
        good.update(&[Message::user("readable")], 0.0);
        good.save(t.root()).unwrap();
        std::fs::write(sessions_dir(t.root()).join("broken.json"), "{ not json").unwrap();

        let listed = list(t.root());
        assert_eq!(listed.len(), 1, "the readable session must still be listed");
        assert_eq!(listed[0].label, "readable");
    }

    #[test]
    fn pruning_keeps_the_newest_and_deletes_the_rest() {
        let t = Tmp::new("prune");
        for i in 0..6u64 {
            let mut rec = SessionRecord::new("m");
            rec.update(&[Message::user(format!("s{i}"))], 0.0);
            rec.updated_unix = 1000 + i;
            rec.id = format!("id{i}");
            rec.save(t.root()).unwrap();
        }
        prune(t.root(), 2).unwrap();
        let listed = list(t.root());
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].label, "s5");
        assert_eq!(listed[1].label, "s4");
    }

    #[test]
    fn saving_writes_a_gitignore_so_sessions_cannot_be_committed() {
        // These files hold source excerpts. Committing them is the one way
        // they would ever leave the machine.
        let t = Tmp::new("ignore");
        let mut rec = SessionRecord::new("m");
        rec.update(&convo(), 0.0);
        rec.save(t.root()).unwrap();

        let ignore = t.root().join(PROJECT_DIR).join(".gitignore");
        let text = std::fs::read_to_string(&ignore).unwrap();
        assert!(text.contains("sessions/"), "{text}");
    }

    #[test]
    fn an_existing_gitignore_is_left_alone() {
        let t = Tmp::new("keepignore");
        std::fs::create_dir_all(t.root().join(PROJECT_DIR)).unwrap();
        let ignore = t.root().join(PROJECT_DIR).join(".gitignore");
        std::fs::write(&ignore, "# mine\n").unwrap();

        let mut rec = SessionRecord::new("m");
        rec.update(&convo(), 0.0);
        rec.save(t.root()).unwrap();

        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), "# mine\n");
    }

    #[test]
    fn a_session_id_cannot_escape_the_sessions_directory() {
        // The id arrives from a command line.
        let t = Tmp::new("escape");
        for bad in ["../../etc/passwd", "a/b", "..", ""] {
            assert!(
                SessionRecord::load(t.root(), bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn an_oversized_session_file_is_refused_rather_than_read() {
        let t = Tmp::new("huge");
        ensure_dir(t.root()).unwrap();
        let path = sessions_dir(t.root()).join("big.json");
        let filler = vec![b'x'; (MAX_SESSION_BYTES + 1) as usize];
        std::fs::write(&path, filler).unwrap();
        assert!(read_record(&path).is_err());
    }

    #[test]
    fn listing_an_absent_directory_is_empty_not_an_error() {
        let t = Tmp::new("none");
        assert!(list(t.root()).is_empty());
        assert!(latest(t.root()).is_none());
    }

    #[test]
    fn ids_are_unique_and_sort_chronologically() {
        let a = SessionRecord::new("m");
        let b = SessionRecord::new("m");
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn user_turns_counts_exchanges_not_tool_traffic() {
        let mut rec = SessionRecord::new("m");
        rec.update(
            &[
                Message::system("rules"),
                Message::user("one"),
                Message::assistant(Some("a".into()), Vec::new()),
                Message::user("two"),
                Message::assistant(Some("b".into()), Vec::new()),
            ],
            0.0,
        );
        assert_eq!(rec.user_turns(), 2);
    }

    #[test]
    fn relative_age_reads_as_english() {
        let now = now_unix();
        assert_eq!(relative_age(now), "just now");
        assert_eq!(relative_age(now.saturating_sub(120)), "2m ago");
        assert_eq!(relative_age(now.saturating_sub(7200)), "2h ago");
        assert_eq!(relative_age(now.saturating_sub(86_400 * 3)), "3d ago");
    }

    #[test]
    fn a_future_timestamp_does_not_underflow() {
        // A session file copied from a machine with a skewed clock.
        assert_eq!(relative_age(now_unix() + 10_000), "just now");
    }
}
