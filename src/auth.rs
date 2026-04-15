use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use std::sync::Arc;

use crate::proxy::AppState;

pub async fn check_proxy_auth(
    State(state): State<Arc<AppState>>,
    req: axum::http::Request<axum::body::Body>,
    next: Next,
) -> Response {
    if let Some(ref expected) = state.config.proxy_bearer {
        let ok = req
            .headers()
            .get(AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .map(|s| bearer_matches(s, expected))
            .unwrap_or(false);
        if !ok {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(json!({
                    "error": {
                        "message": "missing or invalid proxy authorization",
                        "type": "proxy_error",
                        "code": "unauthorized"
                    }
                })),
            )
                .into_response();
        }
    }
    next.run(req).await
}

fn bearer_matches(header_value: &str, token: &str) -> bool {
    header_value
        .strip_prefix("Bearer ")
        .or_else(|| header_value.strip_prefix("bearer "))
        .map(|rest| rest.trim() == token)
        .unwrap_or(false)
}
