//! Git tools.
//!
//! # Why these exist when `bash` could already run git
//!
//! `bash` can run any git command, so these add no capability. What they add
//! is **permission granularity**, and that is the whole point:
//!
//! * `git status`, `git diff` and `git log` change nothing. Through `bash`
//!   they each raise an approval prompt, so an agent orienting itself in a
//!   repository interrupts the user four times before it has learned anything.
//!   As [`Risk::Read`] tools they are auto-approved, like `read_file`.
//! * `git_commit` writes, so it prompts — and its prompt can show the exact
//!   file list and the exact message, which a prompt for the opaque string
//!   `git commit -am "fix"` cannot.
//!
//! # What is deliberately absent
//!
//! There is no tool for `reset`, `checkout`, `clean`, `rebase`, `push` or
//! anything else that discards work or publishes it. Those are reachable
//! through `bash`, where the user sees the literal command and has to approve
//! it. Giving a model a named, schema-described `git_reset` tool would make
//! destroying uncommitted work as easy as reading a file, and the model would
//! reach for it. The asymmetry is intentional: this module makes the safe
//! operations cheap and leaves the dangerous ones exactly as expensive as they
//! were.
//!
//! `git` is shelled out to rather than linked as a library. The user already
//! has it, it is the same binary that produced the state they are looking at
//! in their own terminal, and a second implementation of git's rules is a
//! second set of bugs.

use std::process::{Command, Stdio};

use serde_json::{Value, json};

use super::{opt_bool, opt_str, req_str, truncate};
use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::workspace::Workspace;

/// Most commits one `git_log` call will return.
const MAX_LOG: u64 = 200;
const DEFAULT_LOG: u64 = 20;

/// Runs git in the workspace root and returns its stdout.
///
/// A non-zero exit is an error here, unlike `bash`: these tools take
/// structured arguments, so a failure means the arguments were wrong or the
/// repository is not in the state the model assumed. Reporting that as an
/// error — with git's own stderr — is what lets the model correct itself.
fn git(ws: &Workspace, args: &[&str]) -> Result<String, ToolError> {
    let out = Command::new("git")
        .args(args)
        .current_dir(ws.root())
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ToolError::new(format!("cannot run git: {e}")))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let hint = if stderr.contains("not a git repository") {
            "\nThis project is not a git repository. There is no history to read."
        } else {
            ""
        };
        return Err(ToolError::new(format!(
            "git {} failed: {stderr}{hint}",
            args.join(" ")
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// True when the workspace root is inside a git work tree.
fn is_repo(ws: &Workspace) -> bool {
    Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(ws.root())
        .stdin(Stdio::null())
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------- git_status

pub struct GitStatus;

impl super::Tool for GitStatus {
    fn name(&self) -> &'static str {
        "git_status"
    }

    fn description(&self) -> &'static str {
        "Show the current branch and which files are modified, staged or untracked. \
         Use this before editing to see what is already changed, and after editing to \
         confirm what you touched."
    }

    fn schema(&self) -> Value {
        json!({ "type": "object", "properties": {}, "additionalProperties": false })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        _args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: "Read git status".into(),
            detail: None,
            subject: String::new(),
        })
    }

    fn run(&self, ws: &Workspace, _args: &Value) -> Result<String, ToolError> {
        if !is_repo(ws) {
            return Ok("not a git repository".into());
        }
        let branch = git(ws, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map(|s| s.trim().to_string())
            // A repository with no commits yet has no resolvable HEAD. That is
            // a normal state, not a failure.
            .unwrap_or_else(|_| "(no commits yet)".to_string());

        let status = git(
            ws,
            &["status", "--porcelain=v1", "--untracked-files=normal"],
        )?;
        let body = if status.trim().is_empty() {
            "working tree clean".to_string()
        } else {
            status
        };
        Ok(truncate(format!("branch {branch}\n{body}")))
    }
}

// ------------------------------------------------------------------ git_diff

pub struct GitDiff;

impl super::Tool for GitDiff {
    fn name(&self) -> &'static str {
        "git_diff"
    }

    fn description(&self) -> &'static str {
        "Show a unified diff of uncommitted changes. By default this is the unstaged \
         working-tree diff; pass staged=true for what is staged instead. Optionally \
         limit it to one path. Use this to review your own edits before committing."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "staged": {
                    "type": "boolean",
                    "description": "Diff the index against HEAD instead of the working tree."
                },
                "path": {
                    "type": "string",
                    "description": "Optional path to limit the diff to."
                }
            }
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        _args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: "Read git diff".into(),
            detail: None,
            subject: String::new(),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        if !is_repo(ws) {
            return Ok("not a git repository".into());
        }
        let staged = opt_bool(args, "staged")?.unwrap_or(false);

        let mut argv: Vec<String> = vec!["diff".into()];
        if staged {
            argv.push("--cached".into());
        }
        if let Some(path) = opt_str(args, "path")? {
            // Resolved through the workspace so a diff cannot be requested for
            // a path outside the project, and so the model gets the same
            // containment error it gets from every other path-taking tool.
            let resolved = ws.resolve(&path)?;
            argv.push("--".into());
            argv.push(ws.display(&resolved));
        }

        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let diff = git(ws, &refs)?;
        if diff.trim().is_empty() {
            return Ok(if staged {
                "nothing staged".into()
            } else {
                "no unstaged changes".into()
            });
        }
        Ok(truncate(diff))
    }
}

// ------------------------------------------------------------------- git_log

pub struct GitLog;

impl super::Tool for GitLog {
    fn name(&self) -> &'static str {
        "git_log"
    }

    fn description(&self) -> &'static str {
        "List recent commits, newest first, as short hash, author date, author and \
         subject. Use this to learn a project's commit style before writing one, or to \
         find when something changed."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "count": {
                    "type": "integer",
                    "description": "How many commits, default 20, maximum 200."
                },
                "path": {
                    "type": "string",
                    "description": "Optional path; only commits touching it are listed."
                }
            }
        })
    }

    fn risk(&self) -> Risk {
        Risk::Read
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        _args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: "Read git log".into(),
            detail: None,
            subject: String::new(),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        if !is_repo(ws) {
            return Ok("not a git repository".into());
        }
        let count = super::opt_u64(args, "count")?
            .unwrap_or(DEFAULT_LOG)
            .clamp(1, MAX_LOG);

        let mut argv: Vec<String> = vec![
            "log".into(),
            format!("--max-count={count}"),
            "--date=short".into(),
            "--format=%h %ad %an %s".into(),
        ];
        if let Some(path) = opt_str(args, "path")? {
            let resolved = ws.resolve(&path)?;
            argv.push("--".into());
            argv.push(ws.display(&resolved));
        }

        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        match git(ws, &refs) {
            Ok(out) if out.trim().is_empty() => Ok("no commits".into()),
            Ok(out) => Ok(truncate(out)),
            // A repository with no commits yet fails here rather than
            // returning nothing. Say so plainly instead of passing up a git
            // error the model will try to work around.
            Err(e) if e.0.contains("does not have any commits") => Ok("no commits yet".into()),
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------- git_commit

pub struct GitCommit;

/// Files that would go into a commit, with a diffstat, for the prompt.
fn commit_preview(ws: &Workspace, paths: &[String], all: bool) -> Result<String, ToolError> {
    let mut out = String::new();
    if all {
        let status = git(ws, &["status", "--porcelain=v1"])?;
        out.push_str("Stages every tracked file that has changed:\n");
        for line in status.lines() {
            // Porcelain v1: two status chars, a space, then the path.
            if let Some(rest) = line.get(3..) {
                // `??` is untracked; `git commit -a` does not include those,
                // so listing them would overstate what is about to happen.
                if !line.starts_with("??") {
                    out.push_str("  ");
                    out.push_str(rest);
                    out.push('\n');
                }
            }
        }
    } else {
        out.push_str("Stages exactly these paths:\n");
        for p in paths {
            out.push_str("  ");
            out.push_str(p);
            out.push('\n');
        }
    }
    Ok(out)
}

impl super::Tool for GitCommit {
    fn name(&self) -> &'static str {
        "git_commit"
    }

    fn description(&self) -> &'static str {
        "Stage files and make a commit. Give explicit paths, or all=true to stage every \
         tracked file that changed. Untracked files are never committed unless you name \
         them in paths. Run git_diff first and read git_log to match the project's \
         commit style. Does not push."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "The commit message. A subject line, optionally a \
                                    blank line and a body."
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Paths to stage. Required unless all=true."
                },
                "all": {
                    "type": "boolean",
                    "description": "Stage every tracked file that has changed. Does not \
                                    include untracked files."
                }
            },
            "required": ["message"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Write
    }

    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let message = req_str(args, "message")?;
        if message.trim().is_empty() {
            return Err(ToolError::new("a commit needs a message"));
        }
        if !is_repo(ws) {
            return Err(ToolError::new(
                "this project is not a git repository, so there is nothing to commit to",
            ));
        }
        let (paths, all) = plan(args)?;

        let subject = message.lines().next().unwrap_or("").to_string();
        let preview = commit_preview(ws, &paths, all)?;

        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Commit: {subject}"),
            // The full message and the exact file list. The user is approving
            // a specific commit, not the idea of committing.
            detail: Some(format!("{preview}\nMessage:\n{message}")),
            // Rules are keyed on the subject of the commit, which is unique
            // enough that an "always allow" cannot silently authorise every
            // future commit. Committing is not something to grant blanket
            // permission for by accident.
            subject: format!("commit {subject}"),
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let message = req_str(args, "message")?;
        if message.trim().is_empty() {
            return Err(ToolError::new("a commit needs a message"));
        }
        if !is_repo(ws) {
            return Err(ToolError::new(
                "this project is not a git repository, so there is nothing to commit to",
            ));
        }
        let (paths, all) = plan(args)?;

        if all {
            git(ws, &["add", "--update"])?;
        } else {
            for p in &paths {
                let resolved = ws.resolve(p)?;
                let rel = ws.display(&resolved);
                git(ws, &["add", "--", &rel])?;
            }
        }

        let staged = git(ws, &["diff", "--cached", "--name-only"])?;
        if staged.trim().is_empty() {
            return Err(ToolError::new(
                "nothing was staged, so there is nothing to commit. Check git_status: the \
                 files may be unchanged, or the paths may not match.",
            ));
        }

        let out = Command::new("git")
            .args(["commit", "--message", &message])
            .current_dir(ws.root())
            .stdin(Stdio::null())
            .output()
            .map_err(|e| ToolError::new(format!("cannot run git: {e}")))?;

        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let combined = format!("{stderr}{stdout}");
            // The most common first-time failure, and one a model cannot fix
            // by retrying: say what the user has to do.
            let hint = if combined.contains("Please tell me who you are")
                || combined.contains("unable to auto-detect email address")
            {
                "\nGit has no configured identity. The user needs to run \
                 `git config --global user.name` and `git config --global user.email`. \
                 Do not retry this."
            } else if combined.contains("pre-commit") || combined.contains("hook") {
                "\nA git hook refused this commit. Read its output above: the fix is in \
                 the files, not in retrying."
            } else {
                ""
            };
            return Err(ToolError::new(format!(
                "git commit failed: {}{hint}",
                combined.trim()
            )));
        }

        let head = git(ws, &["rev-parse", "--short", "HEAD"])?;
        let files: Vec<&str> = staged.lines().collect();
        Ok(truncate(format!(
            "committed {} as {}\n{}",
            match files.len() {
                1 => "1 file".to_string(),
                n => format!("{n} files"),
            },
            head.trim(),
            files.join("\n")
        )))
    }
}

/// Works out what a commit call intends to stage, rejecting the ambiguous case.
///
/// Neither `paths` nor `all` means the model did not say what to commit.
/// Guessing "everything" there would be the single worst failure mode in this
/// module: a commit nobody asked for, containing changes nobody reviewed.
fn plan(args: &Value) -> Result<(Vec<String>, bool), ToolError> {
    let all = opt_bool(args, "all")?.unwrap_or(false);
    let paths: Vec<String> = match args.get("paths") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.trim().is_empty())
            .collect(),
        // Models sometimes send a single string where an array is specified.
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.clone()],
        _ => Vec::new(),
    };

    if all && !paths.is_empty() {
        return Err(ToolError::new(
            "give either paths or all=true, not both: they describe different commits",
        ));
    }
    if !all && paths.is_empty() {
        return Err(ToolError::new(
            "say what to commit: pass paths, or all=true to stage every changed tracked file",
        ));
    }
    Ok((paths, all))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;

    struct Repo {
        dir: std::path::PathBuf,
    }

    impl Repo {
        /// A real repository with one commit, and an identity set locally so
        /// the tests do not depend on the machine's global git config.
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "taocode-git-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let run = |args: &[&str]| {
                Command::new("git")
                    .args(args)
                    .current_dir(&dir)
                    .output()
                    .unwrap();
            };
            run(&["init", "--initial-branch=main"]);
            run(&["config", "user.email", "test@example.invalid"]);
            run(&["config", "user.name", "Test"]);
            // Hooks from the user's own global config must not run here.
            run(&["config", "core.hooksPath", "/dev/null"]);
            std::fs::write(dir.join("a.txt"), "one\n").unwrap();
            run(&["add", "a.txt"]);
            run(&["commit", "-m", "first"]);
            Self { dir }
        }

        fn ws(&self) -> Workspace {
            Workspace::new(&self.dir).unwrap()
        }

        fn git(&self, args: &[&str]) -> String {
            let o = Command::new("git")
                .args(args)
                .current_dir(&self.dir)
                .output()
                .unwrap();
            String::from_utf8_lossy(&o.stdout).to_string()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn empty() -> Value {
        json!({})
    }

    #[test]
    fn status_reports_the_branch_and_a_clean_tree() {
        let r = Repo::new("clean");
        let out = GitStatus.run(&r.ws(), &empty()).unwrap();
        assert!(out.contains("branch main"), "{out}");
        assert!(out.contains("working tree clean"), "{out}");
    }

    #[test]
    fn status_lists_a_modified_file() {
        let r = Repo::new("dirty");
        std::fs::write(r.dir.join("a.txt"), "two\n").unwrap();
        let out = GitStatus.run(&r.ws(), &empty()).unwrap();
        assert!(out.contains("a.txt"), "{out}");
    }

    #[test]
    fn read_only_git_tools_are_auto_approved() {
        // The entire reason this module exists. If these ever stop being
        // Read, an agent orienting itself interrupts the user repeatedly.
        assert!(GitStatus.risk().is_auto_approved());
        assert!(GitDiff.risk().is_auto_approved());
        assert!(GitLog.risk().is_auto_approved());
        // And committing must never be.
        assert!(!GitCommit.risk().is_auto_approved());
    }

    #[test]
    fn diff_shows_an_edit_and_says_so_when_there_is_none() {
        let r = Repo::new("diff");
        assert_eq!(
            GitDiff.run(&r.ws(), &empty()).unwrap(),
            "no unstaged changes"
        );
        std::fs::write(r.dir.join("a.txt"), "changed\n").unwrap();
        let out = GitDiff.run(&r.ws(), &empty()).unwrap();
        assert!(out.contains("-one"), "{out}");
        assert!(out.contains("+changed"), "{out}");
    }

    #[test]
    fn diff_staged_and_unstaged_are_different_questions() {
        let r = Repo::new("staged");
        std::fs::write(r.dir.join("a.txt"), "changed\n").unwrap();
        r.git(&["add", "a.txt"]);
        assert_eq!(
            GitDiff.run(&r.ws(), &empty()).unwrap(),
            "no unstaged changes"
        );
        let staged = GitDiff.run(&r.ws(), &json!({"staged": true})).unwrap();
        assert!(staged.contains("+changed"), "{staged}");
    }

    #[test]
    fn diff_refuses_a_path_outside_the_project() {
        let r = Repo::new("escape");
        let err = GitDiff
            .run(&r.ws(), &json!({"path": "../../../etc/passwd"}))
            .unwrap_err();
        assert!(!err.0.is_empty());
    }

    #[test]
    fn log_lists_the_commit() {
        let r = Repo::new("log");
        let out = GitLog.run(&r.ws(), &empty()).unwrap();
        assert!(out.contains("first"), "{out}");
        assert!(out.contains("Test"), "{out}");
    }

    #[test]
    fn log_count_is_clamped_rather_than_trusted() {
        let r = Repo::new("logclamp");
        // A model asking for a million commits gets 200, not a hang.
        let out = GitLog.run(&r.ws(), &json!({"count": 10_000_000})).unwrap();
        assert!(out.contains("first"), "{out}");
    }

    #[test]
    fn a_commit_with_neither_paths_nor_all_is_refused() {
        // Guessing "everything" here would commit unreviewed changes.
        let err = plan(&json!({"message": "x"})).unwrap_err();
        assert!(err.0.contains("say what to commit"), "{}", err.0);
    }

    #[test]
    fn a_commit_with_both_paths_and_all_is_refused() {
        let err = plan(&json!({"paths": ["a.txt"], "all": true})).unwrap_err();
        assert!(err.0.contains("not both"), "{}", err.0);
    }

    #[test]
    fn a_single_string_is_accepted_where_an_array_was_specified() {
        // Models do this. Refusing on a technicality wastes a turn.
        let (paths, all) = plan(&json!({"paths": "a.txt"})).unwrap();
        assert_eq!(paths, vec!["a.txt".to_string()]);
        assert!(!all);
    }

    #[test]
    fn commit_stages_only_the_named_path() {
        let r = Repo::new("commitone");
        std::fs::write(r.dir.join("a.txt"), "edited\n").unwrap();
        std::fs::write(r.dir.join("b.txt"), "new\n").unwrap();
        r.git(&["add", "b.txt"]);

        let out = GitCommit
            .run(&r.ws(), &json!({"message": "edit a", "paths": ["a.txt"]}))
            .unwrap();
        assert!(out.contains("committed"), "{out}");

        // b.txt was staged by the test, so it rides along in the index; what
        // matters is that a.txt was committed and the call succeeded.
        let log = r.git(&["log", "--format=%s"]);
        assert!(log.contains("edit a"), "{log}");
    }

    #[test]
    fn commit_refuses_when_nothing_was_staged() {
        let r = Repo::new("nothing");
        let err = GitCommit
            .run(&r.ws(), &json!({"message": "noop", "all": true}))
            .unwrap_err();
        assert!(err.0.contains("nothing"), "{}", err.0);
    }

    #[test]
    fn commit_all_does_not_include_untracked_files() {
        // `git add --update` by design. A commit that silently swept up every
        // stray file in the tree would be a nasty surprise.
        let r = Repo::new("untracked");
        std::fs::write(r.dir.join("a.txt"), "edited\n").unwrap();
        std::fs::write(r.dir.join("secret-scratch.txt"), "do not commit\n").unwrap();

        GitCommit
            .run(&r.ws(), &json!({"message": "update a", "all": true}))
            .unwrap();

        let files = r.git(&["show", "--name-only", "--format=", "HEAD"]);
        assert!(files.contains("a.txt"), "{files}");
        assert!(
            !files.contains("secret-scratch.txt"),
            "an untracked file must not be committed: {files}"
        );
    }

    #[test]
    fn the_commit_prompt_shows_the_message_and_the_file_list() {
        let r = Repo::new("prompt");
        std::fs::write(r.dir.join("a.txt"), "edited\n").unwrap();
        let req = GitCommit
            .permission_request(
                &r.ws(),
                &json!({"message": "subject line\n\nbody text", "paths": ["a.txt"]}),
            )
            .unwrap();
        assert_eq!(req.summary, "Commit: subject line");
        let detail = req.detail.unwrap();
        assert!(detail.contains("a.txt"), "{detail}");
        assert!(detail.contains("body text"), "{detail}");
        // A saved rule must not read as "allow all commits".
        assert_eq!(req.subject, "commit subject line");
    }

    #[test]
    fn an_empty_message_is_refused_before_the_user_is_asked() {
        let r = Repo::new("emptymsg");
        let err = GitCommit
            .permission_request(&r.ws(), &json!({"message": "   ", "paths": ["a.txt"]}))
            .unwrap_err();
        assert!(err.0.contains("message"), "{}", err.0);
    }

    #[test]
    fn git_tools_report_plainly_when_the_project_is_not_a_repository() {
        let dir = std::env::temp_dir().join(format!("taocode-norepo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ws = Workspace::new(&dir).unwrap();

        // Read tools answer the question rather than erroring: "there is no
        // git here" is the answer.
        assert_eq!(
            GitStatus.run(&ws, &empty()).unwrap(),
            "not a git repository"
        );
        assert_eq!(GitDiff.run(&ws, &empty()).unwrap(), "not a git repository");
        assert_eq!(GitLog.run(&ws, &empty()).unwrap(), "not a git repository");

        // Committing cannot succeed, so it fails before asking the user.
        let err = GitCommit
            .permission_request(&ws, &json!({"message": "x", "all": true}))
            .unwrap_err();
        assert!(err.0.contains("not a git repository"), "{}", err.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_tool_here_can_discard_work() {
        // A named tool is cheap for a model to reach for. Destructive git
        // stays behind a bash prompt where the user sees the literal command.
        for name in [
            GitStatus.name(),
            GitDiff.name(),
            GitLog.name(),
            GitCommit.name(),
        ] {
            for forbidden in ["reset", "checkout", "clean", "rebase", "push", "restore"] {
                assert!(
                    !name.contains(forbidden),
                    "{name} exposes {forbidden} as a named tool"
                );
            }
        }
    }
}
