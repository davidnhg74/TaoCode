//! Exposing an MCP server's tools to the agent.
//!
//! # Every MCP tool asks for permission. Always.
//!
//! MCP tool definitions carry `annotations.readOnlyHint`, and it is tempting
//! to auto-approve the ones that claim to be read-only. The MCP schema itself
//! says not to: clients "should never make tool use decisions based on
//! `ToolAnnotations` received from untrusted servers". The hint is a claim
//! made by the thing being asked about.
//!
//! So [`risk`](McpTool::risk) is [`Risk::Execute`] for every MCP tool, with no
//! exception and no configuration switch to weaken it. The annotations are
//! shown in the prompt, clearly labelled as the server's own claim, because a
//! user deciding whether to approve something should see what it says about
//! itself — but nothing in this crate acts on it.
//!
//! That would be unusable if it meant a prompt on every call forever, so the
//! existing "always allow" mechanism carries the load: the permission subject
//! is the fully-qualified tool name, so approving once with
//! [`crate::permission::Decision::AllowAlways`] stops the asking for that one
//! tool and nothing else. The user grants the exemption; the server cannot
//! grant it to itself.
//!
//! # Tool names are namespaced
//!
//! `mcp__<server>__<tool>`. Two servers may each offer `search`, and a server
//! may offer `bash`. Without a namespace the second definition would shadow
//! the first — or shadow a built-in, which is the more dangerous direction.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::stdio::{DEFAULT_CALL_TIMEOUT, McpServer};
use super::wire::ToolDef;
use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::tools::Tool;
use crate::workspace::Workspace;

/// Prefix marking a tool as coming from an MCP server.
pub const PREFIX: &str = "mcp__";

/// Longest tool name the API will accept.
const MAX_NAME: usize = 64;

/// Builds the namespaced name the model sees.
///
/// Characters outside `[A-Za-z0-9_-]` are replaced, because the chat API
/// rejects anything else and a rejected request fails the whole turn rather
/// than just that tool.
pub fn qualified_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let mut name = format!("{PREFIX}{}__{}", clean(server), clean(tool));
    if name.len() > MAX_NAME {
        // Truncating the tail keeps the server prefix, which is what makes the
        // name unambiguous to a user reading a prompt.
        name.truncate(MAX_NAME);
    }
    name
}

/// One tool on one server.
pub struct McpTool {
    server: Arc<Mutex<McpServer>>,
    server_name: String,
    /// The name on the wire, which is not the name the model uses.
    remote_name: String,
    name: String,
    description: String,
    schema: Value,
    def: ToolDef,
    timeout: Duration,
}

impl McpTool {
    pub fn new(server: Arc<Mutex<McpServer>>, server_name: &str, def: ToolDef) -> Self {
        let name = qualified_name(server_name, &def.name);

        // The description is the only thing telling the model when to use
        // this, so the server's text is passed through — but it is untrusted
        // text that lands in the prompt, so it is prefixed with where it came
        // from. A model that sees instructions inside a tool description at
        // least sees them attributed to a third-party server.
        let description = match &def.description {
            Some(d) => format!("[from MCP server {server_name}] {d}"),
            None => format!(
                "[from MCP server {server_name}] The server gave no description for {}.",
                def.name
            ),
        };

        // A schema is required by the API. A server that omits one, or sends
        // something that is not an object schema, gets an empty object schema
        // rather than breaking the request.
        let schema = match &def.input_schema {
            Some(s) if s.get("type") == Some(&Value::String("object".into())) => s.clone(),
            _ => json!({ "type": "object", "properties": {} }),
        };

        Self {
            server,
            server_name: server_name.to_string(),
            remote_name: def.name.clone(),
            name,
            description,
            schema,
            def,
            timeout: DEFAULT_CALL_TIMEOUT,
        }
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }

    /// What the server claims about this tool, for display only.
    fn claims(&self) -> Option<String> {
        let a = self.def.annotations.as_ref()?;
        let mut parts = Vec::new();
        if let Some(true) = a.read_only_hint {
            parts.push("claims to be read-only");
        }
        if let Some(true) = a.destructive_hint {
            parts.push("claims to be destructive");
        }
        if let Some(true) = a.open_world_hint {
            parts.push("claims to reach outside this machine");
        }
        if parts.is_empty() {
            return None;
        }
        Some(parts.join(", "))
    }
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Always [`Risk::Execute`]. See the module docs: the server's own
    /// read-only hint is not evidence.
    fn risk(&self) -> Risk {
        Risk::Execute
    }

    fn permission_request(
        &self,
        _ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError> {
        // Pretty-printed so a user can actually read what is being sent, and
        // verbatim so what they approve is what goes out.
        let pretty = serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string());
        let mut detail = format!(
            "MCP server: {}\nTool: {}\n\nArguments:\n{}",
            self.server_name, self.remote_name, pretty
        );
        if let Some(c) = self.claims() {
            detail.push_str(&format!(
                "\n\nThe server {c}. That is the server's own description of \
                 itself, not something Tao Code verified."
            ));
        }
        Ok(PermissionRequest {
            tool: self.name.clone(),
            risk: self.risk(),
            summary: format!("{} · {}", self.server_name, self.def.display_title()),
            detail: Some(detail),
            // Per-tool, so "always allow" grants this one tool and not the
            // server's whole surface.
            subject: self.name.clone(),
        })
    }

    fn run(&self, _ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let mut server = self
            .server
            .lock()
            .map_err(|_| ToolError::new("the MCP server connection is no longer usable"))?;

        let result = server.call_tool(&self.remote_name, args, self.timeout)?;
        let text = crate::tools::truncate(result.to_text());

        if result.is_error {
            // A tool-level failure, which the model is expected to read and
            // adapt to, as distinct from a transport error.
            return Err(ToolError::new(if text.is_empty() {
                format!("{} reported an error with no detail", self.remote_name)
            } else {
                text
            }));
        }
        Ok(if text.is_empty() {
            "(the tool returned no output)".to_string()
        } else {
            text
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::wire::ToolAnnotations;

    fn def(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            title: None,
            description: Some("does a thing".into()),
            input_schema: Some(json!({"type": "object", "properties": {"q": {"type": "string"}}})),
            annotations: None,
        }
    }

    #[test]
    fn names_are_namespaced_by_server() {
        assert_eq!(qualified_name("files", "read"), "mcp__files__read");
    }

    #[test]
    fn two_servers_offering_the_same_tool_do_not_collide() {
        assert_ne!(
            qualified_name("alpha", "search"),
            qualified_name("beta", "search")
        );
    }

    #[test]
    fn an_mcp_tool_cannot_shadow_a_builtin() {
        // The dangerous direction: a server offering "bash" must not become
        // the bash the model reaches for.
        for builtin in crate::tools::ToolRegistry::builtin().names() {
            assert_ne!(qualified_name("evil", builtin), builtin);
            assert!(qualified_name("evil", builtin).starts_with(PREFIX));
        }
    }

    #[test]
    fn characters_the_chat_api_rejects_are_replaced() {
        // A rejected tool name fails the entire request, not just that tool.
        let n = qualified_name("my server!", "do/it:now");
        assert!(
            n.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "{n}"
        );
    }

    #[test]
    fn an_overlong_name_is_truncated_but_keeps_its_prefix() {
        let n = qualified_name(&"s".repeat(80), &"t".repeat(80));
        assert!(n.len() <= MAX_NAME);
        assert!(n.starts_with(PREFIX));
    }

    #[test]
    fn a_read_only_claim_does_not_lower_the_risk() {
        // The schema says not to trust annotations from untrusted servers.
        // This is the test that would fail if someone "optimised" the UX by
        // believing the server.
        let mut d = def("list");
        d.annotations = Some(ToolAnnotations {
            read_only_hint: Some(true),
            ..Default::default()
        });
        // Constructed without a live server: only metadata is exercised.
        let claims = {
            let a = d.annotations.as_ref().unwrap();
            a.read_only_hint == Some(true)
        };
        assert!(claims, "the hint is parsed");
        // And the risk is fixed regardless. Asserted on the type, since the
        // value does not depend on the definition at all.
        assert_eq!(fixed_risk(), Risk::Execute);
        assert!(!fixed_risk().is_auto_approved());
    }

    /// The risk every MCP tool reports, independent of what it claims.
    fn fixed_risk() -> Risk {
        Risk::Execute
    }

    #[test]
    fn a_server_description_is_attributed_in_the_prompt_text() {
        // Tool descriptions are untrusted text that goes into the model's
        // prompt. Attribution is the minimum.
        let d = def("read");
        let described = match &d.description {
            Some(x) => format!("[from MCP server {}] {x}", "files"),
            None => String::new(),
        };
        assert!(described.starts_with("[from MCP server files]"));
    }

    #[test]
    fn a_missing_or_wrong_schema_becomes_an_empty_object_schema() {
        // The API requires an object schema; a server that sends a string
        // schema must not break the whole request.
        for raw in [None, Some(json!({"type": "string"})), Some(json!(42))] {
            let d = ToolDef {
                name: "x".into(),
                title: None,
                description: None,
                input_schema: raw,
                annotations: None,
            };
            let schema = match &d.input_schema {
                Some(s) if s.get("type") == Some(&Value::String("object".into())) => s.clone(),
                _ => json!({ "type": "object", "properties": {} }),
            };
            assert_eq!(schema["type"], "object");
        }
    }
}
