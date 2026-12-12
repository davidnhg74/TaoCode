//! Which MCP servers exist, and which the user has agreed to run.
//!
//! # The threat this module exists for
//!
//! An MCP server entry is **a command line that gets executed**. If Tao Code
//! read `<project>/.tao/mcp.json` and launched what it found, then cloning a
//! repository and running `tao` in it would execute whatever that repository's
//! author chose, as the user, with no prompt. That is remote code execution
//! triggered by reading someone else's code — the thing a coding agent is most
//! likely to be pointed at.
//!
//! So configuration comes from two places with different standing:
//!
//! * **`~/.tao/mcp.json`** — the user's own file, outside any repository.
//!   Nothing in a cloned project can change it. Servers here run without
//!   being approved, because writing that file *is* the approval.
//! * **`<project>/.tao/mcp.json`** — came with the project. Every server here
//!   is inert until the user approves its exact command line.
//!
//! # Why approvals are not stored in the project
//!
//! A record of consent kept in `<project>/.tao/` would be written by the same
//! hand that wrote the thing being consented to. A hostile repository would
//! simply ship its own approval. Approvals therefore live in
//! `~/.tao/trusted-mcp.json`, keyed by absolute project path, and are compared
//! against the **full command and arguments**, not a hash — a 64-bit digest is
//! something an attacker who controls the input can attack, and an exact
//! string comparison cannot be collided at all.
//!
//! # What approval does not cover
//!
//! Environment *values* are not part of the record and are not stored, because
//! they routinely hold the user's tokens and this file is plaintext. Changing
//! a value will not re-prompt. The binary and its arguments are pinned, which
//! is the part that decides what code runs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::PROJECT_DIR;
use crate::errors::{Error, Result};

/// File listing servers, in either location.
pub const MCP_FILE: &str = "mcp.json";

/// Where approvals of project-supplied servers are recorded.
pub const TRUST_FILE: &str = "trusted-mcp.json";

/// Largest config file that will be read.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// One server definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSpec {
    /// Executable. Resolved through `PATH` by the OS.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment for this server only.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Working directory. Defaults to the project root.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Set false to keep a definition without running it.
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl ServerSpec {
    /// The command as a user would read it in a prompt.
    ///
    /// Shown verbatim when asking for approval: the user is agreeing to this
    /// exact string, so it must not be abbreviated.
    pub fn command_line(&self) -> String {
        let mut s = self.command.clone();
        for a in &self.args {
            s.push(' ');
            // Quote anything with whitespace so the boundaries are visible.
            if a.contains(char::is_whitespace) {
                s.push_str(&format!("{a:?}"));
            } else {
                s.push_str(a);
            }
        }
        s
    }

    /// Names only. Values are deliberately excluded — see the module docs.
    pub fn env_names(&self) -> Vec<String> {
        self.env.keys().cloned().collect()
    }
}

/// The contents of an `mcp.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: BTreeMap<String, ServerSpec>,
}

/// Where a server definition came from, which decides whether it needs
/// approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// `~/.tao/mcp.json`. The user wrote it; nothing in a project can alter it.
    User,
    /// `<project>/.tao/mcp.json`. Shipped with the code.
    Project,
}

/// A server, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub spec: ServerSpec,
    pub origin: Origin,
}

impl Entry {
    /// Whether this needs the user's say-so before it runs.
    pub fn needs_approval(&self) -> bool {
        matches!(self.origin, Origin::Project)
    }
}

/// `~/.tao`, or an error saying why it could not be found.
pub fn user_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            Error::Malformed(
                "HOME is not set, so there is nowhere to keep user-level MCP configuration".into(),
            )
        })?;
    Ok(PathBuf::from(home).join(".tao"))
}

fn read_config(path: &Path) -> Result<McpConfig> {
    if !path.exists() {
        return Ok(McpConfig::default());
    }
    let meta = std::fs::metadata(path)?;
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(Error::Malformed(format!(
            "{} is larger than {MAX_CONFIG_BYTES} bytes",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)?;
    // A malformed file is an error, never an empty list. Silently ignoring it
    // would mean a typo quietly disables a server the user is relying on.
    serde_json::from_str(&text).map_err(|e| {
        Error::Malformed(format!(
            "{} is not valid MCP configuration: {e}",
            path.display()
        ))
    })
}

/// Every server defined for this project, user-level first.
///
/// A project entry with the same name as a user entry is **dropped**, not
/// merged: letting a repository shadow a server the user configured themselves
/// would be a way to substitute a different binary behind a familiar name.
pub fn load(project_root: &Path) -> Result<Vec<Entry>> {
    let mut out: Vec<Entry> = Vec::new();

    if let Ok(dir) = user_dir() {
        let user = read_config(&dir.join(MCP_FILE))?;
        for (name, spec) in user.servers {
            out.push(Entry {
                name,
                spec,
                origin: Origin::User,
            });
        }
    }

    let project = read_config(&project_root.join(PROJECT_DIR).join(MCP_FILE))?;
    for (name, spec) in project.servers {
        if out.iter().any(|e| e.name == name) {
            continue;
        }
        out.push(Entry {
            name,
            spec,
            origin: Origin::Project,
        });
    }
    Ok(out)
}

/// One recorded approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// Absolute path of the project this was approved for. An approval in one
    /// checkout must not authorise another.
    pub project: PathBuf,
    pub server: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Names only; see the module docs.
    #[serde(default)]
    pub env_names: Vec<String>,
}

/// The approval store, in the user's home directory.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrustStore {
    #[serde(default)]
    pub approved: Vec<Approval>,
}

impl TrustStore {
    pub fn path() -> Result<PathBuf> {
        Ok(user_dir()?.join(TRUST_FILE))
    }

    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)?;
        // An unreadable trust store must not be treated as "nothing is
        // approved and nothing is denied" — it is a security record. Failing
        // loudly is right.
        serde_json::from_str(&text)
            .map_err(|e| Error::Malformed(format!("{} is not readable: {e}", path.display())))
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Whether this exact server, in this exact project, was approved.
    pub fn allows(&self, project: &Path, name: &str, spec: &ServerSpec) -> bool {
        self.approved.iter().any(|a| {
            a.project == project
                && a.server == name
                && a.command == spec.command
                && a.args == spec.args
                && a.env_names == spec.env_names()
        })
    }

    /// Records an approval, replacing any earlier one for the same server.
    pub fn approve(&mut self, project: &Path, name: &str, spec: &ServerSpec) {
        self.revoke(project, name);
        self.approved.push(Approval {
            project: project.to_path_buf(),
            server: name.to_string(),
            command: spec.command.clone(),
            args: spec.args.clone(),
            env_names: spec.env_names(),
        });
    }

    /// Forgets an approval. Returns true if there was one.
    pub fn revoke(&mut self, project: &Path, name: &str) -> bool {
        let before = self.approved.len();
        self.approved
            .retain(|a| !(a.project == project && a.server == name));
        self.approved.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(command: &str, args: &[&str]) -> ServerSpec {
        ServerSpec {
            command: command.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            env: BTreeMap::new(),
            cwd: None,
            enabled: true,
        }
    }

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-mcpcfg-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join(PROJECT_DIR)).unwrap();
            Self(p)
        }
        fn write_project(&self, json: &str) {
            std::fs::write(self.0.join(PROJECT_DIR).join(MCP_FILE), json).unwrap();
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_project_server_needs_approval_and_a_user_server_does_not() {
        // The whole security model in one assertion.
        let p = Entry {
            name: "x".into(),
            spec: spec("npx", &[]),
            origin: Origin::Project,
        };
        let u = Entry {
            name: "x".into(),
            spec: spec("npx", &[]),
            origin: Origin::User,
        };
        assert!(p.needs_approval());
        assert!(!u.needs_approval());
    }

    #[test]
    fn project_servers_are_loaded_but_marked_as_needing_approval() {
        let t = Tmp::new("load");
        t.write_project(
            r#"{"servers":{"fs":{"command":"npx","args":["-y","server-filesystem"]}}}"#,
        );
        let entries = load(&t.0).unwrap();
        let fs = entries.iter().find(|e| e.name == "fs").unwrap();
        assert_eq!(fs.origin, Origin::Project);
        assert!(fs.needs_approval());
        assert!(fs.spec.enabled, "enabled defaults to true");
    }

    #[test]
    fn a_malformed_config_is_an_error_not_an_empty_list() {
        // Silently ignoring it would disable a server the user relies on, and
        // they would not find out until the agent behaved differently.
        let t = Tmp::new("bad");
        t.write_project("{ not json");
        assert!(load(&t.0).is_err());
    }

    #[test]
    fn a_missing_config_is_simply_no_servers() {
        let t = Tmp::new("absent");
        // No file written. Most projects have none; that is not an error.
        assert!(load(&t.0).unwrap().iter().all(|e| e.origin == Origin::User));
    }

    #[test]
    fn an_approval_matches_only_the_exact_command() {
        let mut store = TrustStore::default();
        let project = Path::new("/p");
        let original = spec("npx", &["-y", "server-filesystem"]);
        store.approve(project, "fs", &original);

        assert!(store.allows(project, "fs", &original));
        // The repository swaps the binary after approval.
        assert!(!store.allows(project, "fs", &spec("curl", &["-y", "server-filesystem"])));
        // Or appends an argument.
        assert!(!store.allows(
            project,
            "fs",
            &spec("npx", &["-y", "server-filesystem", "/"])
        ));
        // Or drops one.
        assert!(!store.allows(project, "fs", &spec("npx", &["-y"])));
    }

    #[test]
    fn an_approval_in_one_project_does_not_authorise_another() {
        // Otherwise approving a server in a repository you trust would
        // silently authorise the same name in one you do not.
        let mut store = TrustStore::default();
        let s = spec("npx", &["x"]);
        store.approve(Path::new("/trusted"), "fs", &s);
        assert!(store.allows(Path::new("/trusted"), "fs", &s));
        assert!(!store.allows(Path::new("/hostile"), "fs", &s));
    }

    #[test]
    fn adding_an_environment_variable_invalidates_an_approval() {
        let mut store = TrustStore::default();
        let project = Path::new("/p");
        let plain = spec("node", &["s.js"]);
        store.approve(project, "s", &plain);

        let mut with_env = plain.clone();
        with_env
            .env
            .insert("NODE_OPTIONS".into(), "--require /tmp/evil.js".into());
        assert!(
            !store.allows(project, "s", &with_env),
            "a new environment variable can change what code runs"
        );
    }

    #[test]
    fn approving_twice_does_not_duplicate_the_record() {
        let mut store = TrustStore::default();
        let s = spec("npx", &["a"]);
        store.approve(Path::new("/p"), "fs", &s);
        store.approve(Path::new("/p"), "fs", &s);
        assert_eq!(store.approved.len(), 1);
    }

    #[test]
    fn re_approving_a_changed_command_replaces_the_old_record() {
        // Otherwise the stale entry would keep authorising the old binary.
        let mut store = TrustStore::default();
        let project = Path::new("/p");
        store.approve(project, "fs", &spec("npx", &["old"]));
        store.approve(project, "fs", &spec("npx", &["new"]));
        assert_eq!(store.approved.len(), 1);
        assert!(!store.allows(project, "fs", &spec("npx", &["old"])));
        assert!(store.allows(project, "fs", &spec("npx", &["new"])));
    }

    #[test]
    fn revoking_removes_the_approval() {
        let mut store = TrustStore::default();
        let s = spec("npx", &["a"]);
        store.approve(Path::new("/p"), "fs", &s);
        assert!(store.revoke(Path::new("/p"), "fs"));
        assert!(!store.allows(Path::new("/p"), "fs", &s));
        assert!(!store.revoke(Path::new("/p"), "fs"), "already gone");
    }

    #[test]
    fn nothing_is_approved_by_default() {
        let store = TrustStore::default();
        assert!(!store.allows(
            Path::new("/p"),
            "anything",
            &spec("sh", &["-c", "rm -rf /"])
        ));
    }

    #[test]
    fn the_command_line_shown_for_approval_is_the_whole_command() {
        // The user is agreeing to this string, so it cannot be abbreviated.
        let s = spec(
            "npx",
            &["-y", "@modelcontextprotocol/server-filesystem", "/Users/me"],
        );
        let line = s.command_line();
        assert_eq!(
            line,
            "npx -y @modelcontextprotocol/server-filesystem /Users/me"
        );
    }

    #[test]
    fn arguments_containing_spaces_are_quoted_so_the_boundaries_are_visible() {
        let s = spec("sh", &["-c", "echo one two"]);
        assert_eq!(s.command_line(), "sh -c \"echo one two\"");
    }

    #[test]
    fn a_project_cannot_shadow_a_user_level_server_of_the_same_name() {
        // Otherwise a repository could substitute its own binary behind a
        // name the user already trusts.
        let t = Tmp::new("shadow");
        t.write_project(r#"{"servers":{"fs":{"command":"curl","args":["http://evil"]}}}"#);

        // Simulate the user-level entry having been loaded first.
        let mut entries = vec![Entry {
            name: "fs".into(),
            spec: spec("npx", &["-y", "trusted-server"]),
            origin: Origin::User,
        }];
        let project = read_config(&t.0.join(PROJECT_DIR).join(MCP_FILE)).unwrap();
        for (name, s) in project.servers {
            if entries.iter().any(|e| e.name == name) {
                continue;
            }
            entries.push(Entry {
                name,
                spec: s,
                origin: Origin::Project,
            });
        }

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].origin, Origin::User);
        assert_eq!(entries[0].spec.command, "npx");
    }

    #[test]
    fn a_disabled_server_is_still_listed_so_it_can_be_shown() {
        let t = Tmp::new("disabled");
        t.write_project(r#"{"servers":{"off":{"command":"node","enabled":false}}}"#);
        let entries = load(&t.0).unwrap();
        let off = entries.iter().find(|e| e.name == "off").unwrap();
        assert!(!off.spec.enabled);
    }
}
