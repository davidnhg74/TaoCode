//! Tests that talk to the real Chutes API.
//!
//! Every test here is `#[ignore]` and additionally skips when
//! `CHUTES_API_KEY` is unset, so a contributor without a Chutes account still
//! gets a green `cargo test`. These cost a fraction of a cent each.
//!
//!     CHUTES_API_KEY=cpk_... cargo test -p taocode-core -- --ignored --nocapture

use taocode_core::wire::{ChatRequest, Message, ToolSpec};
use taocode_core::{ChutesClient, DEFAULT_MODEL, StreamEvent, turn_cost};

fn client() -> Option<ChutesClient> {
    if std::env::var("CHUTES_API_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .is_none()
    {
        eprintln!("skipping: CHUTES_API_KEY not set");
        return None;
    }
    Some(ChutesClient::from_env().expect("client should build"))
}

fn read_file_tool() -> ToolSpec {
    ToolSpec::function(
        "read_file",
        "Read a file from disk and return its contents.",
        serde_json::json!({
            "type": "object",
            "properties": { "path": { "type": "string", "description": "absolute path" } },
            "required": ["path"]
        }),
    )
}

fn request(messages: Vec<Message>, tools: Vec<ToolSpec>) -> ChatRequest {
    ChatRequest {
        model: DEFAULT_MODEL.to_string(),
        messages,
        tools,
        tool_choice: Some("auto"),
        max_tokens: Some(512),
        temperature: Some(0.0),
        stream: false,
    }
}

#[tokio::test]
#[ignore = "network"]
async fn catalog_lists_tool_capable_models_with_live_prices() {
    let Some(c) = client() else { return };
    let cat = c.catalog().await.expect("catalog should fetch");
    assert!(!cat.models.is_empty(), "catalog was empty");

    let default = cat
        .get(DEFAULT_MODEL)
        .unwrap_or_else(|| panic!("default model {DEFAULT_MODEL} not in catalog"));
    assert!(
        default.supports_tools(),
        "default model must advertise tools"
    );
    assert!(
        default.price.input_per_mtok > 0.0,
        "input price should be positive"
    );
    assert!(
        default.price.cache_read_per_mtok < default.price.input_per_mtok,
        "cache read ({}) should be cheaper than input ({})",
        default.price.cache_read_per_mtok,
        default.price.input_per_mtok
    );
    assert!(
        default.context_length >= 100_000,
        "got {}",
        default.context_length
    );

    println!(
        "{} models, {} tool-capable; default {DEFAULT_MODEL}: {}ctx ${}/${}/${}",
        cat.models.len(),
        cat.tool_capable().len(),
        default.context_length,
        default.price.input_per_mtok,
        default.price.cache_read_per_mtok,
        default.price.output_per_mtok,
    );
}

#[tokio::test]
#[ignore = "network"]
async fn non_streaming_tool_call_round_trip() {
    let Some(c) = client() else { return };
    let cat = c.catalog().await.expect("catalog");
    let price = cat.price(DEFAULT_MODEL).expect("price");

    let system = Message::system(
        "You are a coding agent. Use tools to inspect files. Never guess file contents.",
    );
    let user = Message::user("What is in /etc/hosts on this machine?");

    let first = c
        .chat(&request(
            vec![system.clone(), user.clone()],
            vec![read_file_tool()],
        ))
        .await
        .expect("first turn");

    assert_eq!(
        first.tool_calls.len(),
        1,
        "expected one tool call, got {:?}",
        first.tool_calls
    );
    let call = &first.tool_calls[0];
    assert_eq!(call.function.name, "read_file");
    let args: serde_json::Value =
        serde_json::from_str(&call.function.arguments).expect("arguments should be valid JSON");
    assert_eq!(args["path"], "/etc/hosts");
    assert!(
        !call.id.is_empty(),
        "tool call needs an id to correlate the result"
    );

    // Feed a synthetic result back and confirm the model actually uses it.
    let second = c
        .chat(&request(
            vec![
                system,
                user,
                Message::assistant(Some(first.text.clone()), first.tool_calls.clone()),
                Message::tool_result(&call.id, "127.0.0.1 localhost\n10.0.0.5 taocode-probe"),
            ],
            vec![read_file_tool()],
        ))
        .await
        .expect("second turn");

    assert!(
        second.text.contains("taocode-probe") || second.text.contains("10.0.0.5"),
        "model ignored the tool result: {:?}",
        second.text
    );

    let cost =
        turn_cost(&first.usage, &price).total_usd() + turn_cost(&second.usage, &price).total_usd();
    println!("round trip ok, cost ${cost:.6}");
}

#[tokio::test]
#[ignore = "network"]
async fn streaming_yields_text_deltas_and_usage() {
    let Some(c) = client() else { return };
    let mut deltas = 0usize;
    let mut usage_seen = false;

    let done = c
        .chat_stream(
            &request(
                vec![Message::user("Count from 1 to 5, digits only.")],
                vec![],
            ),
            |e| match e {
                StreamEvent::TextDelta(_) => deltas += 1,
                StreamEvent::UsageReady(_) => usage_seen = true,
                _ => {}
            },
        )
        .await
        .expect("stream should complete");

    assert!(deltas > 1, "expected incremental deltas, got {deltas}");
    assert!(!done.text.trim().is_empty(), "assembled text was empty");
    assert!(
        usage_seen,
        "no usage chunk arrived — cost accounting would read zero"
    );
    assert!(
        done.usage.prompt_tokens > 0,
        "usage not captured: {:?}",
        done.usage
    );
    println!(
        "stream ok: {deltas} deltas, text {:?}, usage {:?}",
        done.text.trim(),
        done.usage
    );
}

#[tokio::test]
#[ignore = "network"]
async fn streaming_assembles_a_tool_call() {
    let Some(c) = client() else { return };
    let done = c
        .chat_stream(
            &request(
                vec![Message::user("Read /etc/hosts using your tool.")],
                vec![read_file_tool()],
            ),
            |_| {},
        )
        .await
        .expect("stream should complete");

    assert_eq!(
        done.tool_calls.len(),
        1,
        "expected one assembled call, got {:?}",
        done.tool_calls
    );
    let call = &done.tool_calls[0];
    assert_eq!(call.function.name, "read_file");
    // The fragments must have been concatenated into valid JSON.
    let args: serde_json::Value =
        serde_json::from_str(&call.function.arguments).unwrap_or_else(|e| {
            panic!(
                "reassembled arguments were not valid JSON ({e}): {:?}",
                call.function.arguments
            )
        });
    assert_eq!(args["path"], "/etc/hosts");
    println!(
        "streamed tool call ok: {} {}",
        call.function.name, call.function.arguments
    );
}

#[tokio::test]
#[ignore = "network"]
async fn prompt_caching_reduces_cost_on_a_repeated_prefix() {
    let Some(c) = client() else { return };
    let cat = c.catalog().await.expect("catalog");
    let price = cat.price(DEFAULT_MODEL).expect("price");

    // A prefix long enough to be worth caching.
    let big: String = (0..400)
        .map(|i| format!("def helper_{i}(x):\n    return x * {i}\n"))
        .collect();
    let msgs = vec![
        Message::system(format!("Repository context:\n\n{big}")),
        Message::user("Reply with the single word OK."),
    ];
    let mut req = request(msgs, vec![]);
    req.max_tokens = Some(8);

    let first = c.chat(&req).await.expect("first");
    let second = c.chat(&req).await.expect("second");

    assert!(
        first.usage.prompt_tokens > 5_000,
        "prefix too small: {:?}",
        first.usage
    );
    assert_eq!(
        first.usage.prompt_tokens, second.usage.prompt_tokens,
        "identical requests should report identical prompt sizes"
    );
    assert!(
        second.usage.cached_tokens() > first.usage.prompt_tokens / 2,
        "expected a cache hit on the repeat; got {} of {} cached. \
         If this fails, Chutes caching changed and the cost model needs revisiting.",
        second.usage.cached_tokens(),
        second.usage.prompt_tokens
    );

    // Do NOT assert second < first. Chutes' cache is remote and persists
    // between test runs, so on a warm cache both calls are equally cheap and
    // that comparison fails for a reason that has nothing to do with us.
    // Compare instead against what the same call would have cost with no
    // cache at all, which is the claim the cost model actually depends on.
    let actual = turn_cost(&second.usage, &price).total_usd();
    let as_if_uncached = {
        let mut u = second.usage;
        u.prompt_tokens_details.cached_tokens = 0;
        turn_cost(&u, &price).total_usd()
    };
    assert!(
        actual < as_if_uncached,
        "caching must make a repeat cheaper than the uncached equivalent: \
         ${actual:.6} vs ${as_if_uncached:.6}"
    );
    println!(
        "cache ok: {}/{} cached, ${actual:.6} vs ${as_if_uncached:.6} uncached \
         ({:.1}x saving)",
        second.usage.cached_tokens(),
        second.usage.prompt_tokens,
        as_if_uncached / actual.max(f64::MIN_POSITIVE),
    );
}

#[tokio::test]
#[ignore = "network"]
async fn a_bad_key_fails_with_an_actionable_error() {
    if std::env::var("CHUTES_API_KEY").is_err() {
        eprintln!("skipping: CHUTES_API_KEY not set");
        return;
    }
    let c = ChutesClient::new(
        taocode_core::DEFAULT_BASE_URL,
        "cpk_definitely_not_a_real_key",
    )
    .expect("client builds; the key is only rejected by the server");
    let err = c.catalog().await.expect_err("a bogus key must not succeed");
    let msg = err.to_string();
    assert!(
        !msg.contains("definitely_not_a_real_key"),
        "key leaked into error: {msg}"
    );
    println!("bad key rejected: {msg}");
}
