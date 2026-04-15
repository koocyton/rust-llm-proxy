//! 预留：下游会话键 ↔ 上游 `previous_response_id` 等句柄的映射（见 README §8）。
//! 当前透传模式下可不使用；后续做 Chat ↔ Responses 等转换时再接入。
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use uuid::Uuid;

/// 与会话存储绑定的命名空间，建议包含上游 base URL，避免混用 id。
#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct SessionNamespace {
    pub upstream_base_url: String,
}

#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub last_upstream_response_id: Option<String>,
    pub expires_at: Instant,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct SessionKey {
    pub namespace: SessionNamespace,
    /// 客户端在 `X-Proxy-Session-Id` 中传入的稳定 id；若未传则由调用方决定是否生成。
    pub client_session_id: String,
}

pub struct SessionStore {
    ttl: Duration,
    inner: RwLock<HashMap<SessionKey, SessionEntry>>,
}

impl SessionStore {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            inner: RwLock::new(HashMap::new()),
        }
    }

    pub fn touch(&self, key: SessionKey, response_id: Option<String>) {
        let mut g = self.inner.write().expect("session lock poisoned");
        g.retain(|_, v| v.expires_at > Instant::now());
        g.insert(
            key,
            SessionEntry {
                last_upstream_response_id: response_id,
                expires_at: Instant::now() + self.ttl,
            },
        );
    }

    pub fn get(&self, key: &SessionKey) -> Option<SessionEntry> {
        let mut g = self.inner.write().expect("session lock poisoned");
        g.retain(|_, v| v.expires_at > Instant::now());
        g.get(key).cloned()
    }
}

/// 若请求头未带会话 id，可返回 None（由上层决定是否创建新 id）。
pub fn session_id_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("x-proxy-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

pub fn new_session_id() -> String {
    Uuid::new_v4().to_string()
}
