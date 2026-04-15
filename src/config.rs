use std::env;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamProtocol {
    OpenAiChat,
    OpenAiResponses,
    Anthropic,
}

impl FromStr for UpstreamProtocol {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai_chat" | "openai-chat" | "chat" => Ok(Self::OpenAiChat),
            "openai_responses" | "openai-responses" | "responses" => Ok(Self::OpenAiResponses),
            "anthropic" => Ok(Self::Anthropic),
            other => Err(format!(
                "unknown UPSTREAM_PROTOCOL `{other}`: expected openai_chat | openai_responses | anthropic"
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    /// If set, clients must send `Authorization: Bearer <token>` matching this value.
    pub proxy_bearer: Option<String>,
    pub upstream_base_url: String,
    pub upstream_api_key: String,
    pub upstream_protocol: UpstreamProtocol,
    pub request_timeout: Duration,
    pub max_body_bytes: usize,
}

#[derive(Debug, Deserialize, Default)]
struct ConfigFile {
    listen: Option<String>,
    proxy_bearer: Option<String>,
    upstream_base_url: Option<String>,
    upstream_api_key: Option<String>,
    upstream_protocol: Option<String>,
    request_timeout_secs: Option<u64>,
    max_body_mb: Option<usize>,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("invalid environment: {0}")]
    Env(String),
    #[error("missing configuration: {0}")]
    Missing(&'static str),
    #[error("config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("config TOML: {0}")]
    Toml(String),
}

impl Config {
    /// 从 **TOML 配置文件（若存在）** 与 **环境变量** 合并加载，**环境变量优先**（便于覆盖密钥等）。
    ///
    /// 配置文件路径：环境变量 `PROXY_CONFIG`；若未设置且当前工作目录存在 `config.toml`，则读取该文件。
    pub fn load() -> Result<Self, ConfigError> {
        let file = read_config_file()?;
        Self::merge(file)
    }

    /// 与 [`load`](Self::load) 相同（保留旧名称）。
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::load()
    }

    fn merge(file: Option<ConfigFile>) -> Result<Self, ConfigError> {
        let f = file.unwrap_or_default();

        let listen = env::var("PROXY_LISTEN")
            .ok()
            .or(f.listen)
            .unwrap_or_else(|| "127.0.0.1:8787".to_string())
            .parse::<SocketAddr>()
            .map_err(|e| ConfigError::Env(format!("listen: {e}")))?;

        let proxy_bearer = env::var("PROXY_BEARER")
            .ok()
            .filter(|s| !s.is_empty())
            .or(f.proxy_bearer.filter(|s| !s.is_empty()));

        let upstream_base_url = env::var("UPSTREAM_BASE_URL")
            .ok()
            .or(f.upstream_base_url)
            .ok_or(ConfigError::Missing(
                "upstream_base_url：请在 config.toml 中设置，或设置环境变量 UPSTREAM_BASE_URL",
            ))?;
        let upstream_base_url = upstream_base_url.trim_end_matches('/').to_string();

        let upstream_api_key = env::var("UPSTREAM_API_KEY")
            .ok()
            .or(f.upstream_api_key)
            .ok_or(ConfigError::Missing(
                "upstream_api_key：请在 config.toml 中设置，或设置环境变量 UPSTREAM_API_KEY",
            ))?;

        let upstream_protocol = env::var("UPSTREAM_PROTOCOL")
            .ok()
            .or(f.upstream_protocol)
            .unwrap_or_else(|| "openai_chat".to_string())
            .parse::<UpstreamProtocol>()
            .map_err(ConfigError::Env)?;

        let request_timeout_secs: u64 = env::var("PROXY_REQUEST_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .or(f.request_timeout_secs)
            .unwrap_or(600);

        let max_body_bytes: usize = env::var("PROXY_MAX_BODY_MB")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .map(|mb| mb.saturating_mul(1024 * 1024))
            .or_else(|| f.max_body_mb.map(|mb| mb.saturating_mul(1024 * 1024)))
            .unwrap_or(32 * 1024 * 1024);

        Ok(Self {
            listen,
            proxy_bearer,
            upstream_base_url,
            upstream_api_key,
            upstream_protocol,
            request_timeout: Duration::from_secs(request_timeout_secs),
            max_body_bytes,
        })
    }

    /// 构造用于测试/示例的固定配置（不读文件与环境变量）。
    pub fn for_test(
        upstream_base_url: impl Into<String>,
        upstream_api_key: impl Into<String>,
        upstream_protocol: UpstreamProtocol,
    ) -> Self {
        Self {
            listen: "127.0.0.1:0"
                .parse()
                .expect("static listen addr"),
            proxy_bearer: None,
            upstream_base_url: upstream_base_url
                .into()
                .trim_end_matches('/')
                .to_string(),
            upstream_api_key: upstream_api_key.into(),
            upstream_protocol,
            request_timeout: Duration::from_secs(60),
            max_body_bytes: 8 * 1024 * 1024,
        }
    }
}

fn read_config_file() -> Result<Option<ConfigFile>, ConfigError> {
    let path = match env::var("PROXY_CONFIG") {
        Ok(s) if !s.trim().is_empty() => std::path::PathBuf::from(s.trim()),
        _ => {
            if Path::new("config.toml").exists() {
                std::path::PathBuf::from("config.toml")
            } else {
                return Ok(None);
            }
        }
    };

    if !path.exists() {
        return Err(ConfigError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("configuration file not found: {}", path.display()),
        )));
    }

    let raw = fs::read_to_string(&path)?;
    toml::from_str(&raw)
        .map(Some)
        .map_err(|e| ConfigError::Toml(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_deserialize_config_file() {
        let s = r#"
listen = "127.0.0.1:1"
upstream_base_url = "https://a.com"
upstream_api_key = "k"
upstream_protocol = "anthropic"
request_timeout_secs = 30
max_body_mb = 16
"#;
        let f: ConfigFile = toml::from_str(s).unwrap();
        assert_eq!(f.upstream_protocol.as_deref(), Some("anthropic"));
        assert_eq!(f.max_body_mb, Some(16));
        assert_eq!(f.request_timeout_secs, Some(30));
    }
}
