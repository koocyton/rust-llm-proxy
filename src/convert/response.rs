//! 将上游非流式 JSON 规范为 Chat Completion 形态，再转为下游期望的 JSON。

use serde_json::{json, Value};

use crate::config::UpstreamProtocol;
use crate::convert::error::ConversionError;

/// 把上游「完成响应」规范为 OpenAI `chat.completion` 风格（含 `choices[0].message`）。
pub fn upstream_response_to_chat_completion(
    upstream: UpstreamProtocol,
    body: &Value,
) -> Result<Value, ConversionError> {
    match upstream {
        UpstreamProtocol::OpenAiChat => Ok(body.clone()),
        UpstreamProtocol::Anthropic => anthropic_message_to_chat_completion(body),
        UpstreamProtocol::OpenAiResponses => responses_object_to_chat_completion(body),
    }
}

/// 将 Chat completion 响应转为下游协议 JSON。
pub fn chat_completion_response_to_downstream(
    downstream: UpstreamProtocol,
    chat: &Value,
) -> Result<Value, ConversionError> {
    match downstream {
        UpstreamProtocol::OpenAiChat => Ok(chat.clone()),
        UpstreamProtocol::Anthropic => chat_completion_to_anthropic_message(chat),
        UpstreamProtocol::OpenAiResponses => chat_completion_to_responses_object(chat),
    }
}

fn anthropic_message_to_chat_completion(msg: &Value) -> Result<Value, ConversionError> {
    if msg.get("type").and_then(|x| x.as_str()) == Some("error") {
        return Err(ConversionError::invalid(msg.to_string()));
    }
    let id = msg
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("anthropic_msg");
    let model = msg.get("model").cloned().unwrap_or(Value::Null);
    let (text, tool_calls) = anthropic_assistant_content_to_openai_message(msg.get("content"))?;
    let mut message = json!({ "role": "assistant", "content": text });
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    let stop = msg
        .get("stop_reason")
        .and_then(|x| x.as_str())
        .map(anthropic_stop_to_openai_finish)
        .unwrap_or("stop");
    let usage = anthropic_usage_to_openai(msg.get("usage"));
    Ok(json!({
        "id": format!("chatcmpl_{id}"),
        "object": "chat.completion",
        "created": chrono_like_timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": stop
        }],
        "usage": usage
    }))
}

fn chrono_like_timestamp() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn anthropic_stop_to_openai_finish(s: &str) -> &str {
    match s {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        "stop_sequence" => "stop",
        _ => "stop",
    }
}

fn anthropic_usage_to_openai(u: Option<&Value>) -> Value {
    let Some(u) = u else {
        return json!({});
    };
    let input = u.get("input_tokens").cloned().unwrap_or(json!(0));
    let output = u.get("output_tokens").cloned().unwrap_or(json!(0));
    json!({
        "prompt_tokens": input,
        "completion_tokens": output,
        "total_tokens": sum_tokens(&input, &output)
    })
}

fn sum_tokens(a: &Value, b: &Value) -> Value {
    let ai = a.as_u64().unwrap_or(0);
    let bi = b.as_u64().unwrap_or(0);
    json!(ai + bi)
}

fn anthropic_assistant_content_to_openai_message(
    c: Option<&Value>,
) -> Result<(Value, Vec<Value>), ConversionError> {
    let c = c.unwrap_or(&Value::Null);
    if c.is_string() {
        return Ok((c.clone(), vec![]));
    }
    let mut text_buf = String::new();
    let mut tool_calls = Vec::new();
    if let Some(arr) = c.as_array() {
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => {
                    if let Some(s) = b.get("text").and_then(|x| x.as_str()) {
                        text_buf.push_str(s);
                    }
                }
                "tool_use" => {
                    let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let input = b.get("input").cloned().unwrap_or(json!({}));
                    let args = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_string());
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "anthropic assistant content `{t}` in response"
                    )));
                }
            }
        }
    }
    let text_out = if text_buf.is_empty() {
        Value::String(String::new())
    } else {
        Value::String(text_buf)
    };
    Ok((text_out, tool_calls))
}

fn chat_completion_to_anthropic_message(chat: &Value) -> Result<Value, ConversionError> {
    let choice0 = chat
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| ConversionError::invalid("chat.completion missing choices[0]"))?;
    let msg = choice0
        .get("message")
        .ok_or_else(|| ConversionError::invalid("choice missing message"))?;
    let blocks = openai_assistant_message_to_anthropic_blocks(msg)?;
    let stop_reason = choice0
        .get("finish_reason")
        .and_then(|x| x.as_str())
        .map(openai_finish_to_anthropic_stop)
        .unwrap_or("end_turn");
    let usage = openai_usage_to_anthropic(chat.get("usage"));
    Ok(json!({
        "id": chat.get("id").cloned().unwrap_or(Value::Null),
        "type": "message",
        "role": "assistant",
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "content": blocks,
        "stop_reason": stop_reason,
        "usage": usage
    }))
}

fn openai_finish_to_anthropic_stop(s: &str) -> &str {
    match s {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        "content_filter" => "stop_sequence",
        _ => "end_turn",
    }
}

fn openai_usage_to_anthropic(u: Option<&Value>) -> Value {
    let Some(u) = u else {
        return json!({});
    };
    json!({
        "input_tokens": u.get("prompt_tokens").cloned().unwrap_or(json!(0)),
        "output_tokens": u.get("completion_tokens").cloned().unwrap_or(json!(0))
    })
}

fn openai_assistant_message_to_anthropic_blocks(
    msg: &Value,
) -> Result<Vec<Value>, ConversionError> {
    let mut blocks = Vec::new();
    let content = msg.get("content");
    if let Some(s) = content.and_then(|c| c.as_str()) {
        if !s.is_empty() {
            blocks.push(json!({ "type": "text", "text": s }));
        }
    } else if let Some(arr) = content.and_then(|c| c.as_array()) {
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => blocks.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                "image_url" => {
                    return Err(ConversionError::unsupported(
                        "assistant multimodal image_url cannot be mapped to Anthropic assistant blocks here",
                    ));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "assistant content type `{t}` not supported for Anthropic downstream"
                    )));
                }
            }
        }
    }
    if let Some(tc) = msg.get("tool_calls").and_then(|x| x.as_array()) {
        for call in tc {
            let id = call.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let args = call
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|x| x.as_str())
                .unwrap_or("{}");
            let input: Value = serde_json::from_str(args).unwrap_or(json!({}));
            blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input
            }));
        }
    }
    Ok(blocks)
}

fn responses_object_to_chat_completion(resp: &Value) -> Result<Value, ConversionError> {
    let id = resp.get("id").and_then(|x| x.as_str()).unwrap_or("resp");
    let model = resp.get("model").cloned().unwrap_or(Value::Null);
    let output = resp
        .get("output")
        .and_then(|o| o.as_array())
        .cloned()
        .unwrap_or_default();
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for item in &output {
        let t = item.get("type").and_then(|x| x.as_str()).unwrap_or("");
        match t {
            "message" => {
                if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                    for b in content {
                        let bt = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
                        if bt == "output_text" || bt == "text" {
                            if let Some(tx) = b.get("text").and_then(|x| x.as_str()) {
                                text.push_str(tx);
                            }
                        }
                    }
                }
            }
            "function_call" => {
                let call_id = item
                    .get("call_id")
                    .or_else(|| item.get("id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                let args = item
                    .get("arguments")
                    .and_then(|x| x.as_str())
                    .unwrap_or("{}");
                tool_calls.push(json!({
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": args }
                }));
            }
            _ => {}
        }
    }
    let mut message = json!({
        "role": "assistant",
        "content": if text.is_empty() { Value::String(String::new()) } else { Value::String(text) }
    });
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }
    let finish_reason = if message.get("tool_calls").is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    let usage = responses_usage_to_openai(resp.get("usage"));
    Ok(json!({
        "id": format!("chatcmpl_{id}"),
        "object": "chat.completion",
        "created": resp.get("created_at").and_then(|x| x.as_u64()).unwrap_or(0),
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason
        }],
        "usage": usage
    }))
}

fn responses_usage_to_openai(u: Option<&Value>) -> Value {
    let Some(u) = u else {
        return json!({});
    };
    let input = u.get("input_tokens").cloned().unwrap_or(json!(0));
    let output = u.get("output_tokens").cloned().unwrap_or(json!(0));
    json!({
        "prompt_tokens": input,
        "completion_tokens": output,
        "total_tokens": sum_tokens(&input, &output)
    })
}

fn chat_completion_to_responses_object(chat: &Value) -> Result<Value, ConversionError> {
    let choice0 = chat
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|a| a.first())
        .ok_or_else(|| ConversionError::invalid("chat.completion missing choices[0]"))?;
    let msg = choice0
        .get("message")
        .ok_or_else(|| ConversionError::invalid("choice missing message"))?;
    let mut output = Vec::new();
    let mut text = String::new();
    if let Some(s) = msg.get("content").and_then(|x| x.as_str()) {
        text.push_str(s);
    } else if let Some(arr) = msg.get("content").and_then(|x| x.as_array()) {
        for b in arr {
            if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                    text.push_str(t);
                }
            }
        }
    }
    if !text.is_empty() {
        let mid = format!(
            "msg_{}",
            chat.get("id").and_then(|x| x.as_str()).unwrap_or("proxy")
        );
        output.push(json!({
            "id": mid,
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": [{
                "type": "output_text",
                "text": text,
                "annotations": []
            }]
        }));
    }
    if let Some(tc) = msg.get("tool_calls").and_then(|x| x.as_array()) {
        for call in tc {
            let id = call.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let name = call
                .pointer("/function/name")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let args = call
                .pointer("/function/arguments")
                .and_then(|x| x.as_str())
                .unwrap_or("{}");
            output.push(json!({
                "type": "function_call",
                "id": id,
                "call_id": id,
                "name": name,
                "arguments": args,
                "status": "completed"
            }));
        }
    }
    let usage = chat.get("usage");
    let input_t = usage
        .and_then(|u| u.get("prompt_tokens"))
        .cloned()
        .unwrap_or(json!(0));
    let output_t = usage
        .and_then(|u| u.get("completion_tokens"))
        .cloned()
        .unwrap_or(json!(0));
    Ok(json!({
        "id": chat.get("id").cloned().unwrap_or(Value::Null),
        "object": "response",
        "created_at": chrono_like_timestamp(),
        "status": "completed",
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "output": output,
        "usage": {
            "input_tokens": input_t,
            "output_tokens": output_t,
            "total_tokens": sum_tokens(&input_t, &output_t)
        },
        "parallel_tool_calls": true
    }))
}
