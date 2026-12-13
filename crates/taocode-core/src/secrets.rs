//! Where the user's Chutes API key lives.
//!
//! # Why this is a single keyring entry and not an encrypted vault
//!
//! The sibling project this borrows from keeps one random key in the OS
//! keychain and seals every secret into a local file with it. That design
//! exists to solve a specific problem: it holds *many* secrets (one per
//! configured host), and macOS binds a keychain item's ACL to the code
//! signature of the program that created it. A debug build is ad-hoc signed
//! and relinked on every `cargo build`, so the signature changes constantly,
//! the ACL stops matching, and macOS prompts. With one item per secret, every
//! screen that listed hosts prompted once per host.
//!
//! Tao Code holds **one** secret. One keyring item means at most one prompt
//! per process. Adding XChaCha20, a nonce discipline, a key-wrapping scheme
//! and four dependencies to protect a single string would be complexity with
//! no corresponding benefit — and it would not even be *more* secure, because
//! anything running as this user can ask the keyring for the wrapping key
//! exactly as this program does.
//!
//! # What this is worth, stated plainly
//!
//! The OS keychain protects the key from other *users* and from a stolen disk.
//! It does not protect it from code already running as this user. That is
//! true of every design available here, including the vault, and the README
//! says so rather than implying otherwise.
//!
//! # Resolution order
//!
//! 1. `CHUTES_API_KEY` in the environment — wins, so CI and scripts work, and
//!    so a user can override without touching stored state.
//! 2. The OS keychain.
//!
//! No dotfile is ever read or written. A key in `~/.chutes-key` is one
//! `git add -A` away from a public repository, and a tool that reads such a
//! file teaches the habit of creating one.

use std::time::Duration;

use crate::errors::{Error, Result};

/// Keychain service name. Changing this orphans stored keys.
const SERVICE: &str = "com.taocode.cli";

/// Keychain account name within the service.
const ACCOUNT: &str = "chutes-api-key";

/// Where a resolved key came from, so a frontend can tell the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    Keychain,
}

impl std::fmt::Display for KeySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeySource::Environment => write!(f, "CHUTES_API_KEY environment variable"),
            KeySource::Keychain => write!(f, "system keychain"),
        }
    }
}

/// A key and where it was found.
///
/// Deliberately not `Debug`-derived: a key must not reach a log or a panic
/// message through `{:?}`.
#[derive(Clone)]
pub struct ResolvedKey {
    key: String,
    pub source: KeySource,
}

impl ResolvedKey {
    pub fn expose(&self) -> &str {
        &self.key
    }

    /// A redacted form safe to show a user, e.g. `cpk_1234…cdef`.
    ///
    /// Shows enough to confirm *which* key is in use without disclosing it.
    pub fn redacted(&self) -> String {
        let k = &self.key;
        if k.chars().count() <= 12 {
            return "cpk_…".to_string();
        }
        let head: String = k.chars().take(8).collect();
        let tail: String = k
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{head}…{tail}")
    }
}

impl std::fmt::Debug for ResolvedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedKey")
            .field("key", &"<redacted>")
            .field("source", &self.source)
            .finish()
    }
}

/// Shape-check a key before storing it.
///
/// Catches the overwhelmingly common mistakes — pasting an empty string, or
/// pasting a key with surrounding whitespace or quotes from a dashboard — at
/// the point where a helpful message is possible, rather than as a 401 later.
///
/// Deliberately not strict about length or alphabet: Chutes owns that format
/// and may change it, and a client that refuses a valid new-format key is
/// worse than one that lets the server reject a bad one.
pub fn validate_shape(raw: &str) -> Result<String> {
    let key = raw.trim().trim_matches(['"', '\'']).trim().to_string();
    if key.is_empty() {
        return Err(Error::Endpoint("the key is empty".into()));
    }
    if key.chars().any(char::is_whitespace) {
        return Err(Error::Endpoint(
            "the key contains whitespace; copy it again without line breaks".into(),
        ));
    }
    if !key.starts_with("cpk_") {
        return Err(Error::Endpoint(format!(
            "a Chutes API key starts with `cpk_`; this starts with {:?}. \
             Create one in your Chutes dashboard.",
            key.chars().take(4).collect::<String>()
        )));
    }
    Ok(key)
}

/// Resolve the key: environment first, then the keychain.
pub fn resolve() -> Result<ResolvedKey> {
    resolve_with_notice(|| {})
}

/// Resolve the key, telling the caller if the keychain is making us wait.
///
/// `on_wait` fires at most once, and only when the keychain has already taken
/// longer than a person would call instant. A frontend uses it to explain
/// that macOS is asking for permission, which is the difference between an
/// app that looks thoughtful and one that looks broken.
pub fn resolve_with_notice(on_wait: impl FnOnce()) -> Result<ResolvedKey> {
    let from_env = std::env::var(crate::API_KEY_ENV).ok();
    resolve_from(from_env.as_deref(), || keychain_read(FETCH_WAIT, on_wait))
}

/// The precedence rule, with its sources injected.
///
/// Split out so it is testable. The alternative — a test that sets
/// `CHUTES_API_KEY` — needs `unsafe` under edition 2024 (this crate forbids
/// it) and would race any other test touching the environment. The rule is
/// what deserves a test; `std::env::var` does not.
///
/// The keychain is behind a closure so it is never consulted when the
/// environment already answered: on macOS that call can raise a prompt, and
/// prompting a user whose key is already in their environment would be a bug.
fn resolve_from(
    env_value: Option<&str>,
    keychain: impl FnOnce() -> Result<Option<String>>,
) -> Result<ResolvedKey> {
    if let Some(v) = env_value {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Ok(ResolvedKey {
                key: trimmed.to_string(),
                source: KeySource::Environment,
            });
        }
    }
    match keychain()? {
        Some(key) => Ok(ResolvedKey {
            key,
            source: KeySource::Keychain,
        }),
        None => Err(Error::NoApiKey),
    }
}

/// Whether a key is available, without retrieving it.
///
/// Used by a settings UI, which should be able to show "a key is stored"
/// without ever holding the key itself.
pub fn is_configured() -> bool {
    let from_env = std::env::var(crate::API_KEY_ENV).ok();
    // The short limit, and a blocked keychain answers "no". This decides
    // whether a window draws, and a window that will not draw is worse than
    // one that briefly says the key is missing: the first is unexplainable,
    // the second is corrected the moment the dialog is answered.
    resolve_from(from_env.as_deref(), || keychain_read(PROBE_WAIT, || {})).is_ok()
}

/// Whether the keychain is currently refusing to answer.
///
/// Lets a frontend say "macOS is waiting for your permission" instead of the
/// much less useful "no API key", which sends people to re-enter a key they
/// already have.
pub fn keychain_is_blocked() -> bool {
    if std::env::var(crate::API_KEY_ENV).is_ok_and(|v| !v.trim().is_empty()) {
        return false;
    }
    matches!(
        keychain_read(PROBE_WAIT, || {}),
        Err(Error::KeychainBlocked)
    )
}

/// Store a key in the OS keychain, replacing any existing one.
pub fn store(raw: &str) -> Result<()> {
    let key = validate_shape(raw)?;
    let entry = keyring::Entry::new(SERVICE, ACCOUNT)
        .map_err(|e| Error::Endpoint(format!("cannot open the keychain: {e}")))?;
    entry
        .set_password(&key)
        .map_err(|e| Error::Endpoint(format!("cannot save to the keychain: {e}")))
}

/// Remove the stored key. Succeeds when there was nothing stored.
pub fn forget() -> Result<()> {
    let entry = keyring::Entry::new(SERVICE, ACCOUNT)
        .map_err(|e| Error::Endpoint(format!("cannot open the keychain: {e}")))?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(Error::Endpoint(format!(
            "cannot remove from the keychain: {e}"
        ))),
    }
}

/// How long to wait on the keychain when actually fetching the key.
///
/// Long, because the honest case for a slow read is a user hunting for the
/// dialog and typing their login password. Bounded, because the dishonest
/// case is a dialog nobody will ever answer, and an unbounded wait there is
/// indistinguishable from a crash.
const FETCH_WAIT: Duration = Duration::from_secs(90);

/// How long to wait when merely asking *whether* a key exists.
///
/// Short, because this runs at startup to decide whether the composer is
/// usable. A question about configuration must not be able to freeze a
/// window; being wrong for a moment is better than not drawing at all.
const PROBE_WAIT: Duration = Duration::from_secs(3);

/// How long before the caller is told the wait is on the keychain.
const NOTICE_AFTER: Duration = Duration::from_secs(1);

/// Read the keychain without the possibility of waiting forever.
///
/// `keyring` is synchronous and blocks inside the system call, so there is no
/// timeout to pass it and nothing to cancel. The read therefore happens on its
/// own thread and this function stops listening when `limit` passes. The
/// thread is left to finish on its own: it is blocked in the OS, killing it is
/// not possible, and it holds nothing the caller needs.
///
/// `on_wait` fires once if the read is slow enough to be worth mentioning,
/// so a frontend can explain the dialog rather than appearing to hang.
fn keychain_read(limit: Duration, on_wait: impl FnOnce()) -> Result<Option<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // Built inside the thread so nothing has to cross it.
        let out = match keyring::Entry::new(SERVICE, ACCOUNT) {
            // A machine with no usable keychain is not an error here: the
            // environment variable path must still work.
            Err(_) => Ok(None),
            Ok(entry) => match entry.get_password() {
                Ok(k) if !k.trim().is_empty() => Ok(Some(k.trim().to_string())),
                Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
                Err(e) => Err(format!("cannot read the keychain: {e}")),
            },
        };
        // The receiver is gone when we timed out. That is expected.
        let _ = tx.send(out);
    });

    match rx.recv_timeout(NOTICE_AFTER) {
        Ok(result) => return result.map_err(Error::Endpoint),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => on_wait(),
    }

    match rx.recv_timeout(limit.saturating_sub(NOTICE_AFTER)) {
        Ok(result) => result.map_err(Error::Endpoint),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(Error::KeychainBlocked),
    }
}

#[cfg(test)]
mod blocking_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::RecvTimeoutError;

    /// The shape of `keychain_read`'s wait, without the keychain.
    ///
    /// The real call blocks inside a system dialog that cannot be summoned
    /// from a test, so what is pinned here is the part that was wrong: a wait
    /// that ends, a notice that fires once, and a timeout reported as the
    /// keychain being blocked rather than as a missing key.
    fn bounded_wait(
        answer_after: Option<Duration>,
        limit: Duration,
        on_wait: impl FnOnce(),
    ) -> Result<Option<String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Some(d) = answer_after {
                std::thread::sleep(d);
                let _ = tx.send(Some("cpk_answered".to_string()));
            } else {
                // Never answers. This is the unanswered dialog.
                std::thread::sleep(Duration::from_secs(3600));
            }
        });
        match rx.recv_timeout(NOTICE_AFTER.min(limit)) {
            Ok(v) => return Ok(v),
            Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Err(RecvTimeoutError::Timeout) => on_wait(),
        }
        match rx.recv_timeout(limit.saturating_sub(NOTICE_AFTER)) {
            Ok(v) => Ok(v),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
            Err(RecvTimeoutError::Timeout) => Err(Error::KeychainBlocked),
        }
    }

    #[test]
    fn a_keychain_that_never_answers_gives_up_instead_of_hanging() {
        // The original bug: an unanswered dialog froze the app at startup,
        // and `security` itself timed out at the shell.
        let started = std::time::Instant::now();
        let out = bounded_wait(None, Duration::from_millis(300), || {});
        assert!(matches!(out, Err(Error::KeychainBlocked)), "{out:?}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_blocked_keychain_is_not_reported_as_a_missing_key() {
        // These need different messages. "No API key" sends someone to paste
        // in a key they already stored; the real fix is answering a dialog.
        let out = bounded_wait(None, Duration::from_millis(200), || {});
        assert!(!matches!(out, Err(Error::NoApiKey)));
        let text = out.unwrap_err().to_string();
        assert!(text.contains("Always Allow"), "{text}");
        assert!(text.contains("CHUTES_API_KEY"), "{text}");
    }

    #[test]
    fn a_slow_but_answered_keychain_still_returns_the_key() {
        // Someone finding the dialog and typing their password is slow and
        // correct. Cutting them off would be the opposite bug.
        let out = bounded_wait(
            Some(Duration::from_millis(150)),
            Duration::from_secs(5),
            || {},
        );
        assert_eq!(out.unwrap().as_deref(), Some("cpk_answered"));
    }

    #[test]
    fn the_wait_is_announced_once_and_only_when_it_is_slow() {
        static FIRED: AtomicUsize = AtomicUsize::new(0);
        // Fast enough to need no explanation.
        let _ = bounded_wait(
            Some(Duration::from_millis(1)),
            Duration::from_secs(2),
            || {
                FIRED.fetch_add(1, Ordering::SeqCst);
            },
        );
        assert_eq!(
            FIRED.load(Ordering::SeqCst),
            0,
            "announced a wait nobody felt"
        );

        let _ = bounded_wait(None, Duration::from_millis(200), || {
            FIRED.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(
            FIRED.load(Ordering::SeqCst),
            1,
            "should announce exactly once"
        );
    }

    #[test]
    fn probing_for_a_key_is_bounded_far_tighter_than_fetching_one() {
        // A question about configuration runs at startup and must not be able
        // to hold a window shut; an actual fetch can afford to wait for a
        // person to type a password.
        assert!(PROBE_WAIT < FETCH_WAIT);
        assert!(PROBE_WAIT <= Duration::from_secs(5));
        assert!(NOTICE_AFTER < PROBE_WAIT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_well_formed_key() {
        let k = validate_shape("cpk_abcdef0123456789").unwrap();
        assert_eq!(k, "cpk_abcdef0123456789");
    }

    #[test]
    fn strips_whitespace_and_quotes_from_a_paste() {
        // Copying from a dashboard commonly brings these along.
        assert_eq!(validate_shape("  cpk_abc123  ").unwrap(), "cpk_abc123");
        assert_eq!(validate_shape("\"cpk_abc123\"").unwrap(), "cpk_abc123");
        assert_eq!(validate_shape("'cpk_abc123'").unwrap(), "cpk_abc123");
    }

    #[test]
    fn rejects_an_empty_key() {
        assert!(validate_shape("").is_err());
        assert!(validate_shape("   ").is_err());
        assert!(validate_shape("\"\"").is_err());
    }

    #[test]
    fn rejects_an_internal_line_break_with_a_useful_message() {
        let e = validate_shape("cpk_abc\n123").unwrap_err().to_string();
        assert!(e.contains("whitespace"), "{e}");
        assert!(e.contains("line breaks"), "{e}");
    }

    #[test]
    fn rejects_a_key_with_the_wrong_prefix_and_says_what_is_expected() {
        let e = validate_shape("sk-proj-abc123").unwrap_err().to_string();
        assert!(e.contains("cpk_"), "{e}");
        assert!(e.contains("dashboard"), "should say where to get one: {e}");
        // And it must not echo the whole wrong key back into an error message
        // that may end up in a log or a bug report.
        assert!(!e.contains("abc123"), "error leaked key material: {e}");
    }

    #[test]
    fn redaction_shows_enough_to_identify_but_not_to_use() {
        let k = ResolvedKey {
            key: "cpk_0123456789abcdefghijklmnop".into(),
            source: KeySource::Keychain,
        };
        let r = k.redacted();
        assert!(r.starts_with("cpk_0123"), "{r}");
        assert!(r.ends_with("mnop"), "{r}");
        assert!(
            !r.contains("56789abcdef"),
            "redaction revealed the middle: {r}"
        );
    }

    #[test]
    fn a_short_key_redacts_to_nothing_useful() {
        let k = ResolvedKey {
            key: "cpk_abc".into(),
            source: KeySource::Keychain,
        };
        assert_eq!(k.redacted(), "cpk_…");
    }

    #[test]
    fn debug_never_prints_the_key() {
        // A panic message or a log line must not be able to carry it.
        let k = ResolvedKey {
            key: "cpk_SUPERSECRETVALUE1234".into(),
            source: KeySource::Environment,
        };
        let s = format!("{k:?}");
        assert!(!s.contains("SUPERSECRET"), "{s}");
        assert!(s.contains("redacted"), "{s}");
    }

    #[test]
    fn key_source_describes_itself_for_a_user() {
        assert!(
            KeySource::Environment
                .to_string()
                .contains("CHUTES_API_KEY")
        );
        assert!(KeySource::Keychain.to_string().contains("keychain"));
    }

    #[test]
    fn the_environment_takes_precedence_over_the_keychain() {
        let r = resolve_from(Some("cpk_fromenv"), || {
            panic!("the keychain must not be consulted when the environment answered")
        })
        .unwrap();
        assert_eq!(r.source, KeySource::Environment);
        assert_eq!(r.expose(), "cpk_fromenv");
    }

    #[test]
    fn the_keychain_is_used_when_the_environment_is_unset() {
        let r = resolve_from(None, || Ok(Some("cpk_fromkeychain".into()))).unwrap();
        assert_eq!(r.source, KeySource::Keychain);
        assert_eq!(r.expose(), "cpk_fromkeychain");
    }

    #[test]
    fn a_blank_environment_variable_falls_through_rather_than_winning() {
        // `CHUTES_API_KEY=` in a shell profile must not mask a stored key.
        let r = resolve_from(Some("   "), || Ok(Some("cpk_stored".into()))).unwrap();
        assert_eq!(r.source, KeySource::Keychain);
    }

    #[test]
    fn no_key_anywhere_is_a_clear_actionable_error() {
        let e = resolve_from(None, || Ok(None)).unwrap_err().to_string();
        assert!(e.contains("CHUTES_API_KEY"), "{e}");
        assert!(
            e.contains("tao auth login"),
            "should say how to fix it: {e}"
        );
    }

    #[test]
    fn a_keychain_failure_is_not_silently_treated_as_no_key() {
        let e = resolve_from(None, || Err(Error::Endpoint("keychain exploded".into())));
        assert!(e.is_err());
    }

    #[test]
    fn no_code_in_this_module_reads_a_key_from_a_dotfile() {
        // Guards the rule in the module docs: never teach a user to keep their
        // key in a file that a `git add -A` could reach. Comments are excluded
        // on purpose — the docs *discuss* `~/.chutes-key` in order to explain
        // why it is not read, and that prose is the point, not a violation.
        let src = include_str!("secrets.rs");
        let body = src.split("mod tests").next().unwrap();
        let code: String = body
            .lines()
            .map(str::trim_start)
            .filter(|l| !l.starts_with("//") && !l.starts_with("//!"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in [".chutes-key", "home_dir", "read_to_string"] {
            assert!(
                !code.contains(forbidden),
                "{forbidden:?} appears in executable code; keys live in the keychain or \
                 the environment, never a file"
            );
        }
    }
}
