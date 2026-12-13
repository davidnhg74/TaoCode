//! The tools the agent can call, and the registry that dispatches them.
//!
//! # Why the trait is synchronous
//!
//! Every tool here is blocking work — file I/O or a subprocess — and `async fn`
//! in a trait is not dyn-compatible, so a `Box<dyn Tool>` registry would need
//! boxed futures or an `async_trait` dependency. Both buy complexity and
//! nothing else. The agent loop calls [`ToolRegistry::run`] inside
//! `spawn_blocking`, which is where this kind of work belongs anyway.
//!
//! # Errors are messages to a model, not to a programmer
//!
//! A tool failure is normal operation: the model asked for a file that is not
//! there, or an `old_string` that does not match. [`ToolError`] text is fed
//! straight back into the conversation, so it is written to tell the model
//! what to do differently — "read the file again", "include more context" —
//! rather than to describe an internal state. The Phase 0 gate showed models
//! recovering from exactly these messages.
//!
//! # Output is truncated
//!
//! Tool output becomes input tokens on every subsequent turn, so an unbounded
//! `cat` of a large file is a cost and a context-window problem, not just a
//! display one. Every tool truncates and says so.

pub mod fs;
pub mod git;
pub mod plan;
pub mod search;
pub mod shell;
pub mod task;

use serde_json::Value;

use crate::errors::ToolError;
use crate::permission::{PermissionRequest, Risk};
use crate::wire::ToolSpec;
use crate::workspace::Workspace;

/// Largest tool result handed back to the model, in bytes.
///
/// Generous enough for a real source file, small enough that one stray
/// `find /` cannot blow out the context window or the bill.
pub const MAX_OUTPUT: usize = 30_000;

/// A capability the model can invoke.
pub trait Tool: Send + Sync {
    /// Name as the model sees it. Must be stable: it appears in saved
    /// permission rules.
    ///
    /// `&str` rather than `&'static str` because MCP tool names are
    /// discovered from a server at runtime. The alternative was leaking them
    /// to fake a `'static` lifetime, which is a worse trade than a borrow.
    fn name(&self) -> &str;

    /// Shown to the model. This is prompt engineering, not documentation —
    /// it is the only thing telling the model when to reach for this tool.
    fn description(&self) -> &str;

    /// JSON Schema for the arguments object.
    fn schema(&self) -> Value;

    fn risk(&self) -> Risk;

    /// Describe what this call would do, for a permission prompt.
    ///
    /// Called before [`run`](Tool::run), and allowed to fail: an invalid path
    /// should be rejected before a user is asked to approve it.
    fn permission_request(
        &self,
        ws: &Workspace,
        args: &Value,
    ) -> Result<PermissionRequest, ToolError>;

    /// Do the thing. The returned string goes to the model verbatim.
    fn run(&self, ws: &Workspace, args: &Value) -> Result<String, ToolError>;

    /// The wire form offered to the model.
    fn spec(&self) -> ToolSpec {
        ToolSpec::function(self.name(), self.description(), self.schema())
    }
}

/// The set of tools available in a session.
pub struct ToolRegistry {
    tools: Vec<Box<dyn Tool>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.names())
            .finish()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ToolRegistry {
    /// The built-in tools, in the order the model sees them.
    ///
    /// Read-only tools come first. Models weight earlier items in a tool list,
    /// and nudging toward "look before you leap" is free here.
    pub fn builtin() -> Self {
        Self {
            tools: vec![
                Box::new(fs::ReadFile),
                Box::new(fs::ListDir),
                Box::new(search::Glob),
                Box::new(search::Grep),
                Box::new(git::GitStatus),
                Box::new(git::GitDiff),
                Box::new(git::GitLog),
                Box::new(fs::EditFile),
                Box::new(fs::WriteFile),
                Box::new(git::GitCommit),
                Box::new(shell::Bash),
            ],
        }
    }

    pub fn empty() -> Self {
        Self { tools: Vec::new() }
    }

    /// Consumes the registry, yielding its tools.
    pub fn into_tools(self) -> Vec<Box<dyn Tool>> {
        self.tools
    }

    pub fn add(&mut self, tool: Box<dyn Tool>) {
        self.tools.push(tool);
    }

    pub fn names(&self) -> Vec<&str> {
        self.tools.iter().map(|t| t.name()).collect()
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools
            .iter()
            .find(|t| t.name() == name)
            .map(AsRef::as_ref)
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec()).collect()
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Parse a model-supplied arguments string for `name`.
    ///
    /// Separate from [`run`](Self::run) because a parse failure and a tool
    /// failure need different messages, and both are recoverable.
    pub fn parse_args(&self, name: &str, raw: &str) -> Result<Value, ToolError> {
        if self.get(name).is_none() {
            return Err(ToolError::new(format!(
                "no tool named {name:?}. Available tools: {}",
                self.names().join(", ")
            )));
        }
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        let parsed: Value = serde_json::from_str(raw).map_err(|e| {
            ToolError::new(format!(
                "your arguments were not valid JSON ({e}). Send a JSON object \
                 matching the tool's schema."
            ))
        })?;
        if !parsed.is_object() {
            return Err(ToolError::new(
                "arguments must be a JSON object, not a bare value or array".to_string(),
            ));
        }
        Ok(parsed)
    }

    /// Run a tool, truncating oversized output.
    ///
    /// Does **not** check permissions: the agent loop does that between
    /// [`Tool::permission_request`] and here, because only it can reach a user.
    /// Calling this directly bypasses the prompt.
    pub fn run(&self, name: &str, ws: &Workspace, args: &Value) -> Result<String, ToolError> {
        let tool = self.get(name).ok_or_else(|| {
            ToolError::new(format!(
                "no tool named {name:?}. Available tools: {}",
                self.names().join(", ")
            ))
        })?;
        // Errors are capped too. A failure message can carry output with it —
        // the shell tool puts a killed command's partial output in its error —
        // and that path would otherwise bypass the cap entirely.
        let out = tool
            .run(ws, args)
            .map_err(|e| ToolError::new(truncate(e.0)))?;
        Ok(truncate(out))
    }
}

/// Clamp tool output, telling the model that is what happened.
///
/// The notice matters: silently truncating teaches a model that it has seen a
/// whole file when it has not, and it will then confidently edit the part it
/// cannot see.
pub fn truncate(mut s: String) -> String {
    if s.len() <= MAX_OUTPUT {
        return s;
    }
    // Cut on a char boundary.
    let mut end = MAX_OUTPUT;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let dropped = s.len() - end;
    s.truncate(end);
    s.push_str(&format!(
        "\n\n[... truncated: {dropped} more bytes. Narrow your request \
         (a smaller directory, a more specific pattern) to see the rest.]"
    ));
    s
}

// --- argument helpers ------------------------------------------------------

/// Required string argument.
pub(crate) fn req_str(args: &Value, key: &str) -> Result<String, ToolError> {
    match args.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Err(ToolError::new(format!(
            "{key:?} must be a string, got {}",
            type_name(other)
        ))),
        None => Err(ToolError::new(format!("missing required argument {key:?}"))),
    }
}

/// Optional string argument.
pub(crate) fn opt_str(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(ToolError::new(format!(
            "{key:?} must be a string, got {}",
            type_name(other)
        ))),
    }
}

/// Optional boolean argument.
pub(crate) fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        // Models do send "true". Accepting it costs nothing and avoids a
        // pointless recovery round-trip.
        Some(Value::String(s)) if s == "true" => Ok(Some(true)),
        Some(Value::String(s)) if s == "false" => Ok(Some(false)),
        Some(other) => Err(ToolError::new(format!(
            "{key:?} must be a boolean, got {}",
            type_name(other)
        ))),
    }
}

/// Optional non-negative integer argument.
pub(crate) fn opt_u64(args: &Value, key: &str) -> Result<Option<u64>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| ToolError::new(format!("{key:?} must be a non-negative integer"))),
        // Models send "120" for integer fields often enough to accept it.
        Some(Value::String(s)) => s
            .trim()
            .parse::<u64>()
            .map(Some)
            .map_err(|_| ToolError::new(format!("{key:?} must be an integer, got {s:?}"))),
        Some(other) => Err(ToolError::new(format!(
            "{key:?} must be an integer, got {}",
            type_name(other)
        ))),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builtin_registry_exposes_the_expected_tools() {
        let r = ToolRegistry::builtin();
        let mut names = r.names();
        names.sort_unstable();
        assert_eq!(
            names,
            vec![
                "bash",
                "edit_file",
                "git_commit",
                "git_diff",
                "git_log",
                "git_status",
                "glob",
                "grep",
                "list_dir",
                "read_file",
                "write_file"
            ]
        );
    }

    #[test]
    fn read_only_tools_are_offered_first() {
        // Models weight earlier tools; "look before you leap" is free ordering.
        let r = ToolRegistry::builtin();
        let names = r.names();
        assert_eq!(names[0], "read_file");
        assert_eq!(*names.last().unwrap(), "bash");
    }

    #[test]
    fn no_writing_tool_is_offered_before_every_reading_one() {
        // The ordering above is a property, not a coincidence of two
        // endpoints: adding a tool in the wrong place should fail here.
        let r = ToolRegistry::builtin();
        let first_write = r
            .tools
            .iter()
            .position(|t| !t.risk().is_auto_approved())
            .expect("there is at least one writing tool");
        let last_read = r
            .tools
            .iter()
            .rposition(|t| t.risk().is_auto_approved())
            .expect("there is at least one reading tool");
        assert!(
            last_read < first_write,
            "reading tools must all come before writing ones; got {:?}",
            r.names()
        );
    }

    #[test]
    fn every_tool_has_an_object_schema_and_a_description() {
        for t in ToolRegistry::builtin().tools {
            let s = t.schema();
            assert_eq!(s["type"], "object", "{} schema must be an object", t.name());
            assert!(
                s.get("properties").is_some(),
                "{} needs properties",
                t.name()
            );
            assert!(
                !t.description().is_empty(),
                "{} needs a description",
                t.name()
            );
        }
    }

    #[test]
    fn specs_are_well_formed_for_the_wire() {
        let specs = ToolRegistry::builtin().specs();
        assert_eq!(specs.len(), 11);
        let json = serde_json::to_value(&specs).unwrap();
        for s in json.as_array().unwrap() {
            assert_eq!(s["type"], "function");
            assert!(s["function"]["name"].is_string());
            assert!(s["function"]["parameters"]["type"] == "object");
        }
    }

    #[test]
    fn risk_levels_match_what_the_tools_actually_do() {
        let r = ToolRegistry::builtin();
        assert_eq!(r.get("read_file").unwrap().risk(), Risk::Read);
        assert_eq!(r.get("list_dir").unwrap().risk(), Risk::Read);
        assert_eq!(r.get("glob").unwrap().risk(), Risk::Read);
        assert_eq!(r.get("grep").unwrap().risk(), Risk::Read);
        assert_eq!(r.get("edit_file").unwrap().risk(), Risk::Write);
        assert_eq!(r.get("write_file").unwrap().risk(), Risk::Write);
        assert_eq!(r.get("bash").unwrap().risk(), Risk::Execute);
    }

    #[test]
    fn unknown_tool_names_list_the_real_ones() {
        let r = ToolRegistry::builtin();
        let e = r.parse_args("nope", "{}").unwrap_err().to_string();
        assert!(e.contains("no tool named"), "{e}");
        assert!(
            e.contains("read_file"),
            "error should list available tools: {e}"
        );
    }

    #[test]
    fn malformed_json_arguments_give_a_recoverable_message() {
        let r = ToolRegistry::builtin();
        let e = r
            .parse_args("read_file", "{not json")
            .unwrap_err()
            .to_string();
        assert!(e.contains("not valid JSON"), "{e}");
        assert!(
            e.contains("schema"),
            "should tell the model what to do: {e}"
        );
    }

    #[test]
    fn empty_arguments_parse_as_an_empty_object() {
        let r = ToolRegistry::builtin();
        assert_eq!(r.parse_args("read_file", "").unwrap(), json!({}));
        assert_eq!(r.parse_args("read_file", "  ").unwrap(), json!({}));
    }

    #[test]
    fn non_object_arguments_are_refused() {
        let r = ToolRegistry::builtin();
        assert!(r.parse_args("read_file", "[1,2]").is_err());
        assert!(r.parse_args("read_file", "\"hi\"").is_err());
    }

    #[test]
    fn required_string_argument_errors_name_the_key() {
        let e = req_str(&json!({}), "path").unwrap_err().to_string();
        assert!(
            e.contains("missing required argument") && e.contains("path"),
            "{e}"
        );
        let e = req_str(&json!({"path": 7}), "path")
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("must be a string") && e.contains("a number"),
            "{e}"
        );
    }

    #[test]
    fn optional_arguments_tolerate_absence_and_null() {
        assert_eq!(opt_str(&json!({}), "x").unwrap(), None);
        assert_eq!(opt_str(&json!({"x": null}), "x").unwrap(), None);
        assert_eq!(opt_str(&json!({"x": "v"}), "x").unwrap(), Some("v".into()));
    }

    #[test]
    fn stringly_typed_booleans_are_accepted() {
        // Models emit "true" often enough that refusing costs a round-trip.
        assert_eq!(opt_bool(&json!({"x": "true"}), "x").unwrap(), Some(true));
        assert_eq!(opt_bool(&json!({"x": false}), "x").unwrap(), Some(false));
        assert!(opt_bool(&json!({"x": 1}), "x").is_err());
    }

    #[test]
    fn an_oversized_error_is_truncated_too() {
        // The shell tool reports a killed command's partial output inside its
        // error. That text reaches the model exactly like a success would, so
        // it has to obey the same cap.
        let dir = std::env::temp_dir().join(format!("taocode-errcap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ws = crate::workspace::Workspace::new(&dir).unwrap();
        let reg = ToolRegistry::builtin();
        let e = reg
            .run(
                "bash",
                &ws,
                &json!({
                    "command": "head -c 1048576 /dev/zero | tr '\\0' 'z'; sleep 30",
                    "timeout_secs": 1
                }),
            )
            .unwrap_err();
        assert!(e.0.contains("timed out"), "{}", &e.0[..e.0.len().min(120)]);
        assert!(
            e.0.len() <= MAX_OUTPUT + 500,
            "error carried {} bytes, cap is {MAX_OUTPUT}",
            e.0.len()
        );
        assert!(
            e.0.contains("truncated"),
            "the model must be told it was cut"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncation_announces_itself() {
        let out = truncate("x".repeat(MAX_OUTPUT + 5_000));
        assert!(out.len() < MAX_OUTPUT + 500);
        assert!(
            out.contains("truncated"),
            "model must be told output was cut"
        );
        assert!(
            out.contains("5000 more bytes"),
            "{}",
            &out[out.len() - 200..]
        );
    }

    #[test]
    fn short_output_is_untouched() {
        assert_eq!(truncate("hello".into()), "hello");
    }

    #[test]
    fn truncation_does_not_split_a_multibyte_character() {
        // A naive byte cut here produces invalid UTF-8 and a panic.
        let s = "é".repeat(MAX_OUTPUT);
        let out = truncate(s);
        assert!(out.contains("truncated"));
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }
}
