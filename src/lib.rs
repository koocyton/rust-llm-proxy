//! rust-llm-mutil-proxy：单上游多下游 LLM 协议代理库。
//! 二进制入口见 `main.rs`。

pub mod auth;
pub mod config;
pub mod convert;
pub mod error;
pub mod proxy;
pub mod session;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use axum::Router;
use tower_http::trace::TraceLayer;

use crate::config::Config;
use crate::proxy::{
    build_http_client, route_chat_completions, route_messages, route_responses, AppState,
};
use crate::session::SessionStore;

pub async fn health_check() -> &'static str {
    "ok"
}

/// 构建与生产环境一致的 Axum `Router`（供集成测试或嵌入其它服务）。
pub fn build_app_router(max_body_limit: usize, state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/v1/chat/completions", post(route_chat_completions))
        .route("/v1/responses", post(route_responses))
        .route("/v1/messages", post(route_messages))
        .layer(DefaultBodyLimit::max(max_body_limit))
        .layer(from_fn_with_state(state.clone(), auth::check_proxy_auth))
        .with_state(state.clone());

    Router::new()
        .route("/healthz", get(health_check))
        .merge(api)
        .layer(TraceLayer::new_for_http())
}

/// 从环境变量启动监听（与原先 `main` 行为一致）。
pub async fn run_from_env() -> Result<(), String> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

        let config = Config::load().map_err(|e| e.to_string())?;
    let listen = config.listen;
    let max_body = config.max_body_bytes;

    let http = build_http_client(&config).map_err(|e| e.to_string())?;
    let sessions = Arc::new(SessionStore::new(Duration::from_secs(24 * 3600)));
    let state = Arc::new(AppState {
        config,
        http,
        sessions,
    });

    let app = build_app_router(max_body, state);

    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("bind {listen}: {e}"))?;

    tracing::info!("listening on http://{listen}");
    axum::serve(listener, app)
        .await
        .map_err(|e| format!("server: {e}"))?;

    Ok(())
}
