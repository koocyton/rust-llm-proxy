use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug)]
pub enum AppError {
    #[allow(dead_code)]
    ConversionNotImplemented {
        downstream: &'static str,
        upstream: &'static str,
    },
    /// 协议转换或 JSON 解析失败（请求/响应体不符合预期等）。
    ConversionFailed(String),
    Config(crate::config::ConfigError),
    Upstream(String),
    BodyTooLarge,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            AppError::ConversionNotImplemented {
                downstream,
                upstream,
            } => {
                let body = json!({
                    "error": {
                        "message": format!(
                            "protocol conversion not implemented: downstream={downstream}, upstream={upstream}"
                        ),
                        "type": "proxy_error",
                        "code": "conversion_not_implemented"
                    }
                });
                (StatusCode::NOT_IMPLEMENTED, Json(body)).into_response()
            }
            AppError::Config(e) => {
                let body = json!({
                    "error": {
                        "message": e.to_string(),
                        "type": "proxy_error",
                        "code": "invalid_config"
                    }
                });
                (StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response()
            }
            AppError::Upstream(s) => {
                let body = json!({
                    "error": {
                        "message": s,
                        "type": "proxy_error",
                        "code": "upstream_error"
                    }
                });
                (StatusCode::BAD_GATEWAY, Json(body)).into_response()
            }
            AppError::BodyTooLarge => {
                let body = json!({
                    "error": {
                        "message": "request body too large",
                        "type": "proxy_error",
                        "code": "body_too_large"
                    }
                });
                (StatusCode::PAYLOAD_TOO_LARGE, Json(body)).into_response()
            }
            AppError::ConversionFailed(msg) => {
                let body = json!({
                    "error": {
                        "message": msg,
                        "type": "proxy_error",
                        "code": "conversion_failed"
                    }
                });
                (StatusCode::BAD_REQUEST, Json(body)).into_response()
            }
        }
    }
}

impl From<crate::config::ConfigError> for AppError {
    fn from(value: crate::config::ConfigError) -> Self {
        AppError::Config(value)
    }
}

impl From<crate::convert::ConversionError> for AppError {
    fn from(value: crate::convert::ConversionError) -> Self {
        AppError::ConversionFailed(value.to_string())
    }
}
