//! 将任意下游请求规范为「类 Chat Completions」的 JSON，再转换为目标上游形态。

use serde_json::{json, Value};

use crate::config::UpstreamProtocol;
use crate::convert::error::ConversionError;

/// 把下游请求体转成 OpenAI Chat 风格的 `{"model","messages",...}`。
pub fn incoming_to_chat_request(
    downstream: UpstreamProtocol,
    body: &Value,
) -> Result<Value, ConversionError> {
    match downstream {
        UpstreamProtocol::OpenAiChat => Ok(body.clone()),
        UpstreamProtocol::Anthropic => anthropic_request_to_chat(body),
        UpstreamProtocol::OpenAiResponses => responses_request_to_chat(body),
    }
}

/// 将 Chat 风格请求转为上游 API 请求体。`original` 为原始下游 JSON，用于保留 Responses 专有字段。
pub fn chat_request_to_upstream(
    upstream: UpstreamProtocol,
    chat: &Value,
    original: &Value,
) -> Result<Value, ConversionError> {
    match upstream {
        UpstreamProtocol::OpenAiChat => Ok(chat.clone()),
        UpstreamProtocol::Anthropic => chat_request_to_anthropic(chat),
        UpstreamProtocol::OpenAiResponses => chat_request_to_responses(chat, original),
    }
}

fn anthropic_request_to_chat(a: &Value) -> Result<Value, ConversionError> {
    let mut messages = Vec::new();
    if let Some(sys) = a.get("system") {
        if !sys.is_null() {
            messages.push(json!({
                "role": "system",
                "content": anthropic_system_to_openai_content(sys)?
            }));
        }
    }
    let arr = a
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| ConversionError::invalid("anthropic.messages must be an array"))?;
    for m in arr {
        messages.extend(anthropic_message_to_openai_messages(m)?);
    }
    let mut out = json!({
        "model": a.get("model").cloned().unwrap_or(Value::Null),
        "messages": messages,
    });
    merge_chat_common_fields(&mut out, a);
    if let Some(mt) = a.get("max_tokens") {
        out["max_tokens"] = mt.clone();
    }
    if out.get("max_tokens").is_none() && out.get("max_completion_tokens").is_none() {
        out["max_tokens"] = json!(4096);
    }
    if let Some(tools) = a.get("tools") {
        out["tools"] = anthropic_tools_to_openai(tools)?;
    }
    if let Some(tc) = a.get("tool_choice") {
        out["tool_choice"] = anthropic_tool_choice_to_openai(tc)?;
    }
    if let Some(s) = a.get("stream") {
        out["stream"] = s.clone();
    }
    if let Some(t) = a.get("temperature") {
        out["temperature"] = t.clone();
    }
    if let Some(t) = a.get("top_p") {
        out["top_p"] = t.clone();
    }
    if let Some(m) = a.get("metadata") {
        out["metadata"] = m.clone();
    }
    Ok(out)
}

fn anthropic_system_to_openai_content(sys: &Value) -> Result<Value, ConversionError> {
    if sys.is_string() {
        return Ok(sys.clone());
    }
    if let Some(arr) = sys.as_array() {
        let mut parts = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => parts.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                other => {
                    return Err(ConversionError::unsupported(format!(
                        "anthropic system block type `{other}` is not supported in cross-protocol conversion"
                    )));
                }
            }
        }
        return Ok(Value::Array(parts));
    }
    Err(ConversionError::invalid(
        "anthropic.system must be string or array",
    ))
}

fn anthropic_message_to_openai_messages(m: &Value) -> Result<Vec<Value>, ConversionError> {
    let role = m
        .get("role")
        .and_then(|r| r.as_str())
        .ok_or_else(|| ConversionError::invalid("anthropic message missing role"))?;
    match role {
        "user" | "system" => {
            let content = anthropic_user_content_to_openai(m.get("content"))?;
            Ok(vec![json!({ "role": role, "content": content })])
        }
        "assistant" => {
            let (text_parts, tool_calls) = anthropic_assistant_content_split(m.get("content"))?;
            let mut msg = json!({ "role": "assistant" });
            if !text_parts.is_empty() {
                if text_parts.len() == 1 && text_parts[0].get("type") == Some(&json!("text")) {
                    msg["content"] = text_parts[0]["text"].clone();
                } else {
                    msg["content"] = Value::Array(text_parts);
                }
            }
            if !tool_calls.is_empty() {
                msg["tool_calls"] = Value::Array(tool_calls);
            }
            Ok(vec![msg])
        }
        "tool" => {
            let tool_use_id = m
                .get("tool_use_id")
                .and_then(|x| x.as_str())
                .ok_or_else(|| {
                    ConversionError::invalid("anthropic tool message missing tool_use_id")
                })?;
            let content = m.get("content").cloned().unwrap_or(Value::Null);
            Ok(vec![json!({
                "role": "tool",
                "tool_call_id": tool_use_id,
                "content": content
            })])
        }
        other => Err(ConversionError::unsupported(format!(
            "anthropic message role `{other}` is not supported"
        ))),
    }
}

fn anthropic_user_content_to_openai(c: Option<&Value>) -> Result<Value, ConversionError> {
    let c = c.ok_or_else(|| ConversionError::invalid("anthropic message missing content"))?;
    if c.is_string() {
        return Ok(c.clone());
    }
    if let Some(arr) = c.as_array() {
        let mut out = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => out.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                "image" => {
                    let source = b.get("source").ok_or_else(|| {
                        ConversionError::invalid("anthropic image block missing source")
                    })?;
                    let st = source.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    match st {
                        "url" => {
                            let url = source
                                .get("url")
                                .and_then(|u| u.as_str())
                                .ok_or_else(|| ConversionError::invalid("image url missing"))?;
                            out.push(json!({
                                "type": "image_url",
                                "image_url": { "url": url }
                            }));
                        }
                        "base64" => {
                            let media = source
                                .get("media_type")
                                .and_then(|x| x.as_str())
                                .unwrap_or("image/png");
                            let data =
                                source.get("data").and_then(|x| x.as_str()).ok_or_else(|| {
                                    ConversionError::invalid("image base64 missing data")
                                })?;
                            let url = format!("data:{media};base64,{data}");
                            out.push(json!({
                                "type": "image_url",
                                "image_url": { "url": url }
                            }));
                        }
                        _ => {
                            return Err(ConversionError::unsupported(format!(
                                "anthropic image source type `{st}` is not supported"
                            )));
                        }
                    }
                }
                "document" => {
                    return Err(ConversionError::unsupported(
                        "anthropic document blocks are not supported in cross-protocol conversion",
                    ));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "anthropic content block type `{t}` is not supported for user/assistant text path"
                    )));
                }
            }
        }
        return Ok(Value::Array(out));
    }
    Err(ConversionError::invalid(
        "anthropic message content must be string or array",
    ))
}

fn anthropic_assistant_content_split(
    c: Option<&Value>,
) -> Result<(Vec<Value>, Vec<Value>), ConversionError> {
    let c = c.unwrap_or(&Value::Null);
    if c.is_string() {
        return Ok((vec![json!({"type":"text","text": c})], vec![]));
    }
    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    if let Some(arr) = c.as_array() {
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => text_parts.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                "tool_use" => {
                    let id = b.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    let name = b.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let input = b.get("input").cloned().unwrap_or(json!({}));
                    let args = serde_json::to_string(&input)?;
                    tool_calls.push(json!({
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": args
                        }
                    }));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "unsupported anthropic assistant content type `{t}`"
                    )));
                }
            }
        }
        return Ok((text_parts, tool_calls));
    }
    Ok((vec![], vec![]))
}

fn anthropic_tools_to_openai(tools: &Value) -> Result<Value, ConversionError> {
    let arr = tools
        .as_array()
        .ok_or_else(|| ConversionError::invalid("anthropic.tools must be array"))?;
    let mut out = Vec::new();
    for t in arr {
        let name = t
            .get("name")
            .and_then(|x| x.as_str())
            .ok_or_else(|| ConversionError::invalid("tool missing name"))?;
        let desc = t.get("description").cloned().unwrap_or(Value::Null);
        let schema = t
            .get("input_schema")
            .cloned()
            .unwrap_or_else(|| json!({"type":"object","properties":{}}));
        out.push(json!({
            "type": "function",
            "function": {
                "name": name,
                "description": desc,
                "parameters": schema
            }
        }));
    }
    Ok(Value::Array(out))
}

fn anthropic_tool_choice_to_openai(tc: &Value) -> Result<Value, ConversionError> {
    if tc.is_string() {
        return Ok(tc.clone());
    }
    let t = tc.get("type").and_then(|x| x.as_str()).unwrap_or("");
    match t {
        "auto" | "any" => Ok(json!(t)),
        "tool" => {
            let name = tc
                .get("name")
                .and_then(|x| x.as_str())
                .ok_or_else(|| ConversionError::invalid("tool_choice.tool missing name"))?;
            Ok(json!({
                "type": "function",
                "function": { "name": name }
            }))
        }
        _ => Ok(tc.clone()),
    }
}

fn responses_request_to_chat(r: &Value) -> Result<Value, ConversionError> {
    let mut messages = Vec::new();
    if let Some(instr) = r.get("instructions") {
        if !instr.is_null() {
            let content = if instr.is_string() {
                instr.clone()
            } else {
                responses_instructions_to_content(instr)?
            };
            messages.push(json!({ "role": "system", "content": content }));
        }
    }
    match r.get("input") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                messages.push(json!({ "role": "user", "content": s }));
            }
        }
        Some(Value::Array(items)) => {
            for item in items {
                messages.extend(responses_input_item_to_messages(item)?);
            }
        }
        Some(Value::Null) => {}
        None => {}
        Some(other) => {
            return Err(ConversionError::invalid(format!(
                "responses.input must be string, array or null, got {other}"
            )));
        }
    }
    let mut out = json!({
        "model": r.get("model").cloned().unwrap_or(Value::Null),
        "messages": messages,
    });
    if let Some(tools) = r.get("tools") {
        out["tools"] = responses_tools_to_chat_tools(tools)?;
    }
    if let Some(tc) = r.get("tool_choice") {
        out["tool_choice"] = tc.clone();
    }
    if let Some(s) = r.get("stream") {
        out["stream"] = s.clone();
    }
    if let Some(t) = r.get("temperature") {
        out["temperature"] = t.clone();
    }
    if let Some(t) = r.get("top_p") {
        out["top_p"] = t.clone();
    }
    if let Some(m) = r.get("max_output_tokens") {
        out["max_completion_tokens"] = m.clone();
    }
    Ok(out)
}

fn responses_instructions_to_content(v: &Value) -> Result<Value, ConversionError> {
    if let Some(arr) = v.as_array() {
        let mut parts = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if t == "input_text" || t == "text" {
                parts.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                }));
            } else {
                return Err(ConversionError::unsupported(format!(
                    "responses.instructions block `{t}` is not supported"
                )));
            }
        }
        return Ok(Value::Array(parts));
    }
    Err(ConversionError::invalid(
        "responses.instructions must be string or array",
    ))
}

fn responses_input_item_to_messages(item: &Value) -> Result<Vec<Value>, ConversionError> {
    let ty = item.get("type").and_then(|x| x.as_str()).unwrap_or("");
    match ty {
        "message" => {
            let role = item
                .get("role")
                .and_then(|x| x.as_str())
                .unwrap_or("user");
            let role = match role {
                "developer" => "system",
                r => r,
            };
            let content = responses_message_content_to_openai(item.get("content"))?;
            Ok(vec![json!({ "role": role, "content": content })])
        }
        "function_call_output" => {
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("tool_call_id"))
                .and_then(|x| x.as_str())
                .ok_or_else(|| ConversionError::invalid("function_call_output missing call_id"))?;
            let output = item.get("output").cloned().unwrap_or(Value::Null);
            let text = if output.is_string() {
                output.as_str().unwrap().to_string()
            } else {
                output.to_string()
            };
            Ok(vec![json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": text
            })])
        }
        "reasoning" => Err(ConversionError::unsupported(
            "responses input item type `reasoning` cannot be mapped to Anthropic/OpenAI Chat in this proxy version",
        )),
        _ => Err(ConversionError::unsupported(format!(
            "responses input item type `{ty}` is not supported"
        ))),
    }
}

fn responses_message_content_to_openai(c: Option<&Value>) -> Result<Value, ConversionError> {
    let c = c.ok_or_else(|| ConversionError::invalid("responses message missing content"))?;
    if c.is_string() {
        return Ok(c.clone());
    }
    if let Some(arr) = c.as_array() {
        let mut out = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "input_text" | "output_text" | "text" => {
                    out.push(json!({
                        "type": "text",
                        "text": b.get("text").cloned().unwrap_or(Value::Null)
                    }));
                }
                "input_image" => {
                    if let Some(url) = b.get("image_url").and_then(|u| u.as_str()) {
                        out.push(json!({
                            "type": "image_url",
                            "image_url": { "url": url, "detail": b.get("detail").cloned().unwrap_or(Value::Null) }
                        }));
                    } else if let Some(fid) = b.get("file_id").and_then(|x| x.as_str()) {
                        return Err(ConversionError::unsupported(format!(
                            "responses input_image with file_id `{fid}` requires OpenAI Files API; not supported in proxy conversion"
                        )));
                    } else {
                        return Err(ConversionError::invalid(
                            "input_image requires image_url or file_id",
                        ));
                    }
                }
                "input_audio" => {
                    return Err(ConversionError::unsupported(
                        "responses input_audio cannot be converted to Anthropic Messages or legacy Chat in this proxy build",
                    ));
                }
                "input_file" => {
                    return Err(ConversionError::unsupported(
                        "responses input_file is not supported in cross-protocol conversion",
                    ));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "responses message content type `{t}` is not supported"
                    )));
                }
            }
        }
        return Ok(Value::Array(out));
    }
    Err(ConversionError::invalid(
        "responses message content must be string or array",
    ))
}

fn responses_tools_to_chat_tools(tools: &Value) -> Result<Value, ConversionError> {
    let Some(arr) = tools.as_array() else {
        return Ok(tools.clone());
    };
    let mut out = Vec::new();
    for t in arr {
        if t.get("type").and_then(|x| x.as_str()) == Some("function") {
            out.push(t.clone());
            continue;
        }
        if let Some(name) = t.get("name").and_then(|x| x.as_str()) {
            let desc = t.get("description").cloned().unwrap_or(Value::Null);
            let params = t
                .get("parameters")
                .or_else(|| t.get("input_schema"))
                .cloned()
                .unwrap_or_else(|| json!({"type":"object","properties":{}}));
            out.push(json!({
                "type": "function",
                "function": { "name": name, "description": desc, "parameters": params }
            }));
            continue;
        }
        return Err(ConversionError::unsupported(
            "unsupported tool definition in responses.tools",
        ));
    }
    Ok(Value::Array(out))
}

fn merge_chat_common_fields(out: &mut Value, src: &Value) {
    for key in [
        "temperature",
        "top_p",
        "stop",
        "n",
        "presence_penalty",
        "frequency_penalty",
    ] {
        if let Some(v) = src.get(key) {
            out[key] = v.clone();
        }
    }
}

fn chat_request_to_anthropic(chat: &Value) -> Result<Value, ConversionError> {
    let messages = chat
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| ConversionError::invalid("chat.messages must be array"))?;
    let (system, anth_msgs) = openai_messages_to_anthropic(messages)?;
    let mut out = json!({
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "messages": anth_msgs,
        "max_tokens": chat
            .get("max_tokens")
            .or_else(|| chat.get("max_completion_tokens"))
            .cloned()
            .unwrap_or(json!(4096)),
    });
    if let Some(s) = system {
        out["system"] = s;
    }
    if let Some(tools) = chat.get("tools") {
        out["tools"] = openai_tools_to_anthropic(tools)?;
    }
    if let Some(tc) = chat.get("tool_choice") {
        out["tool_choice"] = openai_tool_choice_to_anthropic(tc)?;
    }
    if let Some(s) = chat.get("stream") {
        out["stream"] = s.clone();
    }
    if let Some(t) = chat.get("temperature") {
        out["temperature"] = t.clone();
    }
    if let Some(t) = chat.get("top_p") {
        out["top_p"] = t.clone();
    }
    if let Some(m) = chat.get("metadata") {
        out["metadata"] = m.clone();
    }
    Ok(out)
}

fn openai_messages_to_anthropic(
    messages: &[Value],
) -> Result<(Option<Value>, Vec<Value>), ConversionError> {
    let mut system_parts: Vec<Value> = Vec::new();
    let mut out_msgs: Vec<Value> = Vec::new();
    for m in messages {
        let role = m
            .get("role")
            .and_then(|r| r.as_str())
            .ok_or_else(|| ConversionError::invalid("chat message missing role"))?;
        match role {
            "system" => {
                system_parts.push(json!({
                    "type": "text",
                    "text": message_content_to_plain_or_text_block(m.get("content"))?
                }));
            }
            "user" => {
                out_msgs.push(json!({
                    "role": "user",
                    "content": openai_user_assistant_content_to_anthropic(m.get("content"), true)?
                }));
            }
            "assistant" => {
                let mut blocks =
                    openai_user_assistant_content_to_anthropic(m.get("content"), false)?;
                if let Some(tc) = m.get("tool_calls").and_then(|x| x.as_array()) {
                    for call in tc {
                        let id = call.get("id").and_then(|x| x.as_str()).unwrap_or("");
                        let fnobj = call.get("function");
                        let name = fnobj
                            .and_then(|f| f.get("name"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let args_str = fnobj
                            .and_then(|f| f.get("arguments"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("{}");
                        let input: Value = serde_json::from_str(args_str).unwrap_or(json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": input
                        }));
                    }
                }
                out_msgs.push(json!({ "role": "assistant", "content": Value::Array(blocks) }));
            }
            "tool" => {
                let id = m
                    .get("tool_call_id")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| ConversionError::invalid("tool message missing tool_call_id"))?;
                let content = m.get("content").cloned().unwrap_or(Value::Null);
                out_msgs.push(json!({
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": id,
                        "content": tool_result_content_to_anthropic_string(&content)
                    }]
                }));
            }
            _ => {
                return Err(ConversionError::unsupported(format!(
                    "chat message role `{role}` is not supported for Anthropic upstream"
                )));
            }
        }
    }
    let system = if system_parts.is_empty() {
        None
    } else if system_parts.len() == 1 {
        Some(system_parts[0]["text"].clone())
    } else {
        Some(Value::Array(system_parts))
    };
    Ok((system, out_msgs))
}

fn tool_result_content_to_anthropic_string(c: &Value) -> Value {
    if c.is_string() {
        c.clone()
    } else {
        Value::String(c.to_string())
    }
}

fn message_content_to_plain_or_text_block(c: Option<&Value>) -> Result<String, ConversionError> {
    let c = c.ok_or_else(|| ConversionError::invalid("message missing content"))?;
    if let Some(s) = c.as_str() {
        return Ok(s.to_string());
    }
    if let Some(arr) = c.as_array() {
        let mut s = String::new();
        for b in arr {
            if b.get("type").and_then(|x| x.as_str()) == Some("text") {
                if let Some(t) = b.get("text").and_then(|x| x.as_str()) {
                    s.push_str(t);
                }
            } else {
                return Err(ConversionError::unsupported(
                    "system message only supports text parts in anthropic conversion",
                ));
            }
        }
        return Ok(s);
    }
    Err(ConversionError::invalid("invalid message content"))
}

fn openai_user_assistant_content_to_anthropic(
    c: Option<&Value>,
    is_user: bool,
) -> Result<Vec<Value>, ConversionError> {
    let c = c.ok_or_else(|| ConversionError::invalid("message missing content"))?;
    if let Some(s) = c.as_str() {
        return Ok(vec![json!({ "type": "text", "text": s })]);
    }
    if let Some(arr) = c.as_array() {
        let mut blocks = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => blocks.push(json!({
                    "type": "text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                "image_url" => {
                    let url = b
                        .pointer("/image_url/url")
                        .and_then(|x| x.as_str())
                        .ok_or_else(|| ConversionError::invalid("image_url.url missing"))?;
                    if let Some(rest) = url.strip_prefix("data:") {
                        let (mime, b64) = parse_data_url(rest)?;
                        blocks.push(json!({
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": mime,
                                "data": b64
                            }
                        }));
                    } else {
                        blocks.push(json!({
                            "type": "image",
                            "source": { "type": "url", "url": url }
                        }));
                    }
                }
                "input_audio" | "audio_url" => {
                    return Err(ConversionError::unsupported(
                        "OpenAI audio parts cannot be converted to Anthropic Messages in this proxy build",
                    ));
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "openai content part `{t}` is not supported for anthropic upstream"
                    )));
                }
            }
        }
        if !is_user {
            let has_non_text = blocks
                .iter()
                .any(|x| x.get("type").and_then(|t| t.as_str()) != Some("text"));
            if has_non_text && blocks.iter().any(|x| x.get("type") == Some(&json!("text"))) {
                // assistant with tool_use handled outside
            }
        }
        return Ok(blocks);
    }
    Err(ConversionError::invalid(
        "message content must be string or array",
    ))
}

fn parse_data_url(rest: &str) -> Result<(String, String), ConversionError> {
    let parts: Vec<&str> = rest.splitn(2, ";base64,").collect();
    if parts.len() != 2 {
        return Err(ConversionError::invalid("invalid data URL for image"));
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

fn openai_tools_to_anthropic(tools: &Value) -> Result<Value, ConversionError> {
    let arr = tools
        .as_array()
        .ok_or_else(|| ConversionError::invalid("tools must be array"))?;
    let mut out = Vec::new();
    for t in arr {
        let fnobj = t.get("function");
        let name = fnobj
            .and_then(|f| f.get("name"))
            .and_then(|x| x.as_str())
            .ok_or_else(|| ConversionError::invalid("tool.function.name missing"))?;
        let desc = fnobj.and_then(|f| f.get("description")).cloned();
        let params = fnobj
            .and_then(|f| f.get("parameters"))
            .cloned()
            .unwrap_or_else(|| json!({"type":"object","properties":{}}));
        let mut obj = json!({
            "name": name,
            "input_schema": params
        });
        if let Some(d) = desc {
            obj["description"] = d;
        }
        out.push(obj);
    }
    Ok(Value::Array(out))
}

fn openai_tool_choice_to_anthropic(tc: &Value) -> Result<Value, ConversionError> {
    if tc.is_string() {
        return Ok(json!({ "type": tc.as_str().unwrap_or("auto") }));
    }
    if tc.get("type").and_then(|x| x.as_str()) == Some("function") {
        let name = tc
            .pointer("/function/name")
            .and_then(|x| x.as_str())
            .ok_or_else(|| ConversionError::invalid("tool_choice.function.name missing"))?;
        return Ok(json!({ "type": "tool", "name": name }));
    }
    Ok(tc.clone())
}

fn chat_request_to_responses(chat: &Value, original: &Value) -> Result<Value, ConversionError> {
    let messages = chat
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| ConversionError::invalid("chat.messages must be array"))?;
    let mut input = Vec::new();
    let mut instructions: Option<Value> = None;
    for m in messages {
        let role = m
            .get("role")
            .and_then(|r| r.as_str())
            .ok_or_else(|| ConversionError::invalid("chat message missing role"))?;
        match role {
            "system" => {
                let content = chat_message_to_responses_input_content(m.get("content"))?;
                if instructions.is_none() {
                    instructions = Some(Value::Array(vec![]));
                }
                if let Some(Value::Array(ref mut arr)) = instructions {
                    arr.extend(content_as_instruction_array(content)?);
                }
            }
            "user" => {
                let content = chat_message_to_responses_input_content(m.get("content"))?;
                input.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": content
                }));
            }
            "assistant" => {
                let content = chat_message_to_responses_input_content(m.get("content"))?;
                if !content.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": content
                    }));
                }
                if let Some(tc) = m.get("tool_calls").and_then(|x| x.as_array()) {
                    for call in tc {
                        let id = call.get("id").and_then(|x| x.as_str()).unwrap_or("");
                        let fnobj = call.get("function");
                        let name = fnobj
                            .and_then(|f| f.get("name"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let args = fnobj
                            .and_then(|f| f.get("arguments"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("{}");
                        input.push(json!({
                            "type": "function_call",
                            "id": id,
                            "call_id": id,
                            "name": name,
                            "arguments": args,
                            "status": "completed"
                        }));
                    }
                }
            }
            "tool" => {
                let call_id = m
                    .get("tool_call_id")
                    .and_then(|x| x.as_str())
                    .ok_or_else(|| ConversionError::invalid("tool message missing tool_call_id"))?;
                let content = m.get("content").cloned().unwrap_or(Value::Null);
                let output = if content.is_string() {
                    content.as_str().unwrap().to_string()
                } else {
                    content.to_string()
                };
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": call_id,
                    "output": output
                }));
            }
            _ => {
                return Err(ConversionError::unsupported(format!(
                    "chat role `{role}` is not supported for Responses upstream in this conversion path"
                )));
            }
        }
    }
    let mut out = json!({
        "model": chat.get("model").cloned().unwrap_or(Value::Null),
        "input": Value::Array(input),
    });
    if let Some(instr) = instructions {
        if !instr.as_array().map(|a| a.is_empty()).unwrap_or(true) {
            out["instructions"] = instr;
        }
    }
    if let Some(tools) = chat.get("tools") {
        out["tools"] = tools.clone();
    }
    if let Some(tc) = chat.get("tool_choice") {
        out["tool_choice"] = tc.clone();
    }
    if let Some(s) = chat.get("stream") {
        out["stream"] = s.clone();
    }
    if let Some(t) = chat.get("temperature") {
        out["temperature"] = t.clone();
    }
    if let Some(t) = chat.get("top_p") {
        out["top_p"] = t.clone();
    }
    if let Some(m) = chat
        .get("max_completion_tokens")
        .or_else(|| chat.get("max_tokens"))
    {
        out["max_output_tokens"] = m.clone();
    }
    for key in [
        "previous_response_id",
        "conversation",
        "parallel_tool_calls",
        "store",
        "metadata",
        "service_tier",
        "reasoning",
        "text",
        "truncation",
    ] {
        if let Some(v) = original.get(key) {
            out[key] = v.clone();
        }
    }
    Ok(out)
}

fn content_as_instruction_array(content: Vec<Value>) -> Result<Vec<Value>, ConversionError> {
    let mut v = Vec::new();
    for c in content {
        if c.get("type").and_then(|x| x.as_str()) == Some("input_text") {
            v.push(c);
        } else if c.get("type").and_then(|x| x.as_str()) == Some("text") {
            v.push(json!({
                "type": "input_text",
                "text": c.get("text").cloned().unwrap_or(Value::Null)
            }));
        } else {
            return Err(ConversionError::unsupported(
                "system content block not mappable to responses.instructions",
            ));
        }
    }
    Ok(v)
}

fn chat_message_to_responses_input_content(
    c: Option<&Value>,
) -> Result<Vec<Value>, ConversionError> {
    let c = match c {
        None | Some(Value::Null) => return Ok(vec![]),
        Some(v) => v,
    };
    if let Some(s) = c.as_str() {
        if s.is_empty() {
            return Ok(vec![]);
        }
        return Ok(vec![json!({ "type": "input_text", "text": s })]);
    }
    if let Some(arr) = c.as_array() {
        let mut out = Vec::new();
        for b in arr {
            let t = b.get("type").and_then(|x| x.as_str()).unwrap_or("");
            match t {
                "text" => out.push(json!({
                    "type": "input_text",
                    "text": b.get("text").cloned().unwrap_or(Value::Null)
                })),
                "image_url" => {
                    let url = b
                        .pointer("/image_url/url")
                        .and_then(|x| x.as_str())
                        .ok_or_else(|| ConversionError::invalid("image_url.url missing"))?;
                    let mut img = json!({
                        "type": "input_image",
                        "image_url": url
                    });
                    if let Some(d) = b.pointer("/image_url/detail") {
                        img["detail"] = d.clone();
                    }
                    out.push(img);
                }
                _ => {
                    return Err(ConversionError::unsupported(format!(
                        "chat content part `{t}` is not supported for Responses upstream"
                    )));
                }
            }
        }
        return Ok(out);
    }
    Err(ConversionError::invalid(
        "message content must be string or array",
    ))
}
