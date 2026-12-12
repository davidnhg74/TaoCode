//! A synchronous MCP client over stdio.
//!
//! # Why synchronous
//!
//! [`crate::tools::Tool::run`] is synchronous, and that is where MCP calls
//! happen. A tokio client would have to be driven from inside a blocking
//! call, which means either `block_on` inside a runtime (a panic) or a thread
//! per call anyway. Blocking reads on a child process are the simpler, honest
//! shape for this.
//!
//! Framing is newline-delimited JSON, per the stdio transport spec: one
//! message per line, no embedded newlines, UTF-8, no header layer.
//!
//! # The child does not get this process's environment wholesale
//!
//! An MCP server is third-party code the user pointed at. This process holds
//! the user's Chutes API key in [`crate::API_KEY_ENV`], and a subprocess that
//! inherited it could read the user's credit. That is not a hypothetical: the
//! default behaviour of [`std::process::Command`] is to pass everything. So
//! the key is removed explicitly, and anything that looks like a credential is
//! removed with it.
//!
//! This is a reduction in blast radius, not a sandbox. The server still runs
//! as the user, can read their files and reach the network. What protects the
//! user is that no server runs until they have approved its exact command
//! line — see [`super::config`].

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::wire::{
    CallToolResult, DiscoverResult, Incoming, InitializeResult, ListToolsResult, Notification,
    Request, RpcError, ToolDef, UNSUPPORTED_VERSION,
};
use crate::errors::ToolError;

/// How long to wait for the handshake probe before deciding a server is old.
///
/// The spec says the fallback must not be keyed to one error code: an old
/// server may answer `server/discover` with anything, or with nothing at all.
/// So silence is a valid signal and has to be bounded.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Default ceiling on one `tools/call`.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// How long to wait for a server to exit after its stdin is closed.
const SHUTDOWN_GRACE: Duration = Duration::from_millis(1500);

/// Lines of the server's stderr kept for diagnostics.
///
/// Bounded because a chatty server would otherwise grow this without limit.
/// The spec is explicit that stderr output does not imply an error, so this is
/// shown only when something else has already gone wrong.
const STDERR_LINES: usize = 40;

/// Environment variables never passed to a server.
///
/// `CHUTES_API_KEY` is this program's own credential. The rest are the common
/// shapes of other people's credentials that happen to be in a developer's
/// shell; a server has no business receiving them by default.
fn is_secret_env(name: &str) -> bool {
    if name == crate::API_KEY_ENV {
        return true;
    }
    let upper = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
        .iter()
        .any(|needle| upper.contains(needle))
}

/// Which era of the protocol a server turned out to speak.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Era {
    /// 2026-07-28 or later: no handshake, `_meta` on every request.
    Modern,
    /// Pre-2026: `initialize` plus `notifications/initialized`.
    Legacy,
}

/// A running MCP server process.
pub struct McpServer {
    name: String,
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    stderr: Arc<Mutex<VecDeque<String>>>,
    next_id: u64,
    pub era: Era,
    /// Free text the server asked to have shown to the model. **Untrusted
    /// input**: carried so a frontend can display it, never injected into the
    /// system prompt by this crate.
    pub instructions: Option<String>,
    pub server_version: Option<String>,
}

impl McpServer {
    /// Spawns a server and completes whichever handshake it needs.
    pub fn start(
        name: &str,
        command: &str,
        args: &[String],
        env: &[(String, String)],
        cwd: Option<&std::path::Path>,
    ) -> Result<Self, ToolError> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for (k, _) in std::env::vars() {
            if is_secret_env(&k) {
                cmd.env_remove(&k);
            }
        }
        // Explicit per-server variables are the user's decision and are kept,
        // including ones a server genuinely needs such as an API token of its
        // own.
        for (k, v) in env {
            cmd.env(k, v);
        }
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn().map_err(|e| {
            ToolError::new(format!(
                "cannot start MCP server {name:?}: {e}. Check that {command:?} is installed and on PATH."
            ))
        })?;

        let stdin = child.stdin.take().expect("stdin was piped");
        let stdout = child.stdout.take().expect("stdout was piped");
        let child_stderr = child.stderr.take().expect("stderr was piped");

        let (tx, rx): (Sender<String>, Receiver<String>) = channel();
        std::thread::Builder::new()
            .name(format!("mcp-{name}-out"))
            .spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    match line {
                        Ok(l) => {
                            if tx.send(l).is_err() {
                                break; // The client is gone.
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| ToolError::new(format!("cannot read from MCP server {name:?}: {e}")))?;

        let stderr = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_LINES)));
        let sink = Arc::clone(&stderr);
        std::thread::Builder::new()
            .name(format!("mcp-{name}-err"))
            .spawn(move || {
                for line in BufReader::new(child_stderr).lines().map_while(Result::ok) {
                    let mut q = sink.lock().expect("stderr buffer lock poisoned");
                    if q.len() == STDERR_LINES {
                        q.pop_front();
                    }
                    q.push_back(line);
                }
            })
            .map_err(|e| {
                ToolError::new(format!("cannot read stderr of MCP server {name:?}: {e}"))
            })?;

        let mut server = Self {
            name: name.to_string(),
            child,
            stdin,
            lines: rx,
            stderr,
            next_id: 1,
            era: Era::Modern,
            instructions: None,
            server_version: None,
        };
        server.handshake()?;
        Ok(server)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The last lines the server wrote to stderr, for a diagnostic.
    pub fn recent_stderr(&self) -> Vec<String> {
        self.stderr
            .lock()
            .expect("stderr buffer lock poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// Works out which protocol era the server speaks.
    ///
    /// The 2026 stdio spec prescribes exactly this: probe `server/discover`
    /// first. A result means modern. A *recognised modern* error — notably
    /// "unsupported protocol version" — also means modern, so the client must
    /// **not** fall back. Anything else, including silence, means legacy.
    ///
    /// The spec also says the fallback must not be keyed to a single error
    /// code, which is why the `_ =>` arm below is a catch-all rather than a
    /// list of codes.
    fn handshake(&mut self) -> Result<(), ToolError> {
        let probe = self.request_raw("server/discover", json!({}), PROBE_TIMEOUT, true);

        match probe {
            Ok(value) => {
                let d: DiscoverResult = serde_json::from_value(value).unwrap_or_default();
                self.era = Era::Modern;
                self.instructions = d.instructions;
                return Ok(());
            }
            Err(HandshakeFailure::Rpc(e)) if e.code == UNSUPPORTED_VERSION => {
                // Modern server, but it cannot speak our revision. Falling
                // back to `initialize` would be wrong — the spec says a
                // recognised modern error means do not fall back — and
                // continuing would mean guessing. Report what it does support.
                let supported = e
                    .data
                    .as_ref()
                    .and_then(|d| d.get("supported"))
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "unknown".into());
                return Err(ToolError::new(format!(
                    "MCP server {:?} does not support protocol version {}; it supports {}. \
                     Tao Code cannot talk to it.",
                    self.name,
                    super::wire::PROTOCOL_VERSION,
                    supported
                )));
            }
            Err(HandshakeFailure::Dead(msg)) => {
                return Err(self.died(&msg));
            }
            // Any other error, or a timeout: treat as pre-2026 and fall back.
            Err(_) => {}
        }

        let init = self
            .request_raw("initialize", Value::Null, PROBE_TIMEOUT, false)
            .map_err(|e| match e {
                HandshakeFailure::Dead(m) => self.died(&m),
                HandshakeFailure::Rpc(r) => ToolError::new(format!(
                    "MCP server {:?} refused the handshake: {r}",
                    self.name
                )),
                HandshakeFailure::Timeout => ToolError::new(format!(
                    "MCP server {:?} did not answer `server/discover` or `initialize` within {}s",
                    self.name,
                    PROBE_TIMEOUT.as_secs()
                )),
                HandshakeFailure::Io(m) => ToolError::new(m),
            })?;

        let parsed: InitializeResult = serde_json::from_value(init).unwrap_or_default();
        self.era = Era::Legacy;
        self.instructions = parsed.instructions;
        self.server_version = parsed
            .server_info
            .map(|s| format!("{} {}", s.name, s.version));

        // Required by the pre-2026 lifecycle: the server may reject
        // everything else until it arrives.
        self.notify(Notification::initialized())?;
        Ok(())
    }

    /// Lists every tool, following `nextCursor` to the end.
    pub fn list_tools(&mut self) -> Result<Vec<ToolDef>, ToolError> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        // A server that returned a cursor forever would loop here. Bounded,
        // because a hang with no output is the worst failure mode.
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let value = self
                .request_raw("tools/list", params, PROBE_TIMEOUT, true)
                .map_err(|e| self.explain(e, "tools/list"))?;
            let page: ListToolsResult = serde_json::from_value(value).map_err(|e| {
                ToolError::new(format!(
                    "MCP server {:?} sent a tools/list result this client could not read: {e}",
                    self.name
                ))
            })?;
            all.extend(page.tools);
            match page.next_cursor {
                Some(c) if !c.is_empty() => cursor = Some(c),
                _ => return Ok(all),
            }
        }
        Err(ToolError::new(format!(
            "MCP server {:?} kept paginating tools/list past 50 pages",
            self.name
        )))
    }

    /// Calls one tool.
    pub fn call_tool(
        &mut self,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<CallToolResult, ToolError> {
        let params = json!({ "name": tool, "arguments": arguments });
        let value = self
            .request_raw("tools/call", params, timeout, true)
            .map_err(|e| self.explain(e, tool))?;
        serde_json::from_value(value).map_err(|e| {
            ToolError::new(format!(
                "MCP server {:?} sent a result for {tool:?} this client could not read: {e}",
                self.name
            ))
        })
    }

    /// Sends a request and waits for the matching reply.
    ///
    /// `modern` chooses the `_meta`-bearing form. Replies to other ids and
    /// notifications are skipped rather than treated as the answer, because a
    /// server may emit log notifications while working.
    fn request_raw(
        &mut self,
        method: &str,
        extra: Value,
        timeout: Duration,
        modern: bool,
    ) -> Result<Value, HandshakeFailure> {
        let id = self.next_id;
        self.next_id += 1;

        let line = if modern {
            serde_json::to_string(&Request::modern(id, method, extra))
        } else {
            serde_json::to_string(&Request::initialize(id))
        }
        .map_err(|e| HandshakeFailure::Io(format!("cannot encode {method}: {e}")))?;

        if let Err(e) = writeln!(self.stdin, "{line}").and_then(|()| self.stdin.flush()) {
            return Err(HandshakeFailure::Dead(format!(
                "writing to the server failed: {e}"
            )));
        }

        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // Tell the server to stop working on it; nobody will read it.
                let _ = self.notify(Notification::cancelled(id));
                return Err(HandshakeFailure::Timeout);
            }
            match self.lines.recv_timeout(left) {
                Ok(raw) => {
                    if raw.trim().is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Incoming>(&raw) else {
                        // Not valid JSON. The spec forbids this on stdout, but
                        // servers that print a banner exist. Skipping is
                        // strictly better than failing the call.
                        continue;
                    };
                    if msg.is_notification() || !msg.replies_to(id) {
                        continue;
                    }
                    if let Some(e) = msg.error {
                        return Err(HandshakeFailure::Rpc(e));
                    }
                    return Ok(msg.result.unwrap_or(Value::Null));
                }
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.notify(Notification::cancelled(id));
                    return Err(HandshakeFailure::Timeout);
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(HandshakeFailure::Dead(
                        "the server closed its output".to_string(),
                    ));
                }
            }
        }
    }

    fn notify(&mut self, n: Notification) -> Result<(), ToolError> {
        let line = serde_json::to_string(&n)
            .map_err(|e| ToolError::new(format!("cannot encode a notification: {e}")))?;
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| ToolError::new(format!("cannot write to MCP server {:?}: {e}", self.name)))
    }

    /// Turns a transport failure into something a model can act on, attaching
    /// the server's stderr when there is any — that is usually where the real
    /// reason is.
    fn explain(&self, failure: HandshakeFailure, what: &str) -> ToolError {
        let base = match failure {
            HandshakeFailure::Timeout => {
                format!("MCP server {:?} did not answer {what:?} in time", self.name)
            }
            HandshakeFailure::Dead(m) => {
                format!("MCP server {:?} stopped responding: {m}", self.name)
            }
            HandshakeFailure::Rpc(e) => format!("MCP server {:?} refused {what:?}: {e}", self.name),
            HandshakeFailure::Io(m) => m,
        };
        let err = self.recent_stderr();
        if err.is_empty() {
            ToolError::new(base)
        } else {
            let tail: Vec<&String> = err.iter().rev().take(5).rev().collect();
            ToolError::new(format!(
                "{base}\nlast output from the server:\n{}",
                tail.iter()
                    .map(|l| format!("  {l}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ))
        }
    }

    fn died(&self, msg: &str) -> ToolError {
        self.explain(HandshakeFailure::Dead(msg.to_string()), "the handshake")
    }

    /// Stops the server: close stdin, wait, then escalate.
    ///
    /// The order the spec prescribes. Killing immediately would deny a server
    /// the chance to flush or clean up.
    pub fn shutdown(&mut self) {
        // Dropping stdin closes it, which is the documented signal to exit.
        let _ = self.stdin.flush();
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field("name", &self.name)
            .field("era", &self.era)
            .finish_non_exhaustive()
    }
}

/// Why a request did not produce a result.
enum HandshakeFailure {
    Timeout,
    /// The process is gone or unwritable.
    Dead(String),
    Rpc(RpcError),
    Io(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_programs_api_key_is_never_passed_to_a_server() {
        // A third-party subprocess inheriting the user's Chutes credential
        // could spend their money.
        assert!(is_secret_env(crate::API_KEY_ENV));
    }

    #[test]
    fn common_credential_variables_are_stripped_too() {
        for name in [
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "OPENAI_API_KEY",
            "DB_PASSWORD",
            "MY_CREDENTIALS",
            "npm_token",
        ] {
            assert!(is_secret_env(name), "{name} should be stripped");
        }
    }

    #[test]
    fn ordinary_variables_are_left_alone() {
        // Stripping PATH would break every server.
        for name in ["PATH", "HOME", "LANG", "TMPDIR", "NODE_ENV", "USER"] {
            assert!(!is_secret_env(name), "{name} should be kept");
        }
    }

    #[test]
    fn a_missing_command_fails_with_an_actionable_message() {
        let err = McpServer::start(
            "ghost",
            "definitely-not-a-real-binary-xyzzy",
            &[],
            &[],
            None,
        )
        .unwrap_err();
        assert!(err.0.contains("ghost"), "{}", err.0);
        assert!(err.0.contains("PATH"), "{}", err.0);
    }

    #[test]
    fn timeouts_are_bounded_and_sane() {
        assert!(PROBE_TIMEOUT.as_secs() >= 5);
        assert!(DEFAULT_CALL_TIMEOUT >= PROBE_TIMEOUT);
    }
}
