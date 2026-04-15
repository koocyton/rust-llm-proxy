//! SSE 流式协议桥：在 OpenAI Chat / OpenAI Responses / Anthropic 的 SSE 帧之间转换。
//! 通过「先 Anthropic↔Chat，再 Chat↔Responses」链式组合覆盖全部矩阵。

use std::io;
use std::pin::Pin;

use async_stream::stream;
use bytes::Bytes;
use futures::Stream;
use futures::StreamExt;
use futures::TryStreamExt;
use serde_json::{json, Value};

use crate::config::UpstreamProtocol;

pub type IoByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, io::Error>> + Send>>;

pub fn map_reqwest_stream_to_io(
    s: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static,
) -> IoByteStream {
    Box::pin(s.map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string())))
}

/// 将上游 SSE 字节流转换为下游期望的 SSE 格式。
pub fn adapt_upstream_sse_to_downstream(
    downstream: UpstreamProtocol,
    upstream: UpstreamProtocol,
    inner: IoByteStream,
) -> IoByteStream {
    match (upstream, downstream) {
        (UpstreamProtocol::OpenAiChat, UpstreamProtocol::Anthropic) => {
            Box::pin(sse_openai_chat_to_anthropic(inner))
        }
        (UpstreamProtocol::Anthropic, UpstreamProtocol::OpenAiChat) => {
            Box::pin(sse_anthropic_to_openai_chat(inner))
        }
        (UpstreamProtocol::OpenAiChat, UpstreamProtocol::OpenAiResponses) => {
            Box::pin(sse_openai_chat_to_responses(inner))
        }
        (UpstreamProtocol::OpenAiResponses, UpstreamProtocol::OpenAiChat) => {
            Box::pin(sse_responses_to_openai_chat(inner))
        }
        (UpstreamProtocol::Anthropic, UpstreamProtocol::OpenAiResponses) => Box::pin(
            sse_openai_chat_to_responses(Box::pin(sse_anthropic_to_openai_chat(inner))),
        ),
        (UpstreamProtocol::OpenAiResponses, UpstreamProtocol::Anthropic) => Box::pin(
            sse_openai_chat_to_anthropic(Box::pin(sse_responses_to_openai_chat(inner))),
        ),
        _ => inner,
    }
}

fn take_one_sse_block(acc: &mut Vec<u8>) -> Option<String> {
    if let Some(pos) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
        let taken: Vec<u8> = acc.drain(..pos + 4).collect();
        return Some(String::from_utf8_lossy(&taken).to_string());
    }
    if let Some(pos) = acc.windows(2).position(|w| w == b"\n\n") {
        let taken: Vec<u8> = acc.drain(..pos + 2).collect();
        return Some(String::from_utf8_lossy(&taken).to_string());
    }
    None
}

fn parse_data_lines(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in block.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("data:") {
            let rest = rest.trim();
            if !rest.is_empty() {
                out.push(rest.to_string());
            }
        }
    }
    out
}

fn parse_sse_block(block: &str) -> (Option<String>, Vec<String>) {
    let mut event = None;
    let mut datas = Vec::new();
    for line in block.lines() {
        let t = line.trim();
        if let Some(e) = t.strip_prefix("event:") {
            event = Some(e.trim().to_string());
        } else if let Some(d) = t.strip_prefix("data:") {
            let d = d.trim();
            if !d.is_empty() {
                datas.push(d.to_string());
            }
        }
    }
    (event, datas)
}

fn sse_data_line(obj: &Value) -> String {
    format!("data: {}\n\n", serde_json::to_string(obj).unwrap())
}

fn sse_event_line(event: &str, obj: &Value) -> String {
    format!(
        "event: {}\ndata: {}\n\n",
        event,
        serde_json::to_string(obj).unwrap()
    )
}

// --- OpenAI Chat SSE -> Anthropic SSE ---

fn sse_openai_chat_to_anthropic(
    inner: IoByteStream,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send {
    stream! {
        let mut acc: Vec<u8> = Vec::new();
        let mut st = ChatToAnthropic::default();
        let mut inner = inner;
        while let Some(item) = inner.next().await {
            match item {
                Err(e) => yield Err(e),
                Ok(chunk) => {
                    acc.extend_from_slice(&chunk[..]);
                    while let Some(block) = take_one_sse_block(&mut acc) {
                        match st.feed_openai_block(&block) {
                            Err(e) => yield Err(e),
                            Ok(lines) => for ln in lines { yield Ok(Bytes::from(ln)); }
                        }
                    }
                }
            }
        }
        match st.flush() {
            Err(e) => yield Err(e),
            Ok(lines) => for ln in lines { yield Ok(Bytes::from(ln)); }
        }
    }
}

#[derive(Default)]
struct ChatToAnthropic {
    msg_id: Option<String>,
    text_block_open: bool,
    saw_done: bool,
}

impl ChatToAnthropic {
    fn msg_id(&mut self) -> String {
        self.msg_id
            .get_or_insert_with(|| format!("msg_{}", uuid::Uuid::new_v4().simple()))
            .clone()
    }

    fn feed_openai_block(&mut self, block: &str) -> Result<Vec<String>, io::Error> {
        let mut out = Vec::new();
        for data in parse_data_lines(block) {
            if data == "[DONE]" {
                self.saw_done = true;
                out.extend(self.close_text_and_message()?);
                continue;
            }
            let v: Value = serde_json::from_str(&data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let content = v
                .pointer("/choices/0/delta/content")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty());
            if let Some(t) = content {
                if !self.text_block_open {
                    self.text_block_open = true;
                    let mid = self.msg_id();
                    out.push(sse_event_line(
                        "message_start",
                        &json!({
                            "type": "message_start",
                            "message": {
                                "id": mid,
                                "type": "message",
                                "role": "assistant",
                                "model": v.get("model").cloned().unwrap_or(json!("")),
                                "content": [],
                                "stop_reason": Value::Null,
                                "usage": {"input_tokens": 0, "output_tokens": 0}
                            }
                        }),
                    ));
                    out.push(sse_event_line(
                        "content_block_start",
                        &json!({
                            "type": "content_block_start",
                            "index": 0,
                            "content_block": { "type": "text", "text": "" }
                        }),
                    ));
                }
                out.push(sse_event_line(
                    "content_block_delta",
                    &json!({
                        "type": "content_block_delta",
                        "index": 0,
                        "delta": { "type": "text_delta", "text": t }
                    }),
                ));
            }
            if let Some(fr) = v
                .pointer("/choices/0/finish_reason")
                .and_then(|x| x.as_str())
            {
                if !fr.is_empty() && fr != "null" {
                    if self.text_block_open {
                        out.extend(self.close_text_and_message()?);
                        self.text_block_open = false;
                    }
                }
            }
        }
        Ok(out)
    }

    fn close_text_and_message(&mut self) -> Result<Vec<String>, io::Error> {
        let mut out = Vec::new();
        if self.text_block_open {
            out.push(sse_event_line(
                "content_block_stop",
                &json!({ "type": "content_block_stop", "index": 0 }),
            ));
            out.push(sse_event_line(
                "message_delta",
                &json!({
                    "type": "message_delta",
                    "delta": { "stop_reason": "end_turn", "stop_sequence": Value::Null }
                }),
            ));
            out.push(sse_event_line(
                "message_stop",
                &json!({ "type": "message_stop" }),
            ));
            self.text_block_open = false;
        }
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<String>, io::Error> {
        if !self.saw_done && self.text_block_open {
            return self.close_text_and_message();
        }
        Ok(vec![])
    }
}

// --- Anthropic SSE -> OpenAI Chat SSE ---

fn sse_anthropic_to_openai_chat(
    inner: IoByteStream,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send {
    stream! {
        let mut acc: Vec<u8> = Vec::new();
        let mut st = AnthropicToChat::default();
        let mut inner = inner;
        while let Some(item) = inner.next().await {
            match item {
                Err(e) => yield Err(e),
                Ok(chunk) => {
                    acc.extend_from_slice(&chunk[..]);
                    while let Some(block) = take_one_sse_block(&mut acc) {
                        match st.feed_anthropic_block(&block) {
                            Err(e) => yield Err(e),
                            Ok(lines) => for ln in lines { yield Ok(Bytes::from(ln)); }
                        }
                    }
                }
            }
        }
        for ln in st.flush() {
            yield Ok(Bytes::from(ln));
        }
    }
}

#[derive(Default)]
struct AnthropicToChat {
    chunk_id: Option<String>,
    created: u64,
    model: String,
    sent_role: bool,
    done_sent: bool,
}

impl AnthropicToChat {
    fn chunk_id(&mut self) -> String {
        self.chunk_id
            .get_or_insert_with(|| format!("chatcmpl_{}", uuid::Uuid::new_v4().simple()))
            .clone()
    }

    fn feed_anthropic_block(&mut self, block: &str) -> Result<Vec<String>, io::Error> {
        let mut out = Vec::new();
        let (event, datas) = parse_sse_block(block);
        let ev = event.as_deref().unwrap_or("");
        for data in datas {
            let v: Value = serde_json::from_str(&data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if ty == "message_start" {
                if let Some(m) = v.pointer("/message/model").and_then(|x| x.as_str()) {
                    self.model = m.to_string();
                }
                self.created = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                continue;
            }
            if ty == "content_block_delta" || ev == "content_block_delta" {
                let d_ty = v
                    .pointer("/delta/type")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                if d_ty != "text_delta" {
                    continue;
                }
                if let Some(text) = v.pointer("/delta/text").and_then(|x| x.as_str()) {
                    if text.is_empty() {
                        continue;
                    }
                    if !self.sent_role {
                        self.sent_role = true;
                        let id = self.chunk_id();
                        let chunk = json!({
                            "id": id,
                            "object": "chat.completion.chunk",
                            "created": self.created,
                            "model": self.model,
                            "choices": [{
                                "index": 0,
                                "delta": { "role": "assistant", "content": "" },
                                "finish_reason": Value::Null
                            }]
                        });
                        out.push(sse_data_line(&chunk));
                    }
                    let id = self.chunk_id();
                    let chunk = json!({
                        "id": id,
                        "object": "chat.completion.chunk",
                        "created": self.created,
                        "model": self.model,
                        "choices": [{
                            "index": 0,
                            "delta": { "content": text },
                            "finish_reason": Value::Null
                        }]
                    });
                    out.push(sse_data_line(&chunk));
                }
            }
            if ty == "message_stop" || ev == "message_stop" {
                if !self.done_sent {
                    self.done_sent = true;
                    out.push("data: [DONE]\n\n".to_string());
                }
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Vec<String> {
        if !self.done_sent {
            self.done_sent = true;
            return vec!["data: [DONE]\n\n".to_string()];
        }
        vec![]
    }
}

// --- OpenAI Chat SSE -> Responses SSE ---

fn sse_openai_chat_to_responses(
    inner: IoByteStream,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send {
    stream! {
        let mut acc: Vec<u8> = Vec::new();
        let mut st = ChatToResponses::default();
        let mut inner = inner;
        while let Some(item) = inner.next().await {
            match item {
                Err(e) => yield Err(e),
                Ok(chunk) => {
                    acc.extend_from_slice(&chunk[..]);
                    while let Some(block) = take_one_sse_block(&mut acc) {
                        match st.feed_openai_block(&block) {
                            Err(e) => yield Err(e),
                            Ok(lines) => for ln in lines { yield Ok(Bytes::from(ln)); }
                        }
                    }
                }
            }
        }
        for ln in st.flush() {
            yield Ok(Bytes::from(ln));
        }
    }
}

#[derive(Default)]
struct ChatToResponses {
    resp_id: Option<String>,
    item_id: Option<String>,
    preamble: bool,
    saw_done: bool,
}

impl ChatToResponses {
    fn resp_id(&mut self) -> String {
        self.resp_id
            .get_or_insert_with(|| format!("resp_{}", uuid::Uuid::new_v4().simple()))
            .clone()
    }

    fn item_id(&mut self) -> String {
        self.item_id
            .get_or_insert_with(|| format!("msg_{}", uuid::Uuid::new_v4().simple()))
            .clone()
    }

    fn ensure_preamble(&mut self, model: &str) -> Vec<String> {
        if self.preamble {
            return vec![];
        }
        self.preamble = true;
        let rid = self.resp_id();
        let iid = self.item_id();
        vec![
            sse_event_line(
                "response.created",
                &json!({
                    "type": "response.created",
                    "response": {
                        "id": rid,
                        "object": "response",
                        "created_at": std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0),
                        "status": "in_progress",
                        "model": model,
                        "output": []
                    }
                }),
            ),
            sse_event_line(
                "response.output_item.added",
                &json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": {
                        "id": iid,
                        "type": "message",
                        "status": "in_progress",
                        "role": "assistant",
                        "content": []
                    }
                }),
            ),
        ]
    }

    fn feed_openai_block(&mut self, block: &str) -> Result<Vec<String>, io::Error> {
        let mut out = Vec::new();
        for data in parse_data_lines(block) {
            if data == "[DONE]" {
                self.saw_done = true;
                let iid = self.item_id();
                out.push(sse_event_line(
                    "response.output_text.done",
                    &json!({
                        "type": "response.output_text.done",
                        "item_id": iid,
                        "output_index": 0,
                        "content_index": 0,
                        "text": ""
                    }),
                ));
                out.push(sse_event_line(
                    "response.completed",
                    &json!({ "type": "response.completed", "response": { "id": self.resp_id(), "status": "completed" } }),
                ));
                continue;
            }
            let v: Value = serde_json::from_str(&data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let model = v.get("model").and_then(|x| x.as_str()).unwrap_or("");
            if let Some(t) = v
                .pointer("/choices/0/delta/content")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
            {
                out.extend(self.ensure_preamble(model));
                let iid = self.item_id();
                out.push(sse_event_line(
                    "response.output_text.delta",
                    &json!({
                        "type": "response.output_text.delta",
                        "item_id": iid,
                        "output_index": 0,
                        "content_index": 0,
                        "delta": t
                    }),
                ));
            }
            if let Some(fr) = v
                .pointer("/choices/0/finish_reason")
                .and_then(|x| x.as_str())
            {
                if !fr.is_empty() {
                    out.extend(self.ensure_preamble(model));
                    let iid = self.item_id();
                    out.push(sse_event_line(
                        "response.output_text.done",
                        &json!({
                            "type": "response.output_text.done",
                            "item_id": iid,
                            "output_index": 0,
                            "content_index": 0,
                            "text": ""
                        }),
                    ));
                }
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Vec<String> {
        if !self.saw_done && self.preamble {
            return vec![sse_event_line(
                "response.completed",
                &json!({ "type": "response.completed", "response": { "id": self.resp_id(), "status": "completed" } }),
            )];
        }
        vec![]
    }
}

// --- Responses SSE -> OpenAI Chat SSE ---

fn sse_responses_to_openai_chat(
    inner: IoByteStream,
) -> impl Stream<Item = Result<Bytes, io::Error>> + Send {
    stream! {
        let mut acc: Vec<u8> = Vec::new();
        let mut st = ResponsesToChat::default();
        let mut inner = inner;
        while let Some(item) = inner.next().await {
            match item {
                Err(e) => yield Err(e),
                Ok(chunk) => {
                    acc.extend_from_slice(&chunk[..]);
                    while let Some(block) = take_one_sse_block(&mut acc) {
                        match st.feed_responses_block(&block) {
                            Err(e) => yield Err(e),
                            Ok(lines) => for ln in lines { yield Ok(Bytes::from(ln)); }
                        }
                    }
                }
            }
        }
        for ln in st.flush() {
            yield Ok(Bytes::from(ln));
        }
    }
}

#[derive(Default)]
struct ResponsesToChat {
    chunk_id: Option<String>,
    created: u64,
    model: String,
    sent_role: bool,
    done_sent: bool,
}

impl ResponsesToChat {
    fn chunk_id(&mut self) -> String {
        self.chunk_id
            .get_or_insert_with(|| format!("chatcmpl_{}", uuid::Uuid::new_v4().simple()))
            .clone()
    }

    fn feed_responses_block(&mut self, block: &str) -> Result<Vec<String>, io::Error> {
        let mut out = Vec::new();
        let (_ev, datas) = parse_sse_block(block);
        for data in datas {
            let v: Value = serde_json::from_str(&data)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
            let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
            if ty == "response.created" {
                if let Some(m) = v.pointer("/response/model").and_then(|x| x.as_str()) {
                    self.model = m.to_string();
                }
                self.created = v
                    .pointer("/response/created_at")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(0);
            }
            if ty == "response.output_text.delta" {
                if let Some(d) = v.get("delta").and_then(|x| x.as_str()) {
                    if !d.is_empty() {
                        if !self.sent_role {
                            self.sent_role = true;
                            let id = self.chunk_id();
                            out.push(sse_data_line(&json!({
                                "id": id,
                                "object": "chat.completion.chunk",
                                "created": self.created,
                                "model": self.model,
                                "choices": [{
                                    "index": 0,
                                    "delta": { "role": "assistant", "content": "" },
                                    "finish_reason": Value::Null
                                }]
                            })));
                        }
                        let id = self.chunk_id();
                        out.push(sse_data_line(&json!({
                            "id": id,
                            "object": "chat.completion.chunk",
                            "created": self.created,
                            "model": self.model,
                            "choices": [{
                                "index": 0,
                                "delta": { "content": d },
                                "finish_reason": Value::Null
                            }]
                        })));
                    }
                }
            }
            if ty == "response.completed" {
                if !self.done_sent {
                    self.done_sent = true;
                    out.push("data: [DONE]\n\n".to_string());
                }
            }
        }
        Ok(out)
    }

    fn flush(&mut self) -> Vec<String> {
        if !self.done_sent {
            self.done_sent = true;
            return vec!["data: [DONE]\n\n".to_string()];
        }
        vec![]
    }
}
