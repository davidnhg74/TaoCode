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
    let from_env = std::env::var(crate::API_KEY_ENV).ok();
    resolve_from(from_env.as_deref(), load_from_keychain)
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
    resolve().is_ok()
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

fn load_from_keychain() -> Result<Option<String>> {
    let entry = match keyring::Entry::new(SERVICE, ACCOUNT) {
        Ok(e) => e,
        // A machine with no usable keychain is not an error here: the
        // environment variable path must still work.
        Err(_) => return Ok(None),
    };
    match entry.get_password() {
        Ok(k) if !k.trim().is_empty() => Ok(Some(k.trim().to_string())),
        Ok(_) | Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(Error::Endpoint(format!("cannot read the keychain: {e}"))),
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
