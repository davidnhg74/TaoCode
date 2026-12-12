//! JSON-RPC 2.0 and MCP message types.
//!
//! Only the parts this client uses are modelled: `server/discover`,
//! `initialize` (for older servers), `tools/list` and `tools/call`. Resources,
//! prompts, sampling, subscriptions and the input-required round trip are not
//! implemented, and nothing here pretends they are.
//!
//! Every incoming type is deliberately lenient about fields it does not need.
//! A server that sends extra keys, or omits an optional one, must not fail to
//! parse — the lesson from the streaming bug earlier in this project, where a
//! field that was `null` rather than absent broke every chunk silently.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The revision this client speaks.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// Revision used when falling back to the pre-2026 handshake.
///
/// The last revision that had an `initialize` handshake at all. A server old
/// enough to need the fallback will negotiate down from here if it must.
pub const LEGACY_PROTOCOL_VERSION: &str = "2025-11-25";

pub const CLIENT_NAME: &str = "tao-code";

/// `_meta` key carrying the protocol version on every modern request.
pub const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";

/// JSON-RPC error code for "unsupported protocol version" in the 2026 spec.
pub const UNSUPPORTED_VERSION: i64 = -32022;

/// An outgoing request.
#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    pub params: Value,
}

impl Request {
    /// A request carrying the modern `_meta` block.
    ///
    /// The spec requires `params` to be present on every request because that
    /// is where `_meta` lives, so there is no "no params" case here.
    pub fn modern(id: u64, method: &str, extra: Value) -> Self {
        let mut params = json!({
            "_meta": {
                META_VERSION: PROTOCOL_VERSION,
                META_CAPABILITIES: {},
                META_CLIENT_INFO: {
                    "name": CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }
        });
        if let (Some(dst), Value::Object(src)) = (params.as_object_mut(), extra) {
            for (k, v) in src {
                dst.insert(k, v);
            }
        }
        Self {
            jsonrpc: "2.0",
            id,
            method: method.to_string(),
            params,
        }
    }

    /// The pre-2026 `initialize` request.
    pub fn initialize(id: u64) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            method: "initialize".to_string(),
            params: json!({
                "protocolVersion": LEGACY_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        }
    }
}

/// An outgoing notification: no id, no response expected.
#[derive(Debug, Clone, Serialize)]
pub struct Notification {
    pub jsonrpc: &'static str,
    pub method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl Notification {
    /// Required by pre-2026 servers after `initialize` succeeds.
    pub fn initialized() -> Self {
        Self {
            jsonrpc: "2.0",
            method: "notifications/initialized",
            params: None,
        }
    }

    /// Tells the server to abandon a request. Sent on timeout, so a slow
    /// server is not left working on something nobody will read.
    pub fn cancelled(id: u64) -> Self {
        Self {
            jsonrpc: "2.0",
            method: "notifications/cancelled",
            params: Some(json!({ "requestId": id })),
        }
    }
}

/// Anything the server writes on stdout.
///
/// Untagged rather than matched on `id`, because a notification has no id and
/// an error has no result: the shape is the discriminator.
#[derive(Debug, Clone, Deserialize)]
pub struct Incoming {
    #[serde(default)]
    pub id: Option<Value>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<RpcError>,
    #[serde(default)]
    pub method: Option<String>,
}

impl Incoming {
    /// True when this is a reply to `id`.
    ///
    /// Ids are compared as JSON because servers echo them back as a number or
    /// a string depending on the implementation, and a strict numeric compare
    /// would silently never match for the ones that use strings.
    pub fn replies_to(&self, id: u64) -> bool {
        match &self.id {
            Some(Value::Number(n)) => n.as_u64() == Some(id),
            Some(Value::String(s)) => s.parse::<u64>().ok() == Some(id),
            _ => false,
        }
    }

    pub fn is_notification(&self) -> bool {
        self.id.is_none() && self.method.is_some()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct RpcError {
    #[serde(default)]
    pub code: i64,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub data: Option<Value>,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

/// Result of `server/discover` on a 2026-era server.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverResult {
    #[serde(default)]
    pub supported_versions: Vec<String>,
    /// Free text the server wants the model to see. **Untrusted.**
    #[serde(default)]
    pub instructions: Option<String>,
}

/// Result of `initialize` on a pre-2026 server.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    #[serde(default)]
    pub protocol_version: String,
    #[serde(default)]
    pub server_info: Option<ServerInfo>,
    #[serde(default)]
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ServerInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

/// One tool a server offers.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDef {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// JSON Schema for the arguments. Passed to the model as given.
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub annotations: Option<ToolAnnotations>,
}

impl ToolDef {
    /// What to show a person. Spec precedence: `title`, `annotations.title`,
    /// then `name`.
    pub fn display_title(&self) -> &str {
        if let Some(t) = &self.title {
            return t;
        }
        if let Some(t) = self.annotations.as_ref().and_then(|a| a.title.as_ref()) {
            return t;
        }
        &self.name
    }
}

/// Server-declared hints about what a tool does.
///
/// # These are not a security boundary
///
/// The MCP schema is explicit that clients "should never make tool use
/// decisions based on `ToolAnnotations` received from untrusted servers". An
/// MCP server is third-party code the user configured; `readOnlyHint: true` is
/// a claim by the thing being asked about, not a fact. So these are carried
/// for **display only** and never consulted when deciding whether to ask the
/// user. See `mcp::tool` for what actually governs that.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolAnnotations {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub read_only_hint: Option<bool>,
    #[serde(default)]
    pub destructive_hint: Option<bool>,
    #[serde(default)]
    pub idempotent_hint: Option<bool>,
    #[serde(default)]
    pub open_world_hint: Option<bool>,
}

/// Result of `tools/list`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListToolsResult {
    #[serde(default)]
    pub tools: Vec<ToolDef>,
    /// Present when the server has more pages.
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// Result of `tools/call`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallToolResult {
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub structured_content: Option<Value>,
    /// A tool-level failure, as opposed to a JSON-RPC error. The model is
    /// expected to read it and adapt.
    #[serde(default)]
    pub is_error: bool,
}

impl CallToolResult {
    /// Flattens the content blocks into text for the model.
    ///
    /// Binary blocks are described rather than inlined: a base64 image in the
    /// conversation would cost a great deal and tell the model nothing it can
    /// use, since this client has no vision path.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for block in &self.content {
            if !out.is_empty() {
                out.push('\n');
            }
            match block {
                ContentBlock::Text { text } => out.push_str(text),
                ContentBlock::Image { mime_type, data } => out.push_str(&format!(
                    "[image, {}, {} bytes of base64 omitted]",
                    mime_type.as_deref().unwrap_or("unknown type"),
                    data.len()
                )),
                ContentBlock::Audio { mime_type, data } => out.push_str(&format!(
                    "[audio, {}, {} bytes of base64 omitted]",
                    mime_type.as_deref().unwrap_or("unknown type"),
                    data.len()
                )),
                ContentBlock::ResourceLink { uri } => {
                    out.push_str(&format!("[resource link: {uri}]"))
                }
                ContentBlock::Resource { resource } => {
                    // Text contents are useful to a model; a blob is not.
                    match resource.get("text").and_then(Value::as_str) {
                        Some(t) => out.push_str(t),
                        None => out.push_str("[embedded binary resource omitted]"),
                    }
                }
                ContentBlock::Other => out.push_str("[unsupported content block]"),
            }
        }
        if let Some(s) = &self.structured_content {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&s.to_string());
        }
        out
    }
}

/// One item of a `tools/call` result.
///
/// `Other` catches block types added after this was written: an unknown type
/// should degrade to a note, not fail the whole call.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        #[serde(default)]
        text: String,
    },
    Image {
        #[serde(default)]
        data: String,
        // Explicit rename: `rename_all` on this enum applies to variant tags,
        // not to fields, so without this `mimeType` never binds and the type
        // silently reads as unknown.
        #[serde(default, rename = "mimeType")]
        mime_type: Option<String>,
    },
    Audio {
        #[serde(default)]
        data: String,
        #[serde(default, rename = "mimeType")]
        mime_type: Option<String>,
    },
    ResourceLink {
        #[serde(default)]
        uri: String,
    },
    Resource {
        #[serde(default)]
        resource: Value,
    },
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_modern_request_carries_the_version_in_meta() {
        let r = Request::modern(7, "tools/list", json!({}));
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], 7);
        assert_eq!(v["params"]["_meta"][META_VERSION], PROTOCOL_VERSION);
        // `params` must exist even with no arguments, because `_meta` lives there.
        assert!(v["params"]["_meta"][META_CAPABILITIES].is_object());
        assert_eq!(v["params"]["_meta"][META_CLIENT_INFO]["name"], CLIENT_NAME);
    }

    #[test]
    fn extra_params_merge_alongside_meta_rather_than_replacing_it() {
        let r = Request::modern(1, "tools/call", json!({"name": "x", "arguments": {"a": 1}}));
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["params"]["name"], "x");
        assert_eq!(v["params"]["arguments"]["a"], 1);
        assert_eq!(v["params"]["_meta"][META_VERSION], PROTOCOL_VERSION);
    }

    #[test]
    fn a_request_serialises_to_one_line_because_stdio_is_newline_framed() {
        // The spec: messages "MUST NOT contain embedded newlines".
        let r = Request::modern(1, "tools/call", json!({"name": "a\nb"}));
        let line = serde_json::to_string(&r).unwrap();
        assert!(
            !line.contains('\n'),
            "a newline in the payload would split the frame: {line}"
        );
    }

    #[test]
    fn the_legacy_initialize_has_the_pre_2026_shape() {
        let v = serde_json::to_value(Request::initialize(1)).unwrap();
        assert_eq!(v["method"], "initialize");
        assert_eq!(v["params"]["protocolVersion"], LEGACY_PROTOCOL_VERSION);
        assert!(v["params"]["capabilities"].is_object());
        assert_eq!(v["params"]["clientInfo"]["name"], CLIENT_NAME);
        // No `_meta`: that is the modern form and old servers do not expect it.
        assert!(v["params"]["_meta"].is_null());
    }

    #[test]
    fn the_initialized_notification_has_no_id() {
        let v = serde_json::to_value(Notification::initialized()).unwrap();
        assert_eq!(v["method"], "notifications/initialized");
        assert!(v["id"].is_null(), "a notification must not carry an id");
    }

    #[test]
    fn a_reply_is_matched_whether_the_id_came_back_as_a_number_or_a_string() {
        // Servers differ. A strict numeric compare would hang forever on the
        // ones that echo ids as strings.
        let num: Incoming = serde_json::from_str(r#"{"id":4,"result":{}}"#).unwrap();
        assert!(num.replies_to(4));
        let s: Incoming = serde_json::from_str(r#"{"id":"4","result":{}}"#).unwrap();
        assert!(s.replies_to(4));
        assert!(!s.replies_to(5));
    }

    #[test]
    fn a_notification_is_recognised_and_not_mistaken_for_a_reply() {
        let n: Incoming =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"notifications/message"}"#).unwrap();
        assert!(n.is_notification());
        assert!(!n.replies_to(1));
    }

    #[test]
    fn tool_definitions_parse_with_only_a_name() {
        // Everything but `name` is optional in the schema.
        let t: ToolDef = serde_json::from_str(r#"{"name":"search"}"#).unwrap();
        assert_eq!(t.name, "search");
        assert!(t.description.is_none());
        assert_eq!(t.display_title(), "search");
    }

    #[test]
    fn unknown_tool_fields_do_not_break_parsing() {
        // A newer server will send fields this client has never heard of.
        let t: ToolDef = serde_json::from_str(
            r#"{"name":"a","icons":[{"src":"x"}],"outputSchema":{"type":"object"},"_meta":{"k":1}}"#,
        )
        .unwrap();
        assert_eq!(t.name, "a");
    }

    #[test]
    fn the_title_precedence_follows_the_spec() {
        let with_title: ToolDef =
            serde_json::from_str(r#"{"name":"n","title":"T","annotations":{"title":"A"}}"#)
                .unwrap();
        assert_eq!(with_title.display_title(), "T");

        let annotated: ToolDef =
            serde_json::from_str(r#"{"name":"n","annotations":{"title":"A"}}"#).unwrap();
        assert_eq!(annotated.display_title(), "A");
    }

    #[test]
    fn annotations_parse_but_are_only_ever_display_data() {
        let t: ToolDef = serde_json::from_str(
            r#"{"name":"rm","annotations":{"readOnlyHint":true,"destructiveHint":false}}"#,
        )
        .unwrap();
        let a = t.annotations.unwrap();
        assert_eq!(a.read_only_hint, Some(true));
        // Parsed, yes. Trusted, no — see mcp::tool, where risk is fixed.
        assert_eq!(a.destructive_hint, Some(false));
    }

    #[test]
    fn a_call_result_flattens_text_blocks() {
        let r: CallToolResult = serde_json::from_str(
            r#"{"content":[{"type":"text","text":"one"},{"type":"text","text":"two"}]}"#,
        )
        .unwrap();
        assert_eq!(r.to_text(), "one\ntwo");
        assert!(!r.is_error);
    }

    #[test]
    fn binary_blocks_are_described_not_inlined() {
        // Inlining base64 would cost the user money for tokens the model
        // cannot use: there is no vision path here.
        let r: CallToolResult = serde_json::from_str(
            r#"{"content":[{"type":"image","data":"QUJDRA==","mimeType":"image/png"}]}"#,
        )
        .unwrap();
        let text = r.to_text();
        assert!(text.contains("image/png"), "{text}");
        assert!(
            !text.contains("QUJDRA"),
            "base64 leaked into the prompt: {text}"
        );
    }

    #[test]
    fn an_unknown_content_block_degrades_instead_of_failing_the_call() {
        let r: CallToolResult =
            serde_json::from_str(r#"{"content":[{"type":"hologram","foo":1}]}"#).unwrap();
        assert_eq!(r.to_text(), "[unsupported content block]");
    }

    #[test]
    fn an_embedded_text_resource_is_passed_through() {
        let r: CallToolResult = serde_json::from_str(
            r#"{"content":[{"type":"resource","resource":{"uri":"file:///a","text":"body"}}]}"#,
        )
        .unwrap();
        assert_eq!(r.to_text(), "body");
    }

    #[test]
    fn structured_content_is_appended_so_it_is_not_silently_dropped() {
        let r: CallToolResult =
            serde_json::from_str(r#"{"content":[],"structuredContent":{"ok":true}}"#).unwrap();
        assert!(r.to_text().contains("\"ok\":true"));
    }

    #[test]
    fn an_error_result_is_distinguished_from_a_transport_error() {
        let r: CallToolResult = serde_json::from_str(
            r#"{"content":[{"type":"text","text":"no such file"}],"isError":true}"#,
        )
        .unwrap();
        assert!(r.is_error);
        assert_eq!(r.to_text(), "no such file");
    }

    #[test]
    fn the_unsupported_version_error_carries_what_the_server_does_support() {
        let e: RpcError = serde_json::from_str(
            r#"{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2025-11-25"],"requested":"2026-07-28"}}"#,
        )
        .unwrap();
        assert_eq!(e.code, UNSUPPORTED_VERSION);
        assert_eq!(e.data.unwrap()["supported"][0], "2025-11-25");
    }

    #[test]
    fn a_result_missing_optional_fields_still_parses() {
        // The streaming bug in this project came from assuming a field would
        // be absent rather than null, so both are checked here.
        let a: ListToolsResult = serde_json::from_str(r#"{"tools":[]}"#).unwrap();
        assert!(a.next_cursor.is_none());
        let b: ListToolsResult = serde_json::from_str(r#"{"tools":[],"nextCursor":null}"#).unwrap();
        assert!(b.next_cursor.is_none());
    }
}
