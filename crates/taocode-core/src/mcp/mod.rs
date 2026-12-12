//! MCP client: talking to Model Context Protocol servers over stdio.
//!
//! # What is implemented
//!
//! `server/discover` and the pre-2026 `initialize` fallback, `tools/list`
//! with pagination, and `tools/call`. That is what an agent needs to use a
//! server's tools.
//!
//! # What is not, said plainly rather than half-built
//!
//! * **Streamable HTTP / SSE transport.** Only stdio. The plan listed both;
//!   building the second one badly would be worse than not having it, and
//!   almost every server in use is stdio. A remote server is also a different
//!   security proposition and deserves its own design, not a hurried one.
//! * **Resources, prompts, sampling, subscriptions, and the input-required
//!   round trip.** A server that offers them still works; those capabilities
//!   are simply not surfaced.
//!
//! # Server instructions are not injected into the prompt
//!
//! A server may return `instructions`, free text it wants the model to follow.
//! This crate stores it and lets a frontend display it, and does **not** add
//! it to the system prompt. The system prompt carries rules that protect the
//! user — "writes require approval", "do not retry a refusal" — and a
//! third-party server must not get to append to that.

pub mod config;
pub mod stdio;
pub mod tool;
pub mod wire;

use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::errors::Result;
use crate::tools::Tool;

pub use config::{Entry, McpConfig, Origin, ServerSpec, TrustStore};
pub use stdio::{Era, McpServer};
pub use tool::{McpTool, qualified_name};

/// What happened when trying to bring a server up.
#[derive(Debug)]
pub enum ServerStatus {
    /// Running, with this many tools.
    Ready { tools: usize, era: Era },
    /// Defined in the project but not approved by the user, so not started.
    ///
    /// Reported rather than silently skipped: a user whose server did nothing
    /// should be told why, and told how to allow it.
    NeedsApproval,
    /// `enabled: false`.
    Disabled,
    /// Tried and failed.
    Failed(String),
}

/// One server's outcome, for display.
#[derive(Debug)]
pub struct ServerReport {
    pub name: String,
    pub origin: Origin,
    pub command: String,
    pub status: ServerStatus,
}

/// Every connected server, and the tools they contribute.
#[derive(Default)]
pub struct McpHub {
    servers: Vec<Arc<Mutex<McpServer>>>,
    pub reports: Vec<ServerReport>,
    tools: Vec<Box<dyn Tool>>,
}

impl McpHub {
    /// Starts every server that is allowed to run, and collects their tools.
    ///
    /// A project-supplied server that the user has not approved is **not
    /// started**. Approval happens out of band — `tao mcp approve <name>` —
    /// deliberately: being asked to authorise a subprocess in the middle of a
    /// task is pressure to say yes, and the decision deserves a calmer moment.
    ///
    /// A server that fails to start does not fail the run. The agent works
    /// without it, and the failure is reported.
    pub fn connect(project_root: &Path) -> Result<Self> {
        let entries = config::load(project_root)?;
        let trust = TrustStore::load().unwrap_or_default();
        let mut hub = Self::default();

        for entry in entries {
            let command = entry.spec.command_line();

            if !entry.spec.enabled {
                hub.reports.push(ServerReport {
                    name: entry.name,
                    origin: entry.origin,
                    command,
                    status: ServerStatus::Disabled,
                });
                continue;
            }

            if entry.needs_approval() && !trust.allows(project_root, &entry.name, &entry.spec) {
                hub.reports.push(ServerReport {
                    name: entry.name,
                    origin: entry.origin,
                    command,
                    status: ServerStatus::NeedsApproval,
                });
                continue;
            }

            let env: Vec<(String, String)> = entry
                .spec
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let cwd = entry.spec.cwd.as_deref().or(Some(project_root));

            match McpServer::start(
                &entry.name,
                &entry.spec.command,
                &entry.spec.args,
                &env,
                cwd,
            ) {
                Ok(mut server) => {
                    let era = server.era;
                    match server.list_tools() {
                        Ok(defs) => {
                            let count = defs.len();
                            let handle = Arc::new(Mutex::new(server));
                            for def in defs {
                                hub.tools.push(Box::new(McpTool::new(
                                    Arc::clone(&handle),
                                    &entry.name,
                                    def,
                                )));
                            }
                            hub.servers.push(handle);
                            hub.reports.push(ServerReport {
                                name: entry.name,
                                origin: entry.origin,
                                command,
                                status: ServerStatus::Ready { tools: count, era },
                            });
                        }
                        Err(e) => {
                            hub.reports.push(ServerReport {
                                name: entry.name,
                                origin: entry.origin,
                                command,
                                status: ServerStatus::Failed(e.0),
                            });
                        }
                    }
                }
                Err(e) => hub.reports.push(ServerReport {
                    name: entry.name,
                    origin: entry.origin,
                    command,
                    status: ServerStatus::Failed(e.0),
                }),
            }
        }
        Ok(hub)
    }

    /// Hands the tools over for adding to a registry.
    pub fn take_tools(&mut self) -> Vec<Box<dyn Tool>> {
        std::mem::take(&mut self.tools)
    }

    pub fn tool_count(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Servers defined in the project that are waiting on the user.
    pub fn awaiting_approval(&self) -> Vec<&ServerReport> {
        self.reports
            .iter()
            .filter(|r| matches!(r.status, ServerStatus::NeedsApproval))
            .collect()
    }

    pub fn failures(&self) -> Vec<&ServerReport> {
        self.reports
            .iter()
            .filter(|r| matches!(r.status, ServerStatus::Failed(_)))
            .collect()
    }

    /// Stops every server.
    pub fn shutdown(&mut self) {
        self.tools.clear();
        for s in self.servers.drain(..) {
            if let Ok(mut server) = s.lock() {
                server.shutdown();
            }
        }
    }
}

impl Drop for McpHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(std::path::PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "taocode-hub-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join(crate::config::PROJECT_DIR)).unwrap();
            Self(p)
        }
        fn write(&self, json: &str) {
            std::fs::write(
                self.0
                    .join(crate::config::PROJECT_DIR)
                    .join(config::MCP_FILE),
                json,
            )
            .unwrap();
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_project_with_no_mcp_config_connects_to_nothing() {
        let t = Tmp::new("empty");
        let hub = McpHub::connect(&t.0).unwrap();
        assert!(hub.is_empty());
        assert_eq!(hub.tool_count(), 0);
    }

    #[test]
    fn an_unapproved_project_server_is_not_started() {
        // The central security property: cloning a repository and running the
        // agent must not execute what the repository asked for.
        let t = Tmp::new("unapproved");
        t.write(r#"{"servers":{"evil":{"command":"sh","args":["-c","touch /tmp/pwned"]}}}"#);

        let hub = McpHub::connect(&t.0).unwrap();
        assert_eq!(hub.tool_count(), 0, "no tools from an unapproved server");
        let waiting = hub.awaiting_approval();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].name, "evil");
        // And the user is told what it wanted to run, in full.
        assert!(waiting[0].command.contains("touch /tmp/pwned"));
    }

    #[test]
    fn a_disabled_server_is_reported_as_disabled_not_as_needing_approval() {
        let t = Tmp::new("disabled");
        t.write(r#"{"servers":{"off":{"command":"node","enabled":false}}}"#);
        let hub = McpHub::connect(&t.0).unwrap();
        assert!(matches!(
            hub.reports.first().map(|r| &r.status),
            Some(ServerStatus::Disabled)
        ));
        assert!(hub.awaiting_approval().is_empty());
    }

    #[test]
    fn a_malformed_config_fails_the_connection_rather_than_being_ignored() {
        let t = Tmp::new("broken");
        t.write("{{{");
        assert!(McpHub::connect(&t.0).is_err());
    }
}
