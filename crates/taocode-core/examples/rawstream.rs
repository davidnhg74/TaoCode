//! Temporary diagnostic: dump the raw SSE bytes Chutes sends for a streaming
//! request, so stream parsing is debugged against reality rather than a guess.
use futures_util::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let key = std::env::var("CHUTES_API_KEY")?;
    let body = serde_json::json!({
        "model": "zai-org/GLM-5.3",
        "messages": [{"role": "user", "content": "Count 1 to 5, digits only."}],
        "max_tokens": 64,
        "stream": true
    });
    let resp = reqwest::Client::new()
        .post("https://llm.chutes.ai/v1/chat/completions")
        .bearer_auth(&key)
        .json(&body)
        .send()
        .await?;

    println!("status: {}", resp.status());
    println!("content-type: {:?}", resp.headers().get("content-type"));
    println!(
        "transfer-encoding: {:?}",
        resp.headers().get("transfer-encoding")
    );
    println!("--- raw chunks ---");

    let mut stream = resp.bytes_stream();
    let mut n = 0;
    while let Some(chunk) = stream.next().await {
        let b = chunk?;
        n += 1;
        println!(
            "[chunk {n}, {} bytes] {:?}",
            b.len(),
            String::from_utf8_lossy(&b)
        );
        if n >= 6 {
            println!("(stopping after 6)");
            break;
        }
    }
    println!("--- total chunks: {n} ---");
    Ok(())
}
