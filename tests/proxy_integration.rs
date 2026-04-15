//! 集成测试：mock 上游（wiremock）+ 内存中 Axum `oneshot` 模拟客户端。

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rust_llm_mutil_proxy::config::{Config, UpstreamProtocol};
use rust_llm_mutil_proxy::proxy::{build_http_client, AppState};
use rust_llm_mutil_proxy::session::SessionStore;
use rust_llm_mutil_proxy::build_app_router;
use serde_json::json;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_state(mock_uri: &str, upstream: UpstreamProtocol) -> Arc<AppState> {
    let cfg = Config::for_test(mock_uri, "sk-mock-upstream", upstream);
    let http = build_http_client(&cfg).expect("http client");
    Arc::new(AppState {
        config: cfg,
        http,
        sessions: Arc::new(SessionStore::new(Duration::from_secs(3600))),
    })
}

#[tokio::test]
async fn healthz_ok() {
    let mock = MockServer::start().await;
    let state = test_state(&mock.uri(), UpstreamProtocol::OpenAiChat);
    let app = build_app_router(state.config.max_body_bytes, state);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("oneshot");

    assert_eq!(res.status(), StatusCode::OK);
    let body = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"ok");
}

#[tokio::test]
async fn passthrough_chat_completions_roundtrip() {
    let mock = MockServer::start().await;
    let chat_resp = json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "created": 1700000000u64,
        "model": "gpt-4o-mini",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "模拟助手回复" },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15
        }
    });

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&chat_resp))
        .mount(&mock)
        .await;

    let state = test_state(&mock.uri(), UpstreamProtocol::OpenAiChat);
    let app = build_app_router(state.config.max_body_bytes, state);

    let req_body = json!({
        "model": "gpt-4o-mini",
        "messages": [{ "role": "user", "content": "hi" }],
        "stream": false
    });

    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(req_body.to_string()))
                .unwrap(),
        )
        .await
        .expect("oneshot");

    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(
        v["choices"][0]["message"]["content"].as_str(),
        Some("模拟助手回复")
    );
}

#[tokio::test]
async fn cross_protocol_anthropic_downstream_chat_upstream() {
    let mock = MockServer::start().await;
    let chat_resp = json!({
        "id": "chatcmpl-x",
        "object": "chat.completion",
        "created": 1,
        "model": "claude-proxy",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "从 Chat 上游来的文本" },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3 }
    });

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&chat_resp))
        .mount(&mock)
        .await;

    let state = test_state(&mock.uri(), UpstreamProtocol::OpenAiChat);
    let app = build_app_router(state.config.max_body_bytes, state);

    let anthropic_req = json!({
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 256,
        "messages": [{ "role": "user", "content": "你好" }],
        "stream": false
    });

    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/messages")
                .header("content-type", "application/json")
                .body(Body::from(anthropic_req.to_string()))
                .unwrap(),
        )
        .await
        .expect("oneshot");

    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(v["type"].as_str(), Some("message"));
    assert_eq!(v["role"].as_str(), Some("assistant"));
    let content = &v["content"];
    let arr = content.as_array().expect("content array");
    let text = arr
        .iter()
        .find(|b| b["type"] == "text")
        .and_then(|b| b["text"].as_str());
    assert_eq!(text, Some("从 Chat 上游来的文本"));
}

#[tokio::test]
async fn cross_protocol_responses_downstream_chat_upstream() {
    let mock = MockServer::start().await;
    let chat_resp = json!({
        "id": "chatcmpl-r",
        "object": "chat.completion",
        "created": 1,
        "model": "gpt-4o",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "responses 下游测试" },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3 }
    });

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&chat_resp))
        .mount(&mock)
        .await;

    let state = test_state(&mock.uri(), UpstreamProtocol::OpenAiChat);
    let app = build_app_router(state.config.max_body_bytes, state);

    let responses_req = json!({
        "model": "gpt-4o",
        "input": "仅一句 user 输入",
        "stream": false
    });

    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .body(Body::from(responses_req.to_string()))
                .unwrap(),
        )
        .await
        .expect("oneshot");

    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(v["object"].as_str(), Some("response"));
    assert!(v["output"].is_array());
}
