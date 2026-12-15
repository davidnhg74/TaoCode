//! The networked half of the client: actual requests to Chutes.
//!
//! Kept apart from [`crate::client`] so that the awkward logic — the transport
//! policy and the stream state machine — stays testable without a network,
//! and this module holds only the parts that genuinely need one.
//!
//! # The key never leaks into an error
//!
//! Errors here carry status codes and truncated bodies, never headers. A
//! panic message, a log line or a GitHub issue pasted by a confused user must
//! not be able to carry their API key. The key lives in a header, is set at
//! the request site, and is never formatted into anything.

use futures_util::StreamExt;

use crate::client::{StreamAssembler, StreamEvent, endpoint_for, models_endpoint_for};
use crate::errors::{Error, Result};
use crate::models::Catalog;
use crate::wire::{ChatRequest, ChatResponse, Message, ToolCall, Usage};

/// How long to wait on a response before calling it a hang.
///
/// Generous because a reasoning model on a long context legitimately takes
/// tens of seconds, and a spuriously cancelled request still gets billed.
const TIMEOUT_SECS: u64 = 600;

/// How long to wait for the *next* bytes of a streaming response.
///
/// `Client::timeout` does not cover this. A streamed body consumed with
/// `bytes_stream()` is polled by us, so a connection that goes quiet after the
/// headers is not a timeout as far as reqwest is concerned — it is simply a
/// stream that has not yielded yet, and the loop waits forever. Observed in
/// practice: the desktop app sat on one request for 57 minutes, 518 KB sent,
/// 3 KB received, no bytes moving, and the 600-second timeout never fired.
///
/// This is an *idle* timeout, reset by every chunk, so a slow generation is
/// not cut off; only a stalled one is. Generous because prefill on a very
/// large prompt can legitimately take minutes before the first token.
const STREAM_IDLE_SECS: u64 = 300;

/// Most error-body bytes kept. Enough to diagnose, not enough to flood a log.
const MAX_ERROR_BODY: usize = 512;

/// A configured connection to a Chutes-compatible endpoint.
#[derive(Clone)]
pub struct ChutesClient {
    http: reqwest::Client,
    chat_url: String,
    models_url: String,
    api_key: String,
    /// Where the key came from, when the caller knew. Carried only so that a
    /// rejected key can say *which* key was rejected: "the one in your
    /// environment" and "the one in your keychain" need different fixes, and
    /// a user who is told neither has to guess. Never the key itself.
    key_source: Option<crate::secrets::KeySource>,
}

impl std::fmt::Debug for ChutesClient {
    /// Hand-written so the key cannot reach a log through `{:?}`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChutesClient")
            .field("chat_url", &self.chat_url)
            .field("api_key", &"<redacted>")
            .field("key_source", &self.key_source)
            .finish()
    }
}

/// What one non-streaming turn produced.
#[derive(Debug, Clone)]
pub struct Completion {
    pub text: String,
    /// Chain-of-thought, when the model emitted any. Billed as output tokens,
    /// so it is returned rather than discarded.
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub finish_reason: Option<String>,
}

impl ChutesClient {
    /// Build a client, validating the base URL against the transport policy.
    pub fn new(base_url: &str, api_key: impl Into<String>) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(Error::NoApiKey);
        }
        Self::with_idle_timeout(
            base_url,
            api_key,
            std::time::Duration::from_secs(STREAM_IDLE_SECS),
        )
    }

    /// Same, with the streaming idle timeout chosen by the caller.
    ///
    /// Exists so the stalled-stream test can prove the behaviour in seconds
    /// rather than sitting out the shipping five minutes. A test that takes
    /// five minutes gets marked ignored and then stops being run, which for
    /// this particular bug would be the worst outcome: it is invisible until
    /// a user is staring at a window that says it is working.
    pub fn with_idle_timeout(
        base_url: &str,
        api_key: impl Into<String>,
        idle: std::time::Duration,
    ) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(Error::NoApiKey);
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(TIMEOUT_SECS))
            .read_timeout(idle)
            .user_agent(concat!("taocode/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            http,
            chat_url: endpoint_for(base_url)?,
            models_url: models_endpoint_for(base_url)?,
            api_key,
            key_source: None,
        })
    }

    /// Record where the key came from, so a 401 can name it.
    ///
    /// Separate from [`new`](Self::new) rather than a parameter on it: most
    /// callers already hold a [`crate::secrets::ResolvedKey`] and can supply
    /// this, but a caller holding a bare string — a settings pane validating
    /// what someone just typed — honestly does not know, and should not have
    /// to invent an answer.
    #[must_use]
    pub fn with_key_source(mut self, source: crate::secrets::KeySource) -> Self {
        self.key_source = Some(source);
        self
    }

    /// Client against the default Chutes endpoint, key from the environment.
    pub fn from_env() -> Result<Self> {
        let key = std::env::var(crate::API_KEY_ENV).map_err(|_| Error::NoApiKey)?;
        Ok(Self::new(crate::DEFAULT_BASE_URL, key)?
            .with_key_source(crate::secrets::KeySource::Environment))
    }

    /// Fetch the model catalog, including live prices.
    pub async fn catalog(&self) -> Result<Catalog> {
        let resp = self
            .http
            .get(&self.models_url)
            .bearer_auth(&self.api_key)
            .send()
            .await?;
        let body = self.read_ok(resp).await?;
        Catalog::parse(&body)
    }

    /// One non-streaming turn.
    pub async fn chat(&self, req: &ChatRequest) -> Result<Completion> {
        let mut req = req.clone();
        req.stream = false;
        let resp = self
            .http
            .post(&self.chat_url)
            .bearer_auth(&self.api_key)
            .json(&req)
            .send()
            .await?;
        let body = self.read_ok(resp).await?;
        let parsed: ChatResponse = serde_json::from_str(&body)
            .map_err(|e| Error::Malformed(format!("chat response: {e}")))?;

        // Not an assertion: a usage-only or empty response is a real thing the
        // API can return, and the caller needs a clear error rather than a
        // panic on `choices[0]`.
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| Error::Malformed("response contained no choices".into()))?;
        let finish_reason = choice.finish_reason.clone();
        let msg: Message = choice
            .message
            .ok_or_else(|| Error::Malformed("choice contained no message".into()))?;

        Ok(Completion {
            text: msg.content.unwrap_or_default(),
            reasoning: String::new(),
            tool_calls: msg.tool_calls,
            usage: parsed.usage,
            finish_reason,
        })
    }

    /// One streaming turn. `on_event` is called as increments arrive.
    ///
    /// Returns the same [`Completion`] shape as [`chat`](Self::chat), so the
    /// agent loop does not care which transport it used.
    pub async fn chat_stream<F>(&self, req: &ChatRequest, mut on_event: F) -> Result<Completion>
    where
        F: FnMut(StreamEvent),
    {
        let mut req = req.clone();
        req.stream = true;
        let resp = self
            .http
            .post(&self.chat_url)
            .bearer_auth(&self.api_key)
            .json(&req)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(Self::api_error(status.as_u16(), &body, self.key_source));
        }

        let mut assembler = StreamAssembler::new();
        let mut stream = resp.bytes_stream();
        // SSE frames are newline-delimited but arrive in arbitrary byte
        // chunks, so a partial line must survive until its remainder shows up.
        let mut pending = String::new();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk?;
            pending.push_str(&String::from_utf8_lossy(&bytes));

            while let Some(nl) = pending.find('\n') {
                let line: String = pending.drain(..=nl).collect();
                let line = line.trim_end();
                let Some(payload) = line.strip_prefix("data:") else {
                    continue;
                };
                for event in assembler.push(payload) {
                    on_event(event);
                }
            }
        }

        // A stream that ended without a trailing newline leaves one frame.
        if let Some(payload) = pending.trim_end().strip_prefix("data:") {
            for event in assembler.push(payload) {
                on_event(event);
            }
        }

        let reasoning = assembler.reasoning().to_string();
        let (text, tool_calls, usage) = assembler.finish();
        Ok(Completion {
            text,
            reasoning,
            tool_calls,
            usage: usage.unwrap_or_default(),
            finish_reason: None,
        })
    }

    async fn read_ok(&self, resp: reqwest::Response) -> Result<String> {
        let status = resp.status();
        let body = resp.text().await?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(Self::api_error(status.as_u16(), &body, self.key_source))
        }
    }

    /// Build an API error, adding guidance for the statuses users actually hit.
    fn api_error(status: u16, body: &str, key_source: Option<crate::secrets::KeySource>) -> Error {
        let mut truncated: String = body.chars().take(MAX_ERROR_BODY).collect();
        if body.len() > truncated.len() {
            truncated.push('…');
        }
        let rejected = Self::rejected_key_hint(key_source);
        let hint = match status {
            401 | 403 => rejected.as_str(),
            402 => " — your Chutes account is out of credit; top it up at chutes.ai",
            404 => " — that model id may not exist; run `tao models` to list what is available",
            429 => " — rate limited by Chutes; wait and retry",
            500..=599 => " — Chutes-side failure; this is usually transient",
            _ => "",
        };
        Error::Api {
            status,
            body: format!("{truncated}{hint}"),
        }
    }

    /// What to say when Chutes rejects the key, given where it came from.
    ///
    /// The source is the actionable part. A stale environment variable is the
    /// failure this exists for: a process keeps the environment it was started
    /// with, so rotating a key fixes every *new* shell and nothing already
    /// running — and the old message sent that user to re-check a key file
    /// that was already correct.
    ///
    /// Names the source, never the key, not even redacted: this string ends up
    /// in logs and pasted issues, and the module's rule is that no part of the
    /// key is formattable. `tao auth status` is where a user identifies which
    /// key they have.
    fn rejected_key_hint(key_source: Option<crate::secrets::KeySource>) -> String {
        use crate::secrets::KeySource;
        match key_source {
            Some(KeySource::Environment) => format!(
                " — Chutes rejected the key from the {} environment variable. \
                 A running process keeps the value it started with, so if you \
                 have rotated the key since, restart it. Confirm with \
                 `tao auth status`.",
                crate::API_KEY_ENV
            ),
            Some(KeySource::Keychain) => {
                " — Chutes rejected the key from your system keychain. Store a \
                 current one with `tao auth login`."
                    .to_string()
            }
            None => " — check your Chutes API key (it should start with `cpk_`) and \
                 that it is still active"
                .to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_key_is_refused_before_any_request() {
        assert!(matches!(
            ChutesClient::new(crate::DEFAULT_BASE_URL, ""),
            Err(Error::NoApiKey)
        ));
        assert!(matches!(
            ChutesClient::new(crate::DEFAULT_BASE_URL, "   "),
            Err(Error::NoApiKey)
        ));
    }

    #[test]
    fn transport_policy_applies_at_construction() {
        assert!(ChutesClient::new("http://evil.example.com/v1", "cpk_x").is_err());
        assert!(ChutesClient::new("http://localhost:8000/v1", "cpk_x").is_ok());
        assert!(ChutesClient::new("https://llm.chutes.ai/v1", "cpk_x").is_ok());
    }

    #[test]
    fn debug_never_prints_the_key() {
        let c = ChutesClient::new(crate::DEFAULT_BASE_URL, "cpk_SUPERSECRETVALUE").unwrap();
        let s = format!("{c:?}");
        assert!(!s.contains("SUPERSECRET"), "key leaked into Debug: {s}");
        assert!(s.contains("redacted"), "{s}");
    }

    #[test]
    fn api_errors_carry_actionable_hints() {
        assert!(
            ChutesClient::api_error(401, "{}", None)
                .to_string()
                .contains("cpk_")
        );
        assert!(
            ChutesClient::api_error(402, "{}", None)
                .to_string()
                .contains("credit")
        );
        assert!(
            ChutesClient::api_error(429, "{}", None)
                .to_string()
                .contains("rate limited")
        );
    }

    #[test]
    fn a_rejected_key_names_where_it_came_from() {
        use crate::secrets::KeySource;

        // The bug this exists for: a key was rotated, every new shell picked
        // the new one up, and a process started earlier kept serving the old
        // one. The old message sent that user to re-check a key file that was
        // already correct, because nothing told them which key was refused.
        let env = ChutesClient::api_error(401, "{}", Some(KeySource::Environment)).to_string();
        assert!(
            env.contains(crate::API_KEY_ENV),
            "must name the variable: {env}"
        );
        assert!(
            env.contains("restart"),
            "must say a running process keeps its old value: {env}"
        );

        let kc = ChutesClient::api_error(401, "{}", Some(KeySource::Keychain)).to_string();
        assert!(kc.contains("keychain"), "must name the keychain: {kc}");
        assert!(
            kc.contains("tao auth login"),
            "must say how to replace it: {kc}"
        );

        // Each source sends the user somewhere different; that is the point.
        assert_ne!(env, kc);
    }

    #[test]
    fn a_rejected_key_error_carries_no_part_of_the_key() {
        use crate::secrets::KeySource;

        // http.rs's standing rule: no part of the key is formattable, not even
        // a redacted prefix. These strings reach logs and pasted issues.
        for source in [
            None,
            Some(KeySource::Environment),
            Some(KeySource::Keychain),
        ] {
            let msg = ChutesClient::api_error(401, "{}", source).to_string();
            assert!(
                !msg.contains("cpk_live"),
                "error quoted key material: {msg}"
            );
        }
    }

    #[test]
    fn long_error_bodies_are_truncated() {
        let e = ChutesClient::api_error(500, &"x".repeat(100_000), None).to_string();
        assert!(
            e.len() < 1_000,
            "error body not truncated: {} chars",
            e.len()
        );
    }
}
