//! A streaming response that stops sending must not hang forever.
//!
//! This exists because it did. The desktop app sat on one request for 57
//! minutes with 518 KB sent, 3 KB received and no bytes moving, while the UI
//! said it was working. `Client::timeout` did not fire, because a body
//! consumed with `bytes_stream()` is polled by the caller: a connection that
//! goes quiet after the headers is not a timeout to reqwest, just a stream
//! that has not yielded yet.
//!
//! The server here is deliberately rude in the exact way the real one was: it
//! completes the handshake, sends valid SSE frames, and then stops.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use taocode_core::http::ChutesClient;
use taocode_core::wire::{ChatRequest, Message};

/// Serves one request: headers, two good frames, then silence.
///
/// The thread parks holding the socket open, which is the whole point. It is
/// detached and the test process exits normally.
fn stalling_server(frames: usize, then_close: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");

    std::thread::spawn(move || {
        let Ok((mut sock, _)) = listener.accept() else {
            return;
        };
        // Read the request head so the client's write completes.
        let peek = sock.try_clone().expect("clone");
        let mut reader = BufReader::new(peek);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap_or(0) > 0 {
            if line == "\r\n" {
                break;
            }
            line.clear();
        }

        let head = "HTTP/1.1 200 OK\r\n\
                    Content-Type: text/event-stream\r\n\
                    Transfer-Encoding: chunked\r\n\r\n";
        let _ = sock.write_all(head.as_bytes());
        let _ = sock.flush();

        for i in 0..frames {
            let body =
                format!("data: {{\"choices\":[{{\"delta\":{{\"content\":\"tok{i} \"}}}}]}}\n\n");
            let chunk = format!("{:x}\r\n{}\r\n", body.len(), body);
            if sock.write_all(chunk.as_bytes()).is_err() {
                return;
            }
            let _ = sock.flush();
        }

        if then_close {
            // Graceful end-of-stream, for the control case.
            let _ = sock.write_all(b"0\r\n\r\n");
            let _ = sock.flush();
            return;
        }

        // And now: nothing. Ever. Exactly what the real server did.
        std::thread::sleep(Duration::from_secs(3600));
        drop(sock);
    });

    format!("http://{addr}/v1")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "test".into(),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        tool_choice: None,
        max_tokens: Some(16),
        temperature: None,
        stream: true,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_stops_sending_fails_instead_of_hanging() {
    // Two seconds instead of the shipping five minutes. Same mechanism: the
    // first run of this test used the real value and took exactly 300.00s,
    // which confirms it is the idle timeout and nothing else that ends the
    // wait. A five-minute test gets marked ignored and then stops being run,
    // which for this bug is the worst outcome — it is invisible until a user
    // is staring at a window that says it is working.
    let url = stalling_server(2, false);
    let client =
        ChutesClient::with_idle_timeout(&url, "cpk_test", Duration::from_secs(2)).expect("client");

    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        client.chat_stream(&request(), |_| {}),
    )
    .await;

    match result {
        Err(_) => panic!(
            "still hanging after 30s with a 2s idle timeout; the timeout did not fire. \
             This is the original bug: the app sat on one request for 57 minutes."
        ),
        Ok(Ok(_)) => panic!(
            "a stalled stream was reported as a successful completion after {:?}. \
             Partial output must not be mistaken for a finished answer.",
            started.elapsed()
        ),
        Ok(Err(e)) => {
            let secs = started.elapsed().as_secs();
            assert!(
                secs <= 10,
                "expected to give up shortly after the 2s idle timeout, took {secs}s: {e}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stream_that_ends_properly_is_not_cut_off() {
    // The control. Without it, a client that failed every stream would pass
    // the test above.
    let url = stalling_server(3, true);
    let client =
        ChutesClient::with_idle_timeout(&url, "cpk_test", Duration::from_secs(2)).expect("client");

    let mut seen = String::new();
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        client.chat_stream(&request(), |e| {
            if let taocode_core::StreamEvent::TextDelta(t) = e {
                seen.push_str(&t);
            }
        }),
    )
    .await
    .expect("should not hang")
    .expect("should succeed");

    assert_eq!(seen, "tok0 tok1 tok2 ");
    assert_eq!(out.text, "tok0 tok1 tok2 ");
}
