use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::{Request, StatusCode};
use axum::response::Response;
use futures::StreamExt;
use reqwest::Client;
use serde_json::Value;

use crate::config::{Config, UpstreamProtocol};
use crate::convert;
use crate::convert::stream::{adapt_upstream_sse_to_downstream, map_reqwest_stream_to_io};
use crate::error::AppError;

const FORWARD_REQUEST_HEADERS: &[&str] = &[
    "content-type",
    "accept",
    "openai-beta",
    "anthropic-version",
    "anthropic-beta",
];

fn upstream_path_for(protocol: UpstreamProtocol) -> &'static str {
    match protocol {
        UpstreamProtocol::OpenAiChat => "/v1/chat/completions",
        UpstreamProtocol::OpenAiResponses => "/v1/responses",
        UpstreamProtocol::Anthropic => "/v1/messages",
    }
}

pub struct AppState {
    pub config: Config,
    pub http: Client,
    #[allow(dead_code)]
    pub sessions: Arc<crate::session::SessionStore>,
}

pub fn build_http_client(config: &Config) -> Result<Client, reqwest::Error> {
    Client::builder().timeout(config.request_timeout).build()
}

fn copy_forwardable_headers(
    src: &HeaderMap,
    dst: reqwest::header::HeaderMap,
) -> reqwest::header::HeaderMap {
    let mut out = dst;
    for name in FORWARD_REQUEST_HEADERS {
        if let Some(val) = src.get(*name) {
            if let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_bytes()) {
                if let Ok(v) = reqwest::header::HeaderValue::from_bytes(val.as_bytes()) {
                    out.insert(name, v);
                }
            }
        }
    }
    out
}

fn build_upstream_headers(
    state: &AppState,
    parts: &HeaderMap,
    upstream: UpstreamProtocol,
) -> Result<reqwest::header::HeaderMap, AppError> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers = copy_forwardable_headers(parts, headers);

    if headers.get(CONTENT_TYPE).is_none() {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if headers.get(ACCEPT).is_none() {
        headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    }

    if upstream == UpstreamProtocol::Anthropic
        && !headers.contains_key(reqwest::header::HeaderName::from_static(
            "anthropic-version",
        ))
    {
        headers.insert(
            reqwest::header::HeaderName::from_static("anthropic-version"),
            reqwest::header::HeaderValue::from_static("2023-06-01"),
        );
    }

    let auth = format!("Bearer {}", state.config.upstream_api_key);
    headers.insert(
        AUTHORIZATION,
        reqwest::header::HeaderValue::from_str(&auth).map_err(|e| {
            AppError::Upstream(format!("invalid upstream authorization header: {e}"))
        })?,
    );
    Ok(headers)
}

fn upstream_content_type_axum(upstream: &reqwest::Response) -> Option<axum::http::HeaderValue> {
    upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|ct| axum::http::HeaderValue::from_bytes(ct.as_bytes()).ok())
}

async fn response_from_reqwest(
    upstream: reqwest::Response,
    adapt_sse: bool,
    downstream: UpstreamProtocol,
    upstream_protocol: UpstreamProtocol,
) -> Result<Response, AppError> {
    let status = upstream.status();
    let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);

    let is_sse = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);

    let mut resp = Response::builder().status(axum_status);

    let body = if adapt_sse && downstream != upstream_protocol && is_sse {
        resp = resp.header(
            CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        let stream = map_reqwest_stream_to_io(upstream.bytes_stream());
        let mapped = adapt_upstream_sse_to_downstream(downstream, upstream_protocol, stream);
        Body::from_stream(mapped)
    } else if is_sse {
        if let Some(ct) = upstream_content_type_axum(&upstream) {
            resp = resp.header(CONTENT_TYPE, ct);
        }
        let stream = upstream.bytes_stream().map(|chunk| {
            chunk.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
        });
        Body::from_stream(stream)
    } else {
        if let Some(ct) = upstream_content_type_axum(&upstream) {
            resp = resp.header(CONTENT_TYPE, ct);
        }
        let bytes = upstream
            .bytes()
            .await
            .map_err(|e| AppError::Upstream(format!("read upstream body: {e}")))?;
        Body::from(bytes)
    };

    resp.body(body)
        .map_err(|e| AppError::Upstream(format!("response build: {e}")))
}

async fn post_upstream_json(
    state: &AppState,
    upstream: UpstreamProtocol,
    client_headers: &HeaderMap,
    body: Vec<u8>,
) -> Result<reqwest::Response, AppError> {
    let path = upstream_path_for(upstream);
    let url = format!("{}{}", state.config.upstream_base_url, path);
    let headers = build_upstream_headers(state, client_headers, upstream)?;
    state
        .http
        .post(url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("upstream request failed: {e}")))
}

pub async fn dispatch_proxy(
    downstream: UpstreamProtocol,
    state: &AppState,
    incoming: Request<Body>,
) -> Result<Response, AppError> {
    let upstream = state.config.upstream_protocol;
    let (parts, body) = incoming.into_parts();
    let body_bytes = axum::body::to_bytes(body, state.config.max_body_bytes)
        .await
        .map_err(|_| AppError::BodyTooLarge)?;
    let body_vec = body_bytes.to_vec();

    if downstream == upstream {
        let headers = build_upstream_headers(state, &parts.headers, upstream)?;
        let path = upstream_path_for(upstream);
        let url = format!("{}{}", state.config.upstream_base_url, path);
        let upstream_resp = state
            .http
            .post(url)
            .headers(headers)
            .body(body_vec)
            .send()
            .await
            .map_err(|e| AppError::Upstream(format!("upstream request failed: {e}")))?;
        return response_from_reqwest(upstream_resp, false, downstream, upstream).await;
    }

    let parsed: Value =
        serde_json::from_slice(&body_vec).map_err(|e| AppError::ConversionFailed(e.to_string()))?;
    let upstream_body = convert::maybe_transform_request(downstream, upstream, &parsed)?
        .ok_or_else(|| AppError::ConversionFailed("internal: expected transformed body".into()))?;
    let client_stream = upstream_body
        .get("stream")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);

    let outgoing = serde_json::to_vec(&upstream_body)
        .map_err(|e| AppError::ConversionFailed(e.to_string()))?;

    let upstream_resp = post_upstream_json(state, upstream, &parts.headers, outgoing).await?;

    let is_sse = upstream_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);

    if client_stream || is_sse {
        return response_from_reqwest(upstream_resp, true, downstream, upstream).await;
    }

    let status = upstream_resp.status();
    let axum_status = StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let bytes = upstream_resp
        .bytes()
        .await
        .map_err(|e| AppError::Upstream(format!("read upstream body: {e}")))?;

    let body_val: Value = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::ConversionFailed(format!("upstream non-JSON body: {e}")))?;

    let conv = match convert::maybe_transform_response_json(downstream, upstream, &body_val) {
        Ok(v) => v,
        Err(_) => {
            return Response::builder()
                .status(axum_status)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(bytes))
                .map_err(|e| AppError::Upstream(format!("response build: {e}")));
        }
    };

    if let Some(conv) = conv {
        let out =
            serde_json::to_vec(&conv).map_err(|e| AppError::ConversionFailed(e.to_string()))?;
        return Response::builder()
            .status(axum_status)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(out))
            .map_err(|e| AppError::Upstream(format!("response build: {e}")));
    }

    Response::builder()
        .status(axum_status)
        .header(CONTENT_TYPE, "application/json")
        .body(Body::from(bytes))
        .map_err(|e| AppError::Upstream(format!("response build: {e}")))
}

pub async fn route_chat_completions(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response, AppError> {
    dispatch_proxy(UpstreamProtocol::OpenAiChat, &state, req).await
}

pub async fn route_responses(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response, AppError> {
    dispatch_proxy(UpstreamProtocol::OpenAiResponses, &state, req).await
}

pub async fn route_messages(
    State(state): State<Arc<AppState>>,
    req: Request<Body>,
) -> Result<Response, AppError> {
    dispatch_proxy(UpstreamProtocol::Anthropic, &state, req).await
}
