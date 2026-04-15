//! 转换层单元测试（不启动 HTTP）。

use rust_llm_mutil_proxy::config::UpstreamProtocol;
use rust_llm_mutil_proxy::convert::{chat_request_to_upstream, incoming_to_chat_request};
use serde_json::json;

#[test]
fn anthropic_body_maps_to_chat_shape() {
    let a = json!({
        "model": "claude-3-5-sonnet-20241022",
        "max_tokens": 100,
        "messages": [{ "role": "user", "content": "ping" }],
        "stream": false
    });
    let chat = incoming_to_chat_request(UpstreamProtocol::Anthropic, &a).expect("to chat");
    assert_eq!(chat["model"], "claude-3-5-sonnet-20241022");
    let msgs = chat["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "ping");
}

#[test]
fn chat_roundtrips_to_anthropic_request() {
    let chat = json!({
        "model": "claude-x",
        "messages": [{ "role": "user", "content": "hi" }],
        "max_tokens": 512,
        "stream": false
    });
    let anth = chat_request_to_upstream(UpstreamProtocol::Anthropic, &chat, &json!({}))
        .expect("to anthropic");
    assert_eq!(anth["model"], "claude-x");
    assert_eq!(anth["messages"][0]["role"], "user");
}

#[test]
fn responses_string_input_maps_to_user_message() {
    let r = json!({
        "model": "gpt-4o",
        "input": "hello world",
        "stream": false
    });
    let chat = incoming_to_chat_request(UpstreamProtocol::OpenAiResponses, &r).expect("to chat");
    let msgs = chat["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "hello world");
}
