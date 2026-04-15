//! 手动冒烟：先启动代理，再设置环境变量后运行：
//!
//! ```text
//! PROXY_BASE=http://127.0.0.1:8787 cargo run --example proxy_smoke
//! ```
//!
//! 若配置了 `PROXY_BEARER`，会带上 `Authorization` 头。

use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let base = env::var("PROXY_BASE").unwrap_or_else(|_| "http://127.0.0.1:8787".to_string());
    let base = base.trim_end_matches('/');
    let client = reqwest::Client::new();

    let h = client
        .get(format!("{base}/healthz"))
        .send()
        .await?;
    println!("GET /healthz -> {}", h.status());
    println!("body: {}", h.text().await?);

    let chat_req = serde_json::json!({
        "model": "gpt-4o-mini",
        "messages": [{ "role": "user", "content": "Say OK in one word." }],
        "stream": false
    });

    let mut req = client
        .post(format!("{base}/v1/chat/completions"))
        .header("content-type", "application/json")
        .json(&chat_req);

    if let Ok(tok) = env::var("PROXY_BEARER") {
        req = req.bearer_auth(tok);
    }

    let r = req.send().await?;
    println!("POST /v1/chat/completions -> {}", r.status());
    let t = r.text().await?;
    println!("body (truncated): {}", t.chars().take(500).collect::<String>());

    Ok(())
}
