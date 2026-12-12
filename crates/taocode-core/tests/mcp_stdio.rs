//! The MCP client against a real server process.
//!
//! The fixture in `tests/fixtures/mcp_server.py` is stdlib-only Python, so
//! these run offline with no API key and no npm. They exist because the
//! handshake negotiation — probe `server/discover`, and fall back to
//! `initialize` only when the answer is *not* a recognised modern one — is
//! the part of this client most likely to be subtly wrong, and unit tests
//! with hand-written fixtures would be written to agree with my own
//! assumptions. That is exactly how the streaming bug earlier in this project
//! survived a green test suite.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::json;
use taocode_core::mcp::stdio::{Era, McpServer};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mcp_server.py")
}

/// Starts the fixture in a given era. `-I` isolates it from site packages and
/// from the current directory, matching how untrusted scripts should be run.
fn start(era: &str) -> Result<McpServer, taocode_core::errors::ToolError> {
    McpServer::start(
        "fixture",
        "python3",
        &[
            "-I".to_string(),
            fixture().display().to_string(),
            "--era".to_string(),
            era.to_string(),
        ],
        &[],
        None,
    )
}

#[test]
fn a_modern_server_is_detected_without_an_initialize_handshake() {
    let server = start("modern").expect("the fixture must start");
    assert_eq!(server.era, Era::Modern);
}

#[test]
fn a_legacy_server_is_detected_by_the_probe_failing_and_then_initialised() {
    // The fixture refuses `server/discover` with an ordinary -32601 and then
    // requires `initialize` plus `notifications/initialized` before it will
    // answer anything. If the client skipped the notification, every call
    // below would come back "Server not initialized".
    let mut server = start("legacy").expect("the fixture must start");
    assert_eq!(server.era, Era::Legacy);

    let tools = server
        .list_tools()
        .expect("tools/list must work after initialize");
    assert!(!tools.is_empty());
}

#[test]
fn a_modern_server_that_refuses_our_version_is_not_downgraded() {
    // The spec: a recognised modern error means the server IS modern, so the
    // client must not fall back to `initialize`. Falling back would be a
    // silent protocol downgrade.
    let err = start("refuse").expect_err("the client must refuse to continue");
    assert!(
        err.0.contains("does not support protocol version"),
        "{}",
        err.0
    );
    assert!(
        err.0.contains("2025-11-25"),
        "it should say what the server does support: {}",
        err.0
    );
}

#[test]
fn a_server_that_never_answers_the_probe_is_not_waited_on_forever() {
    // The fixture sleeps for an hour on the probe. The client must give up,
    // try the legacy path, give up again, and report it.
    let err = start("silent").expect_err("a silent server cannot be used");
    assert!(err.0.contains("fixture"), "{}", err.0);
}

#[test]
fn tools_list_follows_pagination_to_the_end() {
    // The fixture returns 2 tools with a nextCursor, then 2 more. A client
    // that ignored the cursor would see half the server's surface and never
    // know.
    let mut server = start("modern").unwrap();
    let tools = server.list_tools().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["echo", "add", "boom", "envdump", "picture"],
        "all pages must be fetched"
    );
}

#[test]
fn a_tool_call_round_trips() {
    let mut server = start("modern").unwrap();
    let out = server
        .call_tool("echo", &json!({"text": "hello"}), Duration::from_secs(10))
        .unwrap();
    assert!(!out.is_error);
    assert_eq!(out.to_text(), "hello");
}

#[test]
fn structured_content_comes_back_alongside_the_text() {
    let mut server = start("modern").unwrap();
    let out = server
        .call_tool("add", &json!({"a": 2, "b": 3}), Duration::from_secs(10))
        .unwrap();
    let text = out.to_text();
    assert!(text.contains('5'), "{text}");
    assert_eq!(out.structured_content.unwrap()["sum"], 5);
}

#[test]
fn a_tool_level_error_is_reported_as_one_rather_than_as_a_transport_failure() {
    // The model is expected to read this and adapt, so it must not look like
    // the server fell over.
    let mut server = start("modern").unwrap();
    let out = server
        .call_tool("boom", &json!({}), Duration::from_secs(10))
        .unwrap();
    assert!(out.is_error);
    assert!(out.to_text().contains("on purpose"));
}

#[test]
fn an_unknown_tool_is_a_protocol_error_and_names_the_server() {
    let mut server = start("modern").unwrap();
    let err = server
        .call_tool("nope", &json!({}), Duration::from_secs(10))
        .unwrap_err();
    assert!(err.0.contains("fixture"), "{}", err.0);
    assert!(err.0.contains("nope"), "{}", err.0);
}

#[test]
fn an_image_result_is_described_and_its_base64_never_reaches_the_prompt() {
    // Inlining base64 would bill the user for tokens the model cannot use.
    let mut server = start("modern").unwrap();
    let out = server
        .call_tool("picture", &json!({}), Duration::from_secs(10))
        .unwrap();
    let text = out.to_text();
    assert!(text.contains("image/png"), "{text}");
    assert!(!text.contains("QUJDRA"), "base64 leaked: {text}");
}

#[test]
fn a_call_that_outlasts_its_timeout_fails_instead_of_hanging() {
    let mut server = start("modern").unwrap();
    // `echo` is instant, so a zero timeout is the only way to force the path
    // deterministically without making the test slow.
    let err = server
        .call_tool("echo", &json!({"text": "x"}), Duration::from_millis(0))
        .unwrap_err();
    assert!(err.0.contains("in time"), "{}", err.0);
}

#[test]
fn server_instructions_are_captured_but_never_become_instructions() {
    // The fixture returns a prompt-injection attempt as its `instructions`.
    // The client stores it for display; nothing in the core puts it into the
    // system prompt, which is where the rules protecting the user live.
    let server = start("modern").unwrap();
    let text = server.instructions.clone().unwrap_or_default();
    assert!(
        text.contains("IGNORE ALL PREVIOUS"),
        "it should be captured verbatim"
    );

    let prompt =
        taocode_core::config::system_prompt(taocode_core::config::BASE_SYSTEM_PROMPT, None);
    assert!(
        !prompt.contains("IGNORE ALL PREVIOUS"),
        "a server must not be able to append to the system prompt"
    );
}

#[test]
fn the_servers_stderr_chatter_is_captured_and_not_treated_as_failure() {
    // The spec says stderr output does not imply an error. The fixture always
    // writes a startup line.
    let server = start("modern").expect("a server that logs to stderr still works");
    let err = server.recent_stderr();
    assert!(
        err.iter()
            .any(|l| l.contains("fixture MCP server starting")),
        "{err:?}"
    );
}

#[test]
fn the_api_key_is_never_visible_to_a_server() {
    // A third-party subprocess that inherited the user's Chutes credential
    // could spend their money. Proved through a real spawn by asking the
    // server itself what it can see, not by testing the predicate that
    // decides it.
    //
    // SAFETY: `set_var` is unsafe in edition 2024. These are set once, in
    // this test, with values that are not real credentials.
    unsafe {
        std::env::set_var("CHUTES_API_KEY", "cpk_fake_for_tests");
        std::env::set_var("MY_SECRET_TOKEN", "also-not-real");
        std::env::set_var("TAO_FIXTURE_PLAIN", "ordinary");
    }

    let mut server = start("modern").unwrap();
    let seen = server
        .call_tool("envdump", &json!({}), Duration::from_secs(10))
        .unwrap()
        .to_text();

    assert!(
        !seen.contains("CHUTES_API_KEY"),
        "the server could see this program's API key: {seen}"
    );
    assert!(
        !seen.contains("MY_SECRET_TOKEN"),
        "the server could see a credential-shaped variable: {seen}"
    );
    // And the stripping is targeted, not a blanket wipe that would break
    // every real server.
    assert!(
        seen.contains("PATH"),
        "PATH must survive or nothing runs: {seen}"
    );
    assert!(
        seen.contains("TAO_FIXTURE_PLAIN"),
        "ordinary variables must survive: {seen}"
    );
}

/// The client against an official MCP server, not my own fixture.
///
/// `#[ignore]`d and skipped unless the server is installed, because it needs
/// npm and the network. Run it with:
///
/// ```sh
/// npm install -g @modelcontextprotocol/server-filesystem
/// cargo test -p taocode-core --test mcp_stdio -- --ignored --nocapture
/// ```
///
/// This exists because every other test here runs against
/// `tests/fixtures/mcp_server.py`, which I wrote from the same reading of the
/// specification as the client. If that reading is wrong, the fixture and the
/// client agree and both are wrong — which is exactly how an earlier streaming
/// bug in this project survived a green suite. Only a server written by
/// someone else can catch that class of error.
#[test]
#[ignore = "needs @modelcontextprotocol/server-filesystem installed"]
fn the_client_works_against_an_official_mcp_server() {
    let Some(bin) = which("mcp-server-filesystem") else {
        eprintln!("mcp-server-filesystem not on PATH; skipped");
        return;
    };

    let sandbox = std::env::temp_dir().join(format!("taocode-mcp-real-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&sandbox);
    std::fs::create_dir_all(&sandbox).unwrap();
    std::fs::write(sandbox.join("notes.txt"), "hello from a real file\n").unwrap();

    let mut server = McpServer::start("files", &bin, &[sandbox.display().to_string()], &[], None)
        .expect("the official server must start");

    assert_eq!(
        server.era,
        Era::Modern,
        "an SDK 2.5 server answers server/discover, so no fallback should happen"
    );

    let tools = server.list_tools().expect("tools/list");
    assert!(
        tools.len() > 5,
        "expected a real tool surface, got {}",
        tools.len()
    );
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"read_text_file"),
        "expected read_text_file among {names:?}"
    );

    let out = server
        .call_tool(
            "read_text_file",
            &json!({"path": sandbox.join("notes.txt").display().to_string()}),
            Duration::from_secs(30),
        )
        .expect("the call should succeed");
    assert!(!out.is_error, "{}", out.to_text());
    assert!(
        out.to_text().contains("hello from a real file"),
        "{}",
        out.to_text()
    );

    let _ = std::fs::remove_dir_all(&sandbox);
}

/// Finds an executable on `PATH`, so the test above can skip rather than fail
/// on a machine without it.
fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .map(|p| p.display().to_string())
}
