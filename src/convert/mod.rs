mod error;
mod request;
mod response;
pub mod stream;

pub use error::ConversionError;
pub use request::{chat_request_to_upstream, incoming_to_chat_request};
pub use response::{chat_completion_response_to_downstream, upstream_response_to_chat_completion};

use serde_json::Value;

use crate::config::UpstreamProtocol;

/// 若下游与上游协议相同则 `None`（调用方应透传原始字节）；否则为转换后的请求 JSON。
pub fn maybe_transform_request(
    downstream: UpstreamProtocol,
    upstream: UpstreamProtocol,
    body: &Value,
) -> Result<Option<Value>, ConversionError> {
    if downstream == upstream {
        return Ok(None);
    }
    let chat = incoming_to_chat_request(downstream, body)?;
    let out = chat_request_to_upstream(upstream, &chat, body)?;
    Ok(Some(out))
}

/// 非流式响应体转换。失败时表示无法安全映射（例如上游错误体），由调用方决定是否透传原文。
pub fn maybe_transform_response_json(
    downstream: UpstreamProtocol,
    upstream: UpstreamProtocol,
    body: &Value,
) -> Result<Option<Value>, ConversionError> {
    if downstream == upstream {
        return Ok(None);
    }
    let chat = upstream_response_to_chat_completion(upstream, body)?;
    let out = chat_completion_response_to_downstream(downstream, &chat)?;
    Ok(Some(out))
}
