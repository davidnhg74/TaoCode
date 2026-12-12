//! Runs the model check against the real API. Ignored by default: it costs
//! money and needs a key.
//!
//! `cargo test -p taocode-core --test verify_live -- --ignored --nocapture`

use taocode_core::http::ChutesClient;
use taocode_core::verify::verify;

fn client() -> Option<ChutesClient> {
    let key = std::env::var("CHUTES_API_KEY").ok()?;
    ChutesClient::new(taocode_core::client::DEFAULT_BASE_URL, key).ok()
}

#[tokio::test]
#[ignore = "costs money and needs CHUTES_API_KEY"]
async fn every_model_in_the_catalog_is_checked() {
    let Some(c) = client() else {
        eprintln!("no CHUTES_API_KEY; skipping");
        return;
    };
    let catalog = c.catalog().await.expect("catalog");
    println!("{} models\n", catalog.models.len());

    let mut pass = 0;
    let mut fail = 0;
    for m in &catalog.models {
        match verify(&c, &m.id).await {
            Ok((rec, _)) => {
                if rec.ok {
                    pass += 1;
                    println!("PASS  {}", m.id);
                } else {
                    fail += 1;
                    println!("FAIL  {}\n        {}", m.id, rec.note);
                }
            }
            Err(e) => {
                fail += 1;
                println!("ERROR {}\n        {e}", m.id);
            }
        }
    }
    println!(
        "\n{pass} passed, {fail} failed, of {}",
        catalog.models.len()
    );
}
