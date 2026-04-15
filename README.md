# rust-llm-mutil-proxy

本项目是一个 **LLM 代理**：

- **上游**：在配置里指定 **一个** LLM 服务（端点与鉴权），由代理代为请求。
- **下游**：对外暴露 **多种协议格式**（见下文路径表），客户端可按熟悉的 API 接入，无需与上游接口一一对应。

代理在上下游之间做鉴权、请求/响应映射与流式（SSE）转发；**典型场景**是业务已对接某一种厂商 API，而模型侧只提供另一种接口时，用本代理统一对外协议、减少业务改动。

---

## 1. 定位

| 角色 | 说明 |
|------|------|
| **上游** | 实际承载推理的 LLM 服务（仅配置一个上游端点） |
| **本代理** | 在上下游之间做请求/响应的协议转换与转发 |
| **下游** | 调用方；可按自身熟悉的协议访问（OpenAI Chat、OpenAI Responses、Anthropic Messages 等） |

---

## 2. 协议支持

### 2.1 下游（对外暴露）

规划由本代理提供的 HTTP 形态如下；字段级映射以实现为准。

| 协议 | 路径 |
|------|------|
| OpenAI Chat Completions（含旧版 Chat 形态） | `POST /v1/chat/completions` |
| OpenAI Responses | `POST /v1/responses` |
| Anthropic Messages | `POST /v1/messages` |

### 2.2 上游（可对接）

上游不限于某一种厂商接口，需支持：

- **OpenAI**：旧版 Chat 形态与新版 Responses 等均可作为上游；
- **Anthropic**：亦可作为上游。

代理负责将下游所选协议与上游实际协议互转；**各协议组合**（例如上游 OpenAI、下游 Anthropic 等）均在目标能力范围内，以实现与测试覆盖为准。

---

## 3. 能力与约束

| 能力 | 说明 |
|------|------|
| **协议转换** | 路径、请求体、流式（SSE）事件、错误体等在上下游之间的映射。 |
| **流式** | **必须**支持 SSE 全路径（含 tool calls、增量 JSON 等），与官方行为对齐。 |
| **工具 / Function calling** | 各协议间 **完整复现** tools 参数与流式片段语义，不丢字段、不静默降级。 |
| **多模态** | 图片、音频等：**能支持则支持**；若某条链路暂无法支持，应 **返回明确错误信息**，而非静默失败。 |
| **单上游** | 运行时只指向一个上游 base URL 与一套上游鉴权；多上游负载均衡等可作为后续扩展。 |

多轮对话、以及「全量 messages」与「引用上一轮 / 增量提交」之间的桥接，见 **§8**。

---

## 4. 鉴权模型

| 层级 | 说明 |
|------|------|
| **下游 → 本代理** | 使用 **代理自身的** 鉴权（例如 `Authorization: Bearer <代理颁发的 token>`）。该 token **不是**上游服务商的 key。 |
| **本代理 → 上游** | 上游的 API Key / Bearer 等写在 **代理配置**（环境变量、配置文件或密钥管理）中，由代理代发请求，**不**由下游透传上游密钥。 |

设计目标：下游只认「调用代理」的凭证；上游凭证不出现在下游侧。

---

## 5. 配置（TOML 文件 + 环境变量）

加载顺序：**先读 TOML，再用环境变量覆盖**（同名语义下环境变量优先，便于把 `upstream_api_key` 只放在环境里而不写入文件）。

1. **配置文件**（可选其一）  
   - 环境变量 **`PROXY_CONFIG`**：指向任意 `.toml` 文件路径；  
   - 若未设置 `PROXY_CONFIG`，且当前工作目录存在 **`config.toml`**，则自动读取。  
2. **环境变量**：未在文件中出现或希望在运行时覆盖的项，仍可用下表变量设置。

模板见仓库根目录 **`config.example.toml`**，可复制为 `config.toml` 后修改（`config.toml` 已加入 `.gitignore`，避免误提交密钥）。

### TOML 字段（与变量对应）

| TOML 键 | 环境变量 | 必填 | 说明 |
|---------|----------|------|------|
| `listen` | `PROXY_LISTEN` | 否 | 监听地址，默认 `127.0.0.1:8787`。 |
| `proxy_bearer` | `PROXY_BEARER` | 否 | 下游访问代理时的 Bearer；**不是**上游 Key。 |
| `upstream_base_url` | `UPSTREAM_BASE_URL` | 是* | 上游根 URL，**不要**尾部 `/`。 |
| `upstream_api_key` | `UPSTREAM_API_KEY` | 是* | 上游密钥，仅用于代理→上游。 |
| `upstream_protocol` | `UPSTREAM_PROTOCOL` | 否 | `openai_chat`（默认）\|`openai_responses`\|`anthropic`。 |
| `request_timeout_secs` | `PROXY_REQUEST_TIMEOUT_SECS` | 否 | 上游超时（秒），默认 `600`。 |
| `max_body_mb` | `PROXY_MAX_BODY_MB` | 否 | 请求体上限（MB），默认 `32`。 |

\* 二者至少通过**文件或环境变量**之一提供 `upstream_base_url` 与 `upstream_api_key`。

程序入口调用 **`Config::load()`**（与旧名 `from_env()` 相同）：合并文件与环境变量后得到最终配置。

TLS：客户端使用系统信任的根证书校验上游 HTTPS（`reqwest` + rustls）。

未实现：仅监听地址绑定、上游静态密钥；**IP 限制、速率限制、代理 Bearer 签发**等可作为后续扩展。

---

## 6. 开发与构建

| 步骤 | 命令 / 说明 |
|------|-------------|
| 构建（调试） | `cargo build` |
| 构建（发布） | `cargo build --release` |
| 自动化测试 | `cargo test`（`tests/proxy_integration.rs` 用 **wiremock** 模拟上游；`tests/convert_request.rs` 测协议转换） |
| 手动 HTTP 冒烟 | 代理已启动时：`PROXY_BASE=http://127.0.0.1:8787 cargo run --example proxy_smoke`（可选 `PROXY_BEARER`） |
| 运行 | 使用 `config.toml` 或 §5 中环境变量后执行 `cargo run`（或 `cargo run --release`）；日志可设 `RUST_LOG=info`（或 `debug`）。 |
| 健康检查 | `GET /healthz`（无需代理 Bearer） |

**当前实现范围**：

- **透传**：下游路径与 `UPSTREAM_PROTOCOL` 一致时，请求/响应（含 **SSE**）原样转发。
- **跨协议**：不一致时，请求与**非流式**响应先规范为「类 Chat Completions」再映射到目标协议；**流式**响应通过 SSE 桥（Chat ↔ Anthropic、Chat ↔ Responses；Anthropic ↔ Responses 为两段链式）。支持 **文本**、**图片**（URL / data URL ↔ Anthropic base64 或 URL）、**tools**（非流式与基本 tool 消息）；**音频**、**文件**、**Anthropic document**、部分 **Responses** 专有输入等在无法映射时会返回 **`conversion_failed`**（HTTP 400）或透传上游错误 JSON。
- **错误**：转换失败时 `error.code` 为 `conversion_failed`；上游非 JSON 或无法解析时可能为 `upstream_error`。

---

## 7. 相关文档

- [OpenAI Chat Completions](https://platform.openai.com/docs/api-reference/chat)
- [OpenAI Responses API](https://platform.openai.com/docs/api-reference/responses)
- [Anthropic Messages](https://docs.anthropic.com/en/api/messages)

---


## 8. 状态与对话衔接（非「HTTP 缓存」）

新旧接口对「对话上下文」的携带方式不同，代理侧讨论的往往不是缓存整段 HTTP body，而是 **会话句柄（handle）的存储与映射**。

### 8.1 两种典型形态

| 形态 | 行为概要 | 对代理的含义 |
|------|----------|----------------|
| **类 Chat Completions** | 请求里常带较长 `messages`（或等价结构）；服务端多按「无服务端会话状态」处理。 | 多为 **无状态转发**；代理不必持久化全文，除非要做审计或协议转换。 |
| **类 OpenAI Responses（有状态）** | 可用 `previous_response_id` 等 **引用上一轮**；服务端保留状态，客户端可 **增量提交**，不必每次上传完整历史。 | 需在多轮请求间保留 **上游返回的 id / 会话标识**，否则无法接上同一对话。 |

### 8.2 代理可采用的策略

| 策略 | 说明 |
|------|------|
| **透传、不存** | 下游已按上游协议携带 `previous_response_id`（等）时，代理只做鉴权与路由，**不**存聊天内容。 |
| **会话存储（映射）** | 为每个下游客户端会话维护：`last_upstream_response_id`、必要时 `conversation_id` / `provider` / `model`、TTL。存储可选 **内存、Redis、SQLite** 等，用于 **client 会话键 → 上游句柄** 的桥接。 |
| **协议转换时的展开/折叠** | 下游发 **全量** `messages`、上游只认 **引用 + 增量** 时：代理在调上游前把多轮折叠为「上一轮 id + 本轮输入」；或在上游返回 id 后 **写回映射** 供下次使用。 |

### 8.3 与「供应商 prompt 缓存」区分

OpenAI **prompt caching**、Anthropic **cache_control** 等是 **厂商侧**对前缀复用与计费的优化；代理一般 **原样转发** 相关字段即可。这与本节「多轮对话如何接上」是 **不同层面** 的问题。

### 8.4 实现时注意

- **合规**：若不在代理侧存全文，需明确文档约定；若需审计日志，单独定义脱敏与保留策略。
- **单上游**：会话存储键空间与上游 base URL 绑定，避免混用不同上游的 id。

---

*正文随实现更新；新增行为请同步改表格与「开发与构建」中的命令说明。*
