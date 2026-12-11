//! 本机推理网关（ADR 0113）。
//!
//! 一个环回监听，服务多个绑定：客户端配置里只有 `http://localhost:<port>`
//! 与一枚本机令牌，真实凭据留在 Agent。网关按上游协议直通转发，并在响应里
//! 提取用量写入本机台账（`store::local_usage`）。
//!
//! P1 只做直通：入口协议与上游协议一致时原样转发。协议互译属 P2（见 0113）。

pub(crate) mod access_policy;
mod connection_control;
pub(crate) mod conversation_timing;
mod downstream;
mod persistence;
mod request_guard;
mod request_policy;
mod request_runtime;
mod request_trace;
pub(crate) mod route_snapshot;
mod service_admission;
mod transport_dns;
mod transport_pool;
mod transport_runtime;
use persistence::Event as GatewayEvent;
use request_guard::{parse_head, Rejection as RequestRejection};
use request_runtime::{send_request, RequestScope, UpstreamError, UpstreamResponse};

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::app::reasoning_tags::{sanitize_reasoning_tags, ReasoningTagSanitizer};
use crate::store::ai_services::{upstream_endpoint_url, AIServiceProtocol, UpstreamEndpoint};
#[cfg(test)]
use crate::store::local_usage;
use crate::store::local_usage::LocalUsageRecord;

const HEADER_LIMIT: usize = 64 * 1024;
/// 本机是受信任的规格化边界：入口允许容纳客户端已经生成的大历史，
/// 但出站请求会在媒体外置后严格压到远端网关限制以下。
///
/// 注意：这条上限必须比“客户端已积累的历史”更大，否则网关会在收到请求前
/// 就拒绝，根本来不及把图片外置。默认 64 MiB；单个客户端最多 8 路并发，
/// 最坏内存占用因此有上界。可用环境变量覆盖。
const DEFAULT_INBOUND_BODY_MIB: usize = 64;
const MIN_INBOUND_BODY_MIB: usize = 32;
const MAX_INBOUND_BODY_MIB: usize = 512;
const INBOUND_BODY_MIB_ENV: &str = "HIMIND_AGENT_GATEWAY_INBOUND_MIB";
const OUTBOUND_BODY_LIMIT: usize = 24 * 1024 * 1024;
const RESPONSE_BODY_LIMIT: usize = 32 * 1024 * 1024;
/// 上游错误体只用于诊断，不允许把任意大的错误页读进内存。
const ERROR_BODY_LIMIT: usize = 1024 * 1024;
const MAX_CONNECTIONS: usize = 32;
/// 单个客户端同时占用的请求槽。长流式请求会一直占槽，避免一个失控客户端
/// 用 32 条连接把其他客户端的推理请求挤掉。
const MAX_INFLIGHT_PER_CLIENT: usize = 8;

fn inbound_body_limit_mib() -> usize {
    std::env::var(INBOUND_BODY_MIB_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_INBOUND_BODY_MIB)
        .clamp(MIN_INBOUND_BODY_MIB, MAX_INBOUND_BODY_MIB)
}

fn inbound_body_limit_bytes() -> usize {
    inbound_body_limit_mib() * 1024 * 1024
}
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = request_policy::DEFAULT_REQUEST_LIMIT;
const SSE_LINE_LIMIT: usize = 1024 * 1024;
const ANTHROPIC_VERSION: &str = "2023-06-01";
/// 默认端口：客户端配置里写死的地址必须跨重启稳定，否则每次启动都要重写配置。
/// 它只是默认值——实际端口由 [`configured_port`] 解析，可被持久化设置或环境变量覆盖。
pub(crate) const DEFAULT_GATEWAY_PORT: u16 = 18_150;

/// 覆盖端口的操作员环境变量：同一台机器并行跑多个 Agent（例如 development profile）
/// 时，用它给后启动的实例换一个环回端口，不必停掉先启动的实例。
pub(crate) const GATEWAY_PORT_ENV: &str = "HIMIND_AGENT_GATEWAY_PORT";

/// 网关端口的持久化设置文件（与注入簿记同目录，随 profile 隔离）。
const GATEWAY_CONFIG_FILE: &str = "gateway.json";

fn gateway_config_path(state_path: &Path) -> PathBuf {
    state_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(GATEWAY_CONFIG_FILE)
}

/// 端口解析优先级：环境变量 > 持久化设置 > 默认 18150。`0` 与解析失败都视为未设置。
///
/// 抽成纯函数，便于单测不触碰环境变量与磁盘的分支。
fn resolve_gateway_port(env_override: Option<u16>, stored: Option<u16>) -> u16 {
    // 注意：不能写成 `env_override.or(stored).filter(>0)`——`Some(0).or(...)`
    // 会在 `Some` 上短路，把 `stored` 整个丢掉。两路都要各自先过滤。
    env_override
        .filter(|port| *port > 0)
        .or(stored.filter(|port| *port > 0))
        .unwrap_or(DEFAULT_GATEWAY_PORT)
}

/// Best-effort gateway persistence counters; no filesystem access.
pub(crate) fn persistence_diagnostics() -> Value {
    persistence::diagnostics()
}

/// 当前生效的网关端口。
pub(crate) fn configured_port(state_path: &Path) -> u16 {
    let env_override = environment_port();
    let stored = access_policy::read(state_path)
        .ok()
        .and_then(|snapshot| snapshot.port());
    resolve_gateway_port(env_override, stored)
}

pub(crate) fn environment_port() -> Option<u16> {
    std::env::var(GATEWAY_PORT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .filter(|port| *port != 0)
}

/// 持久化网关端口。`0` 不合法。
///
/// 调用方必须保证改端口不会留下指向死端口的客户端配置——见
/// `commands::set_inference_gateway_port` 的前置检查。
pub(crate) fn set_configured_port(state_path: &Path, port: u16) -> Result<(), String> {
    access_policy::set_port(state_path, port)
}

/// 已启动网关的地址。客户端注入与状态查询都从这里取，避免各处各自猜端口。
/// 进程级单例：网关与 Agent 同生命周期。持有状态而不是裸实例，是因为
/// 「为什么没起来」和「端口是不是被占」都要如实报给界面。
static GATEWAY: OnceLock<Mutex<GatewayState>> = OnceLock::new();

struct GatewayState {
    gateway: Option<InferenceGateway>,
    /// 启动失败的硬原因（端口被占用且已有绑定、绑定端口不可用等）。
    last_error: String,
    /// 不足以失败、但用户该知道的事实（例如优先端口被占用后临时换端口）。
    notice: String,
}

fn gateway_state() -> &'static Mutex<GatewayState> {
    GATEWAY.get_or_init(|| {
        Mutex::new(GatewayState {
            gateway: None,
            last_error: String::new(),
            notice: String::new(),
        })
    })
}

pub(crate) fn url() -> Option<String> {
    gateway_state()
        .lock()
        .ok()
        .and_then(|state| state.gateway.as_ref().map(|gateway| gateway.url.clone()))
}

pub(crate) fn port() -> Option<u16> {
    gateway_state()
        .lock()
        .ok()
        .and_then(|state| state.gateway.as_ref().map(|gateway| gateway.port))
}

pub(crate) fn running() -> bool {
    gateway_state()
        .lock()
        .map(|state| state.gateway.is_some())
        .unwrap_or(false)
}

/// 状态快照：地址、端口、失败原因与提示。
pub(crate) fn status() -> (bool, String, u16, String, String) {
    let state = match gateway_state().lock() {
        Ok(state) => state,
        Err(_) => return (false, String::new(), 0, String::new(), String::new()),
    };
    match state.gateway.as_ref() {
        Some(gateway) => (
            true,
            gateway.url.clone(),
            gateway.port,
            String::new(),
            state.notice.clone(),
        ),
        None => (
            false,
            String::new(),
            0,
            state.last_error.clone(),
            state.notice.clone(),
        ),
    }
}

pub(crate) fn ensure_started(
    preferred_port: Option<u16>,
    resolver: Box<dyn Fn() -> BindingResolution + Send + Sync>,
    require_preferred_port: bool,
) -> Result<(), String> {
    let mut state = gateway_state()
        .lock()
        .map_err(|_| "本机推理网关状态不可用".to_string())?;
    if let Some(gateway) = &state.gateway {
        if require_preferred_port && preferred_port != Some(gateway.port) {
            return Err("当前网关端口与已有绑定或指定端口不一致，请核对后重启。".into());
        }
        return Ok(());
    }
    start_locked(&mut state, preferred_port, resolver, require_preferred_port)
}

/// 重启：先停监听再起。用于端口被释放、异常退出后的恢复。
pub(crate) fn restart(
    preferred_port: Option<u16>,
    resolver: Box<dyn Fn() -> BindingResolution + Send + Sync>,
    require_preferred_port: bool,
) -> Result<(), String> {
    let mut state = gateway_state()
        .lock()
        .map_err(|_| "本机推理网关状态不可用".to_string())?;
    if let Some(mut gateway) = state.gateway.take() {
        gateway.stop();
    }
    start_locked(&mut state, preferred_port, resolver, require_preferred_port)
}

/// 停止监听。返回此前是否在运行。绑定数据不动，由调用方决定要不要一并解除。
pub(crate) fn stop() -> bool {
    let Ok(mut state) = gateway_state().lock() else {
        return false;
    };
    match state.gateway.take() {
        Some(mut gateway) => {
            gateway.stop();
            true
        }
        None => false,
    }
}

pub(crate) fn report_start_failure(error: &str) {
    if let Ok(mut state) = gateway_state().lock() {
        if state.gateway.is_none() {
            state.last_error = error.to_owned();
            state.notice.clear();
        }
    }
}

fn start_locked(
    state: &mut GatewayState,
    preferred_port: Option<u16>,
    resolver: Box<dyn Fn() -> BindingResolution + Send + Sync>,
    require_preferred_port: bool,
) -> Result<(), String> {
    // Raw registration occupancy was checked under the outer registry lease.
    // Never resolve/decrypt while holding gateway_state (opposite lock order).
    match InferenceGateway::start(preferred_port, resolver, require_preferred_port) {
        Ok(gateway) => {
            state.notice = gateway.notice.clone();
            state.last_error.clear();
            state.gateway = Some(gateway);
            Ok(())
        }
        Err(error) => {
            state.last_error = error.clone();
            state.notice.clear();
            Err(error)
        }
    }
}

/// 一个「服务 × 客户端」绑定。令牌只证明请求来自已绑定的客户端。
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GatewayBinding {
    pub id: String,
    pub client: String,
    pub service: String,
    /// 聚合入口 ID；旧单服务绑定为空。
    pub profile_id: String,
    /// 客户端看到的入口协议；状态面板与兼容检查使用。
    pub entry_protocol: String,
    /// 客户端看到的稳定模型别名。
    pub exposed_model: String,
    /// 该服务声明的模型目录；不作为免令牌归属的模糊兜底。
    pub models: Vec<String>,
    /// 绑定的默认模型：翻译请求时作为模型名的兜底。
    pub default_model: String,
    /// 实际发送给上游的模型 ID。
    pub upstream_model: String,
    /// 该路由是否为 Profile 的默认模型。
    pub is_default: bool,
    pub protocol: String,
    pub base_url: String,
    pub api_key: String,
    pub token: String,
    /// 显式绑定当前凭据与路由集合的旧客户端兼容；默认关闭。
    pub allow_legacy_tokenless: bool,
    /// 上游是平台托管服务：以平台口径为准，本机合计里排除。
    pub platform_metered: bool,
}

/// 绑定里同时有上游 API Key 和本机令牌；`{:?}` 不能把任何一个打印出来。
impl std::fmt::Debug for GatewayBinding {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GatewayBinding")
            .field("id", &self.id)
            .field("client", &self.client)
            .field("service", &self.service)
            .field("profile_id", &self.profile_id)
            .field("entry_protocol", &self.entry_protocol)
            .field("exposed_model", &self.exposed_model)
            .field("models", &self.models)
            .field("default_model", &self.default_model)
            .field("upstream_model", &self.upstream_model)
            .field("is_default", &self.is_default)
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("token", &"<redacted>")
            .field("allow_legacy_tokenless", &self.allow_legacy_tokenless)
            .field("platform_metered", &self.platform_metered)
            .finish()
    }
}

fn route_health_identity(binding: &GatewayBinding) -> String {
    crate::store::ai_route_health::identity(
        &binding.service,
        &binding.base_url,
        &binding.upstream_model,
        &binding.protocol,
        &binding.api_key,
    )
}

pub(crate) type BindingResolution = Result<Vec<GatewayBinding>, String>;
type BindingResolver = Arc<dyn Fn() -> BindingResolution + Send + Sync>;

#[derive(Debug, PartialEq, Eq)]
enum GatewayError {
    ConfigurationUnavailable,
    UnknownToken,
    AmbiguousModel,
    UnknownModel,
    ProtocolMismatch,
    UnsupportedPath,
    /// 响应已经写过（例如上游失败时已回 502），调用方不要再补一个响应。
    Answered,
}

impl GatewayError {
    fn code(&self) -> &'static str {
        match self {
            Self::ConfigurationUnavailable => "himind_gateway_configuration_unavailable",
            Self::UnknownToken => "himind_gateway_unknown_token",
            Self::AmbiguousModel => "himind_gateway_ambiguous_binding",
            Self::UnknownModel => "himind_gateway_unknown_model",
            Self::ProtocolMismatch => "himind_gateway_protocol_mismatch",
            Self::UnsupportedPath => "himind_gateway_unsupported_path",
            Self::Answered => "himind_gateway_answered",
        }
    }

    fn message(&self) -> &'static str {
        match self {
            Self::ConfigurationUnavailable => {
                "AI 客户端绑定记录不可用，请检查文件权限或恢复有效备份后重试"
            }
            Self::UnknownToken => "本机令牌无效，请在 AI 连接页重新注入",
            Self::AmbiguousModel => "请求没有携带可识别的本机令牌，且模型名对应多个绑定",
            Self::UnknownModel => "请求的模型不在当前聚合入口中",
            Self::ProtocolMismatch => "请求协议与绑定的服务协议不一致，本机网关暂不互译",
            Self::UnsupportedPath => {
                "本机网关只转发 /v1/chat/completions、/v1/responses、/v1/messages 与 /v1/models"
            }
            Self::Answered => "",
        }
    }
}

pub(crate) struct InferenceGateway {
    url: String,
    port: u16,
    notice: String,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl InferenceGateway {
    /// 启动网关。
    ///
    /// 端口策略取决于是否已有客户端指向它：**已有网关模式绑定时不换端口**——
    /// 换端口意味着那些客户端配置里的地址立刻失效，而且界面上看不出来。
    /// 只有在还没有任何绑定时才允许退到临时端口，并把这件事记成提示。
    pub(crate) fn start(
        preferred_port: Option<u16>,
        resolver: Box<dyn Fn() -> BindingResolution + Send + Sync>,
        require_preferred_port: bool,
    ) -> Result<Self, String> {
        if require_preferred_port && preferred_port.filter(|port| *port != 0).is_none() {
            return Err("已有绑定或指定端口时必须使用有效的固定端口。".into());
        }
        let mut notice = String::new();
        let listener = match preferred_port {
            Some(port) if port > 0 => match TcpListener::bind(("127.0.0.1", port)) {
                Ok(listener) => listener,
                Err(error) if require_preferred_port => {
                    return Err(format!(
                        "端口 {port} 被占用（{error}）；已有工具走网关，不换端口。"
                    ));
                }
                Err(_) => {
                    let listener = TcpListener::bind("127.0.0.1:0")
                        .map_err(|error| format!("无法启动本机推理网关：{error}"))?;
                    let actual = listener
                        .local_addr()
                        .map(|address| address.port())
                        .unwrap_or(0);
                    notice = format!("端口 {port} 被占用，已临时改用 {actual}。");
                    listener
                }
            },
            _ => TcpListener::bind("127.0.0.1:0")
                .map_err(|error| format!("无法启动本机推理网关：{error}"))?,
        };
        persistence::initialize();
        let persistence_destination = persistence::Destination::capture();
        persistence::prime_observations(persistence_destination.clone());
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("无法配置本机推理网关：{error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("无法读取本机推理网关地址：{error}"))?
            .port();
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_shutdown = Arc::clone(&shutdown);
        let resolver: BindingResolver = Arc::from(resolver);
        let worker = thread::Builder::new()
            .name("himind-inference-gateway".to_string())
            .spawn(move || {
                let mut connections = connection_control::Connections::new();
                while !worker_shutdown.load(Ordering::Acquire) {
                    connections.sweep();
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let accepted = Instant::now();
                            let limit = upstream_request_timeout();
                            let connection = match connections.track_at(&stream, accepted, limit) {
                                Ok(Some(connection)) => connection,
                                Ok(None) => {
                                    connection_control::reject_overload(stream);
                                    continue;
                                }
                                Err(_) => continue,
                            };
                            let connection_resolver = Arc::clone(&resolver);
                            let persistence_destination = persistence_destination.clone();
                            let _ = thread::Builder::new()
                                .name("himind-inference-gateway-connection".to_string())
                                .spawn(move || {
                                    if let Err(error) = handle_connection(
                                        stream,
                                        &connection_resolver,
                                        Arc::clone(&connection.lifetime),
                                        persistence_destination,
                                    ) {
                                        let kind = error.kind();
                                        if kind != std::io::ErrorKind::ConnectionReset
                                            && kind != std::io::ErrorKind::BrokenPipe
                                            && !connection.cancelled.load(Ordering::Acquire)
                                        {
                                            eprintln!("本机推理网关连接已关闭：{error}");
                                        }
                                    }
                                });
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(error) => {
                            eprintln!("本机推理网关已停止：{error}");
                            break;
                        }
                    }
                }
            })
            .map_err(|error| format!("无法创建本机推理网关线程：{error}"))?;
        let gateway = Self {
            // 客户端侧统一使用 localhost：Windows 系统代理通常会绕过本地主机名，
            // 但对裸 127.0.0.1 不保证绕过，可能把本机请求送进代理后得到 502。
            url: format!("http://localhost:{port}"),
            port,
            notice,
            shutdown,
            worker: Some(worker),
        };
        Ok(gateway)
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for InferenceGateway {
    fn drop(&mut self) {
        self.stop();
    }
}

struct RequestHead {
    method: String,
    path: String,
    headers: HashMap<String, String>,
}

enum RequestRead {
    Request(RequestHead, Vec<u8>),
    Empty,
    TooLarge { actual: usize, limit: usize },
    Rejected(RequestRejection),
}

fn handle_connection(
    stream: TcpStream,
    resolver: &BindingResolver,
    lifetime: Arc<connection_control::Lifetime>,
    persistence_destination: Option<Arc<persistence::Destination>>,
) -> std::io::Result<()> {
    let started = lifetime.started;
    let _request_scope = RequestScope::enter_with_lifetime(
        lifetime,
        request_policy::DEFAULT_MAX_ATTEMPTS,
        persistence_destination,
    );
    let mut stream = stream;
    // Wire uses bounded nonblocking waits for both ingress and delivery, so
    // cancellation does not depend on shutdown interrupting a pending OS call.
    let _ = stream.set_nodelay(true);
    let mut stream = downstream::Wire::new(&mut stream);
    let (head, body) = match read_gateway_request(&mut stream)? {
        RequestRead::Empty => return Ok(()),
        RequestRead::Rejected(rejection) => {
            return write_json_error(
                &mut stream,
                rejection.status(),
                rejection.code(),
                rejection.message(),
            );
        }
        RequestRead::TooLarge { actual, limit } => {
            let message = format!(
                "请求体约 {:.1} MiB，超过本机网关 {} MiB 入站上限。请新建会话或减少图片/附件后重试。",
                actual as f64 / (1024.0 * 1024.0),
                limit / (1024 * 1024),
            );
            return write_json_error(
                &mut stream,
                413,
                "himind_gateway_request_too_large",
                &message,
            );
        }
        RequestRead::Request(head, body) => (head, body),
    };
    match route(&mut stream, resolver, &head, &body, started) {
        Ok(()) => Ok(()),
        Err(GatewayError::Answered) => Ok(()),
        Err(GatewayError::ConfigurationUnavailable) => write_json_error(
            &mut stream,
            503,
            GatewayError::ConfigurationUnavailable.code(),
            GatewayError::ConfigurationUnavailable.message(),
        ),
        Err(GatewayError::UnsupportedPath) => write_json_error(
            &mut stream,
            404,
            GatewayError::UnsupportedPath.code(),
            GatewayError::UnsupportedPath.message(),
        ),
        Err(GatewayError::UnknownToken) => write_json_error(
            &mut stream,
            401,
            GatewayError::UnknownToken.code(),
            GatewayError::UnknownToken.message(),
        ),
        Err(error) => write_json_error(&mut stream, 400, error.code(), error.message()),
    }
}

#[cfg(test)]
fn read_request(stream: &mut TcpStream) -> std::io::Result<RequestRead> {
    read_request_inner(&mut downstream::Wire::fixture(stream), false)
}

fn read_gateway_request(stream: &mut downstream::Wire<'_>) -> std::io::Result<RequestRead> {
    read_request_inner(stream, true)
}

fn read_request_chunk(
    stream: &mut downstream::Wire<'_>,
    buffer: &mut [u8],
    guarded: bool,
) -> std::io::Result<usize> {
    if guarded {
        request_runtime::remaining_read_timeout()?;
    }
    stream.read(buffer)
}

fn read_request_inner(
    stream: &mut downstream::Wire<'_>,
    guarded: bool,
) -> std::io::Result<RequestRead> {
    let mut buffer = Vec::<u8>::with_capacity(8192);
    let mut chunk = [0_u8; 8192];
    let head_end = loop {
        if let Some(position) = find_head_end(&buffer) {
            if position > HEADER_LIMIT {
                return Ok(RequestRead::Rejected(RequestRejection::HeaderTooLarge));
            }
            break position;
        }
        if buffer.len() > HEADER_LIMIT {
            return Ok(RequestRead::Rejected(RequestRejection::HeaderTooLarge));
        }
        let read = read_request_chunk(stream, &mut chunk, guarded)?;
        if read == 0 {
            return Ok(RequestRead::Empty);
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = match std::str::from_utf8(&buffer[..head_end])
        .ok()
        .and_then(parse_head)
    {
        Some(head) => head,
        None => return Ok(RequestRead::Rejected(RequestRejection::Malformed)),
    };
    if guarded {
        if let Err(rejection) = request_guard::validate(&head, stream.local_addr()?) {
            return Ok(RequestRead::Rejected(rejection));
        }
    }
    // No request dechunker exists. Do not guess framing or authorize a partial
    // body when Transfer-Encoding competes with Content-Length.
    if head.headers.contains_key("transfer-encoding") {
        return Ok(RequestRead::Rejected(RequestRejection::TransferEncoding));
    }
    let content_length = match head.headers.get("content-length") {
        None => 0,
        Some(value) if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            match value.parse::<usize>() {
                Ok(length) => length,
                Err(_) => return Ok(RequestRead::Rejected(RequestRejection::Malformed)),
            }
        }
        Some(_) => return Ok(RequestRead::Rejected(RequestRejection::Malformed)),
    };
    let inbound_limit = inbound_body_limit_bytes();
    if content_length > inbound_limit {
        return Ok(RequestRead::TooLarge {
            actual: content_length,
            limit: inbound_limit,
        });
    }
    if let Some(expectation) = head.headers.get("expect") {
        if !expectation.eq_ignore_ascii_case("100-continue") {
            return Ok(RequestRead::Rejected(RequestRejection::Expectation));
        }
        // Host, Origin, browser metadata, method, media type and framing have
        // already passed; rejected browser calls never receive 100 Continue.
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        stream.flush()?;
    }
    let mut body = buffer[head_end + 4..].to_vec();
    while body.len() < content_length {
        let remaining = (content_length - body.len()).min(chunk.len());
        let read = read_request_chunk(stream, &mut chunk[..remaining], guarded)?;
        if read == 0 {
            return Ok(RequestRead::Rejected(RequestRejection::Malformed));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Ok(RequestRead::Request(head, body))
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// 入口路径 → 该路径要求的协议族。互译属 P2，因此这里只接受同族请求。
///
/// `/v1` 前缀可有可无：不同客户端的 baseURL 约定不同（Codex 带 `/v1`，
/// OpenCode 的 openai-compatible provider 直接拼 `/chat/completions`）。
fn normalize_api_path(path: &str) -> &str {
    path.strip_prefix("/v1").unwrap_or(path)
}

fn path_protocol(path: &str) -> Option<&'static str> {
    match normalize_api_path(path) {
        "/chat/completions" => Some("openai-chat"),
        "/responses" => Some("openai-responses"),
        "/messages" => Some("anthropic"),
        _ => None,
    }
}

fn token_matches(expected: &str, presented: &str) -> bool {
    !expected.is_empty()
        && expected.len() == presented.len()
        && expected
            .bytes()
            .zip(presented.bytes())
            .fold(0u8, |diff, (left, right)| diff | (left ^ right))
            == 0
}

fn token_from_headers(headers: &HashMap<String, String>) -> Option<String> {
    fn valid(value: &str) -> Option<&str> {
        let value = value.trim_matches([' ', '\t']);
        (!value.is_empty()
            && value.len() <= 512
            && value.bytes().all(|byte| byte.is_ascii_graphic()))
        .then_some(value)
    }
    let bearer = match headers.get("authorization") {
        None => None,
        Some(value) => {
            let (scheme, value) = value.split_once(' ')?;
            if !scheme.eq_ignore_ascii_case("Bearer") {
                return None;
            }
            Some(valid(value)?)
        }
    };
    let api_key = match headers.get("x-api-key") {
        None => None,
        Some(value) => Some(valid(value)?),
    };
    match (bearer, api_key) {
        (Some(left), Some(right)) if !token_matches(left, right) => None,
        (Some(token), _) | (_, Some(token)) => Some(token.to_string()),
        _ => None,
    }
}

fn model_from_body(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value
        .get("model")
        .and_then(Value::as_str)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// 令牌优先定位客户端/Profile，再按请求模型选择具体路由。
///
/// 同一 Profile 的多个模型共享同一个令牌，因此不能再像单服务绑定那样
/// “令牌命中第一个 binding 就返回”。没有令牌时默认拒绝；仅显式授权的旧兼容
/// 可按精确别名在单一客户端/令牌作用域内匹配，并拒绝浏览器来源。
/// 客户端声明的接入表面。Claude Desktop 的选择器只保留 Anthropic 形态的模型名，
/// 所以网关必须对这一个表面把聚合模型名换成 `claude-himind-*` 别名，并在请求
/// 进来时按别名反查回原始绑定。只写不读的标记头等于没实现。
const SURFACE_HEADER: &str = "x-himind-surface";
const CLAUDE_DESKTOP_SURFACE: &str = "claude-desktop";

fn is_claude_desktop_surface(headers: &HashMap<String, String>) -> bool {
    headers
        .get(SURFACE_HEADER)
        .map(|value| value.trim().eq_ignore_ascii_case(CLAUDE_DESKTOP_SURFACE))
        .unwrap_or(false)
}

/// 聚合模型名 → Claude Desktop 可接受的 Anthropic 形态别名。
///
/// Claude Desktop 的模型过滤器会**丢弃** id 里出现 `deepseek`/`gpt`/`glm`/`kimi`/
/// `qwen` 等第三方家族词的名字（见其 `app.asar` 里的 `Do()`）。所以别名不能把
/// 原始模型名嵌进去，只能用中性后缀；可读名称通过 `display_name` 单独给出。
/// 后缀取纯十进制哈希：数字不会命中任何家族词，同一 exposed 名字也永远得到同一别名。
pub(crate) fn claude_desktop_model_alias(exposed: &str) -> String {
    format!("claude-himind-{}", stable_alias_suffix(exposed))
}

/// FNV-1a 64 位，转十进制。只用来生成稳定别名，不承担密码学职责。
fn stable_alias_suffix(value: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Claude Desktop 的展示名：保留原始聚合名，让用户在模型选择器里认得出是哪一个。
fn claude_desktop_display_name(exposed: &str) -> String {
    format!("HiMind · {exposed}")
}

const ONE_MILLION_SUFFIX: &str = "[1m]";

/// Claude 在 1M 模型上会请求 `<model>[1m]`；这个后缀只是客户端的窗口选择，
/// 不能拿去做绑定匹配，否则会误报 UnknownModel。
fn trim_context_suffix(model: &str) -> &str {
    let trimmed = model.trim();
    let suffix_start = trimmed.len().saturating_sub(ONE_MILLION_SUFFIX.len());
    if trimmed
        .get(suffix_start..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(ONE_MILLION_SUFFIX))
    {
        return trimmed[..suffix_start].trim();
    }
    trimmed
}

/// 请求用的模型名是不是某个绑定的 Claude Desktop 别名。
fn is_claude_desktop_alias(binding: &GatewayBinding, model: &str) -> bool {
    claude_desktop_model_alias(binding_exposed_model(binding)) == trim_context_suffix(model)
}

/// 别名命中时把绑定对外暴露的名字换成别名：下游所有 `model` 回写都从
/// `binding_exposed_model` 取，这样响应里回显的也是客户端认识的名字。
fn with_requested_alias(mut binding: GatewayBinding, model: &str) -> GatewayBinding {
    if is_claude_desktop_alias(&binding, model) {
        binding.exposed_model = model.to_string();
        binding.models = vec![model.to_string()];
    }
    binding
}

fn authorize(
    bindings: &[GatewayBinding],
    headers: &HashMap<String, String>,
    body: &[u8],
    required_protocol: &str,
) -> Result<GatewayBinding, GatewayError> {
    let mut candidates = authorize_candidates(bindings, headers, body, required_protocol)?;
    Ok(candidates.remove(0))
}

/// 令牌 + 模型命中的全部路由，按解析顺序返回。第一条是主路由，其余是同模型
/// 可做同请求故障转移的候选；调用方会再按协议/上游模型/Provider 过滤。
fn authorize_candidates(
    bindings: &[GatewayBinding],
    headers: &HashMap<String, String>,
    body: &[u8],
    required_protocol: &str,
) -> Result<Vec<GatewayBinding>, GatewayError> {
    let model = model_from_body(body);
    let Some(token) = token_from_headers(headers) else {
        // An attempted but invalid credential is never an opt-in to weaker auth.
        // Browser calls, even same-origin, cannot use the native legacy grant.
        if headers.keys().any(|name| {
            matches!(name.as_str(), "authorization" | "x-api-key" | "origin")
                || name.starts_with("sec-fetch-")
        }) {
            return Err(GatewayError::UnknownToken);
        }
        let model = model.as_deref().ok_or(GatewayError::UnknownToken)?;
        let matched = bindings
            .iter()
            .filter(|binding| {
                binding_exposed_model(binding) == model || is_claude_desktop_alias(binding, model)
            })
            .collect::<Vec<_>>();
        let first = matched.first().ok_or(GatewayError::UnknownToken)?;
        if matched.iter().any(|binding| {
            binding.client != first.client || !token_matches(&binding.token, &first.token)
        }) {
            return Err(GatewayError::AmbiguousModel);
        }
        if matched.iter().any(|binding| {
            !binding.allow_legacy_tokenless || binding.entry_protocol != required_protocol
        }) {
            return Err(GatewayError::UnknownToken);
        }
        return Ok(matched
            .into_iter()
            .map(|binding| with_requested_alias(binding.clone(), model))
            .collect());
    };
    let scoped = bindings
        .iter()
        .filter(|binding| token_matches(&binding.token, &token))
        .collect::<Vec<_>>();
    if scoped.is_empty() {
        return Err(GatewayError::UnknownToken);
    }
    if let Some(model) = model.as_deref() {
        let exact = scoped
            .iter()
            .filter(|binding| {
                binding_exposed_model(binding) == model || is_claude_desktop_alias(binding, model)
            })
            .collect::<Vec<_>>();
        if exact.is_empty() {
            return Err(GatewayError::UnknownModel);
        }
        return Ok(exact
            .into_iter()
            .map(|binding| with_requested_alias((*binding).clone(), model))
            .collect());
    }
    if scoped.len() == 1 {
        return Ok(vec![scoped[0].clone()]);
    }
    if let Some(default) = scoped.iter().find(|binding| binding.is_default) {
        return Ok(vec![(*default).clone()]);
    }
    Err(GatewayError::AmbiguousModel)
}

fn binding_exposed_model(binding: &GatewayBinding) -> &str {
    if binding.exposed_model.is_empty() {
        binding
            .models
            .first()
            .map(String::as_str)
            .unwrap_or(binding.default_model.as_str())
    } else {
        binding.exposed_model.as_str()
    }
}

/// 绑定里的上游协议字符串来自持久化数据；解析失败按 OpenAI Chat 兜底。
fn upstream_protocol(protocol: &str) -> AIServiceProtocol {
    AIServiceProtocol::parse(protocol).unwrap_or(AIServiceProtocol::OpenaiChat)
}

/// 直通转发时按上游协议选择端点；互译路径各自显式指定协议。
fn protocol_endpoint(protocol: &AIServiceProtocol) -> UpstreamEndpoint {
    match protocol {
        AIServiceProtocol::Anthropic => UpstreamEndpoint::Messages,
        AIServiceProtocol::OpenaiChat => UpstreamEndpoint::ChatCompletions,
        AIServiceProtocol::OpenaiResponses => UpstreamEndpoint::Responses,
    }
}

/// Responses-compatible wire dialects do not all accept prior reasoning
/// items in `input`. These items are opaque, provider-bound history and cannot
/// be replayed; remove only them after an actual protocol rejection. Messages,
/// tool calls and tool outputs remain intact for a second safe attempt.
fn response_reasoning_history_fallback(body: &[u8]) -> Option<Vec<u8>> {
    let mut value = serde_json::from_slice::<Value>(body).ok()?;
    let input = value.get_mut("input")?.as_array_mut()?;
    let original_len = input.len();
    input.retain(|item| item.get("type").and_then(Value::as_str) != Some("reasoning"));
    if input.len() == original_len {
        return None;
    }
    serde_json::to_vec(&value).ok()
}

/// 将 Responses 输入里的工具调用轨迹降级成普通消息。
///
/// 有些声称为 Responses 兼容的上游（例如 VectorTide）不接受
/// `function_call` / `function_call_output` 作为输入项。工具定义本身可以保留，
/// 只要把历史轨迹改成普通 assistant/user 消息即可继续对话。
///
/// 两条轨迹都以 user 身份转述，并使用与兼容层相同的 `TOOL_HISTORY_PREFIX`：
/// 降级文本一旦写成 assistant 口吻（`[历史工具调用] ...`），模型会把它当成自己
/// 说过的话继续续写，客户端再把这段续写当成最终答复，工具就永远不执行。
fn response_tool_history_fallback(body: &[u8]) -> Option<Vec<u8>> {
    let mut value = serde_json::from_slice::<Value>(body).ok()?;
    let input = value.get_mut("input")?.as_array_mut()?;
    if input.iter().any(|item| {
        item["type"] == "function_call_output"
            && item["output"].as_array().is_some_and(|parts| {
                parts.iter().any(|part| {
                    !matches!(
                        part["type"].as_str(),
                        Some("input_text" | "output_text" | "text")
                    )
                })
            })
    }) {
        return None;
    }
    if !crate::app::ai_compatibility::degrade_responses_tool_history(input) {
        return None;
    }
    serde_json::to_vec(&value).ok()
}

struct ResponsesFallbackOutcome {
    response: UpstreamResponse,
    namespace_tools: crate::app::responses_tools::NamespaceTools,
    preapplied: usize,
    /// 仅在真正执行过回退时返回改写后的请求体；调用方用它做诊断。
    body: Option<Vec<u8>>,
    applied: Vec<&'static str>,
}

#[cfg(test)]
fn route_status_is_retryable(status: u16) -> bool {
    request_policy::FailureClass::from_http(status, &[])
        .is_some_and(request_policy::FailureClass::permits_failover)
}

/// 首次写出前的同请求路由切换：按候选顺序发送，遇到可重试状态/网络错误就换下一条。
/// `active` 记录真正返回响应的候选下标，供用量与响应头使用。
fn send_with_route_failover<F>(
    candidates: &[GatewayBinding],
    active: &std::cell::Cell<usize>,
    send: &mut F,
) -> Result<UpstreamResponse, UpstreamError>
where
    F: FnMut(&GatewayBinding) -> Result<UpstreamResponse, UpstreamError>,
{
    use crate::store::ai_route_health::{self, Outcome};
    let mut last = None;
    for (index, candidate) in candidates.iter().enumerate() {
        request_runtime::remaining_time()?;
        let identity = route_health_identity(candidate);
        // Observe cooling before joining a service queue, but reserve the unique
        // half-open probe only after service occupancy is available.
        let cooling = !ai_route_health::is_healthy(&identity);
        request_runtime::trace_route(&identity, cooling);
        if cooling {
            continue;
        }
        let service_permit =
            request_runtime::acquire_service(&candidate.service, &candidate.api_key)?;
        let Ok(permit) = ai_route_health::admit(&identity) else {
            request_runtime::trace_route(&identity, true);
            continue;
        };
        match send(candidate) {
            Ok(mut response) => {
                if response.status().is_success() {
                    // Successful headers only pin the lease. The validated body
                    // and protocol terminal event decide the final outcome.
                    request_runtime::defer_route_outcome(identity, permit)?;
                    response.hold_service_permit(service_permit);
                    active.set(index);
                    return Ok(response);
                }
                let class = response.failure_class();
                request_runtime::remaining_time()?;
                let cooldown = class.and_then(|class| class.cooldown(response.retry_after()));
                permit.finish(cooldown.map_or(Outcome::Healthy, Outcome::Failure));
                let can_switch = class.is_some_and(request_policy::FailureClass::permits_failover);
                if !can_switch {
                    response.hold_service_permit(service_permit);
                    active.set(index);
                    return Ok(response);
                }
                // Keep the most recent real rejection if every later route is
                // denied by its circuit; never replace it with a synthetic error.
                last = Some((index, Ok(response)));
            }
            Err(error) => {
                if !error.permits_failover() {
                    permit.finish(Outcome::Abandoned);
                    return Err(error);
                }
                let class = error.failure_class().expect("transport failure class");
                permit.finish(Outcome::Failure(
                    class.cooldown(None).expect("transport cooldown"),
                ));
                last = Some((index, Err(error)));
            }
        }
    }
    match last {
        Some((index, response)) => {
            active.set(index);
            response
        }
        None => Err(UpstreamError::CircuitUnavailable),
    }
}

/// Retain only the diagnostic request body for the HTTP outcome returned by
/// route failover. A later admitted send supersedes it even if transport fails;
/// cooling candidates do not enter the callback, preserving the last rejection.
fn send_with_route_failover_details<F>(
    candidates: &[GatewayBinding],
    active: &std::cell::Cell<usize>,
    send: &mut F,
) -> Result<ResponsesFallbackOutcome, UpstreamError>
where
    F: FnMut(&GatewayBinding) -> Result<ResponsesFallbackOutcome, UpstreamError>,
{
    let mut details = None;
    let response = send_with_route_failover(candidates, active, &mut |candidate| {
        // Release the previous potentially large request before building another.
        details = None;
        let outcome = send(candidate)?;
        details = Some((
            outcome.body,
            outcome.applied,
            outcome.namespace_tools,
            outcome.preapplied,
        ));
        Ok(outcome.response)
    })?;
    let (body, applied, namespace_tools, preapplied) = details.unwrap_or_default();
    Ok(ResponsesFallbackOutcome {
        response,
        body,
        applied,
        namespace_tools,
        preapplied,
    })
}

/// 能力观测的 Provider 键。已知 Provider 用矩阵 ID；未知 Provider 必须带 host，
/// 否则所有“未知兼容上游”会共享同一份降级事实。
fn capability_provider_key(binding: &GatewayBinding) -> (String, String) {
    use crate::store::ai_services::AIServiceProtocol;
    let protocol =
        AIServiceProtocol::parse(&binding.protocol).unwrap_or(AIServiceProtocol::OpenaiChat);
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let provider = matrix.resolve_provider(&binding.base_url, &protocol);
    let key = if provider.id == crate::app::ai_compatibility::UNKNOWN_PROVIDER_ID {
        let host = url::Url::parse(binding.base_url.trim())
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_else(|| "<invalid-host>".to_string());
        format!("unknown@{host}")
    } else {
        provider.id.clone()
    };
    (key, protocol.as_str().to_string())
}

fn capability_observation_key(binding: &GatewayBinding) -> (String, String) {
    use sha2::{Digest, Sha256};
    let (provider, protocol) = capability_provider_key(binding);
    let Ok(mut endpoint) = url::Url::parse(&binding.base_url) else {
        return (provider, protocol);
    };
    endpoint.set_query(None);
    endpoint.set_fragment(None);
    let identity = serde_json::to_vec(&(
        endpoint.as_str().trim_end_matches('/'),
        &binding.upstream_model,
    ))
    .expect("serializable endpoint identity");
    (
        format!("{provider}@{:x}", Sha256::digest(identity)),
        protocol,
    )
}

fn conversation_request_has_image(binding: &GatewayBinding, request: &Value) -> bool {
    binding.client == crate::session_service::service_routes::CLIENT_ID
        && ["input", "messages"].into_iter().any(|field| {
            request[field]
                .as_array()
                .into_iter()
                .flatten()
                .rfind(|message| message["role"] == "user")
                .is_some_and(|message| {
                    message["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|part| {
                            matches!(part["type"].as_str(), Some("input_image" | "image_url"))
                        })
                })
        })
}

fn observe_accepted_conversation_image(binding: &GatewayBinding, body: &[u8]) {
    if binding.client == crate::session_service::service_routes::CLIENT_ID
        && serde_json::from_slice::<Value>(body)
            .is_ok_and(|request| conversation_request_has_image(binding, &request))
    {
        persistence::observation_success(
            &binding.exposed_model,
            &binding.protocol,
            "user_image_accepted",
        );
    }
}

/// 已有两次以上成功回退观测时，提前把同一 Provider 的同类请求收敛到已知可用形状，
/// 避免每个新会话都先撞一次 400。只处理 Responses 入口。
fn apply_observed_responses_fallbacks(
    binding: &GatewayBinding,
    body: &[u8],
) -> (Vec<u8>, Vec<&'static str>) {
    let (provider, protocol) = capability_observation_key(binding);
    let observed = persistence::observed_features(&provider, &protocol);
    apply_observed_responses_body(body, &observed)
}

fn apply_observed_responses_body(body: &[u8], observed: &[String]) -> (Vec<u8>, Vec<&'static str>) {
    if observed.is_empty() {
        return (body.to_vec(), Vec::new());
    }
    let mut current = body.to_vec();
    let mut applied = Vec::new();
    if observed
        .iter()
        .any(|feature| feature == "reasoning_history")
    {
        if let Some(next) = response_reasoning_history_fallback(&current) {
            current = next;
            applied.push("reasoning_history");
        }
    }
    if observed.iter().any(|feature| feature == "tool_history") {
        if let Some(next) = response_tool_history_fallback(&current) {
            if next.len() <= OUTBOUND_BODY_LIMIT {
                current = next;
                applied.push("tool_history");
            }
        }
    }
    if !applied.is_empty() {
        persistence::event(GatewayEvent::ObservedPredegrade);
    }
    (current, applied)
}

#[derive(Debug)]
enum ResponsesFallbackFailure {
    Upstream(UpstreamError),
    IncompatibleNamespace(String),
    /// 降级改写后的请求体反而超过出站预算；必须在发出前拒绝。
    TooLarge(usize),
}

/// Only an explicit field refusal authorizes adaptation. A generic 400 does
/// not prove a tool or media capability is missing.
fn send_responses_with_compatibility_fallback<F>(
    binding: &GatewayBinding,
    outgoing_body: &[u8],
    send: &mut F,
) -> Result<ResponsesFallbackOutcome, ResponsesFallbackFailure>
where
    F: FnMut(&[u8]) -> Result<UpstreamResponse, UpstreamError>,
{
    let (provider, protocol) = capability_observation_key(binding);
    let observed = persistence::observed_features(&provider, &protocol);
    let (mut fallback_body, mut applied) = apply_observed_responses_body(outgoing_body, &observed);
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let capability =
        matrix.resolve_provider(&binding.base_url, &AIServiceProtocol::OpenaiResponses);
    let mut namespace_tools = crate::app::responses_tools::NamespaceTools::default();
    if capability.namespace_tools == crate::app::ai_compatibility::CapabilitySupport::Unsupported
        || observed.iter().any(|feature| feature == "namespace_tools")
    {
        if let Some((next, mapping)) = flatten_responses_namespace(&fallback_body)? {
            fallback_body = next;
            namespace_tools = mapping;
            applied.push("namespace_tools");
        }
    }
    if fallback_body.len() > OUTBOUND_BODY_LIMIT {
        return Err(ResponsesFallbackFailure::TooLarge(fallback_body.len()));
    }
    let preapplied = applied.len();
    let mut response = send_with_transient_retry(binding, &mut || send(&fallback_body))
        .map_err(ResponsesFallbackFailure::Upstream)?;
    for _ in 0..2 {
        if response.failure_class() != Some(request_policy::FailureClass::InvalidRequest) {
            break;
        }
        let error: Value =
            serde_json::from_slice(response.buffered_failure_body()).unwrap_or(Value::Null);
        let detail = [
            error["error"]["message"].as_str(),
            error["error"]["param"].as_str(),
            error["error"].as_str(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
        let refusal = [
            "unsupported",
            "not supported",
            "unknown",
            "invalid",
            "not allowed",
            "unexpected",
        ]
        .iter()
        .any(|word| detail.contains(word));
        if !refusal {
            break;
        }
        let mentions_item = |name| {
            detail
                .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                .any(|word| word == name)
        };
        let (feature, next) = if mentions_item("namespace")
            && namespace_tools.is_empty()
            && (mentions_item("tools") || mentions_item("tool") || mentions_item("namespace_tools"))
        {
            let Some((next, mapping)) = flatten_responses_namespace(&fallback_body)? else {
                break;
            };
            namespace_tools = mapping;
            ("namespace_tools", Some(next))
        } else if mentions_item("reasoning")
            && (detail.contains("input") || detail.contains("history") || detail.contains("item"))
            && !detail.contains("effort")
        {
            (
                "reasoning_history",
                response_reasoning_history_fallback(&fallback_body),
            )
        } else if mentions_item("tool_history")
            || (mentions_item("function_call")
                && (detail.contains("input")
                    || detail.contains("history")
                    || detail.contains("item"))
                && !mentions_item("function_call_output"))
        {
            (
                "tool_history",
                response_tool_history_fallback(&fallback_body),
            )
        } else {
            break;
        };
        let Some(next) = next else {
            break;
        };
        if next.len() > OUTBOUND_BODY_LIMIT {
            return Err(ResponsesFallbackFailure::TooLarge(next.len()));
        }
        fallback_body = next;
        applied.push(feature);
        match feature {
            "reasoning_history" => persistence::event(GatewayEvent::ReasoningHistoryFallback),
            "tool_history" => persistence::event(GatewayEvent::ToolHistoryFallback),
            _ => {}
        }
        response = send_with_transient_retry(binding, &mut || send(&fallback_body))
            .map_err(ResponsesFallbackFailure::Upstream)?;
    }

    let body = (!applied.is_empty()).then_some(fallback_body);
    Ok(ResponsesFallbackOutcome {
        response,
        body,
        applied,
        namespace_tools,
        preapplied,
    })
}

fn record_successful_responses_fallbacks(binding: &GatewayBinding, features: &[&str]) {
    if features.is_empty() {
        return;
    }
    let (provider, protocol) = capability_observation_key(binding);
    for feature in features {
        persistence::observation_success(&provider, &protocol, feature);
    }
    persistence::event(GatewayEvent::ObservedCompatibilitySuccess);
}

// A request-private lookup is retained through response forwarding, including SSE.
fn flatten_responses_namespace(
    body: &[u8],
) -> Result<Option<(Vec<u8>, crate::app::responses_tools::NamespaceTools)>, ResponsesFallbackFailure>
{
    let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
        return Ok(None);
    };
    if !request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["type"] == "namespace"))
    {
        return Ok(None);
    }
    let mapping = crate::app::responses_tools::NamespaceTools::flatten(&mut request)
        .map_err(ResponsesFallbackFailure::IncompatibleNamespace)?;
    Ok(Some((request.to_string().into_bytes(), mapping)))
}

fn summarize_responses_request(body: &[u8]) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return "invalid-json".to_string();
    };
    let model = value.get("model").and_then(Value::as_str).unwrap_or("");
    let stream = value
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let input_count = value
        .get("input")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or_default();
    let tool_types = value
        .get("tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("type").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let previous = value.get("previous_response_id").is_some();
    let store = value.get("store").and_then(Value::as_bool);
    format!(
        "model={model} stream={stream} input_items={input_count} tools={tool_types} previous_response_id={previous} store={store:?} bytes={}",
        body.len()
    )
}
/// OpenCode Go（`opencode.ai`）要求每个会话带稳定的 `x-opencode-session`。
///
/// 官方文档写明「每个会话发送一个稳定的 session ID，用于优化路由与 prompt 缓存」，
/// 没带就直接 400 `MissingSessionID`。客户端自己带了就原样透传；没有就由网关
/// 按「令牌 + 会话锚点（system/instructions + 第一条 user 消息）」派生一个稳定值：
/// 同一会话的多轮请求得到同一个 ID，不同会话互不串味，也不需要网关保存状态。
const OPENCODE_SESSION_HEADER: &str = "x-opencode-session";

fn upstream_requires_opencode_session(binding: &GatewayBinding) -> bool {
    url::Url::parse(binding.base_url.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "opencode.ai" || host.ends_with(".opencode.ai"))
}

fn opencode_session_for(
    binding: &GatewayBinding,
    client_session: Option<&str>,
    body: &[u8],
) -> Option<String> {
    if !upstream_requires_opencode_session(binding) {
        return None;
    }
    if let Some(value) = client_session
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(value.to_string());
    }
    Some(derive_opencode_session(binding, &conversation_anchor(body)))
}

fn opencode_session_for_value(
    binding: &GatewayBinding,
    client_session: Option<&str>,
    value: &Value,
) -> Option<String> {
    if !upstream_requires_opencode_session(binding) {
        return None;
    }
    if let Some(value) = client_session
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(value.to_string());
    }
    Some(derive_opencode_session(
        binding,
        &conversation_anchor_value(value),
    ))
}

/// 把会话头挂到上游请求上：非 OpenCode 上游原样返回，不额外发送陌生头。
fn with_opencode_session(
    request: reqwest::RequestBuilder,
    binding: &GatewayBinding,
    client_session: Option<&str>,
    body: &[u8],
) -> reqwest::RequestBuilder {
    match opencode_session_for(binding, client_session, body) {
        Some(session) => request.header(OPENCODE_SESSION_HEADER, session),
        None => request,
    }
}

/// FNV-1a：只求稳定，不求密码学强度；同一输入跨进程结果一致。
fn derive_opencode_session(binding: &GatewayBinding, anchor: &str) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in binding
        .token
        .as_bytes()
        .iter()
        .copied()
        .chain(std::iter::once(0x1f))
        .chain(anchor.as_bytes().iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("ses_himind_{hash:016x}")
}

/// 会话锚点：只取「开头不会变」的部分，否则每轮请求都会换 ID。
fn conversation_anchor(body: &[u8]) -> String {
    match serde_json::from_slice::<Value>(body) {
        Ok(value) => conversation_anchor_value(&value),
        Err(_) => String::new(),
    }
}

fn conversation_anchor_value(value: &Value) -> String {
    let mut parts = Vec::<String>::new();
    for key in ["instructions", "system"] {
        if let Some(system) = value.get(key) {
            let text = anchor_text(system);
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    let items = value
        .get("messages")
        .or_else(|| value.get("input"))
        .and_then(Value::as_array);
    if let Some(items) = items {
        for role in ["system", "developer", "user"] {
            let found = items
                .iter()
                .find(|item| item.get("role").and_then(Value::as_str) == Some(role));
            if let Some(item) = found {
                let text = anchor_text(item.get("content").unwrap_or(&Value::Null));
                if !text.is_empty() {
                    parts.push(text);
                }
            }
        }
    }
    parts.join("\u{1f}")
}

fn anchor_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
static TEST_UPSTREAM_TIMEOUT_MS: AtomicU64 = AtomicU64::new(0);

fn upstream_request_timeout() -> Duration {
    #[cfg(test)]
    if TEST_UPSTREAM_TIMEOUT_MS.load(Ordering::Relaxed) > 0 {
        return Duration::from_millis(TEST_UPSTREAM_TIMEOUT_MS.load(Ordering::Relaxed));
    }
    REQUEST_TIMEOUT
}

fn upstream_client(base_url: &str) -> reqwest::Result<reqwest::Client> {
    transport_pool::client(base_url, upstream_request_timeout())
}
/// OpenAI Chat 的流式响应默认不带用量，必须显式要求上游在末尾补一个 usage 块。
fn inject_stream_usage_flag(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let streaming = value
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !streaming {
        return body.to_vec();
    }
    let already_requested = value
        .get("stream_options")
        .and_then(|options| options.get("include_usage"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if already_requested {
        return body.to_vec();
    }
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };
    let options = object.entry("stream_options").or_insert_with(|| json!({}));
    if let Some(options) = options.as_object_mut() {
        options.insert("include_usage".to_string(), json!(true));
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Usage {
    input: u64,
    output: u64,
    cached: u64,
    reasoning: u64,
}

impl Usage {
    fn is_empty(&self) -> bool {
        self.input == 0 && self.output == 0 && self.cached == 0 && self.reasoning == 0
    }
}

fn number(value: &Value, path: &[&str]) -> u64 {
    let mut current = value;
    for key in path {
        match current.get(*key) {
            Some(next) => current = next,
            None => return 0,
        }
    }
    current.as_u64().unwrap_or(0)
}

/// 各协议的用量字段互不相同；缺失即视为「上游未报用量」。
fn extract_usage(protocol: &str, value: &Value) -> Usage {
    match protocol {
        "openai-chat" => Usage {
            input: number(value, &["usage", "prompt_tokens"]),
            output: number(value, &["usage", "completion_tokens"]),
            cached: number(value, &["usage", "prompt_tokens_details", "cached_tokens"]),
            reasoning: number(
                value,
                &["usage", "completion_tokens_details", "reasoning_tokens"],
            ),
        },
        "openai-responses" => Usage {
            input: number(value, &["usage", "input_tokens"]),
            output: number(value, &["usage", "output_tokens"]),
            cached: number(value, &["usage", "input_tokens_details", "cached_tokens"]),
            reasoning: number(
                value,
                &["usage", "output_tokens_details", "reasoning_tokens"],
            ),
        },
        "anthropic" => Usage {
            input: number(value, &["usage", "input_tokens"]),
            output: number(value, &["usage", "output_tokens"]),
            cached: number(value, &["usage", "cache_read_input_tokens"]),
            reasoning: 0,
        },
        _ => Usage::default(),
    }
}

/// SSE 里同一份用量可能分片出现（Anthropic 的 input 在 message_start、
/// output 在 message_delta），因此逐事件取最大值合并，而不是覆盖。
fn merge_usage(current: Usage, next: Usage) -> Usage {
    Usage {
        input: current.input.max(next.input),
        output: current.output.max(next.output),
        cached: current.cached.max(next.cached),
        reasoning: current.reasoning.max(next.reasoning),
    }
}

/// 从一行 SSE 数据里取用量。Responses 的用量挂在 `response.usage` 下。
fn usage_from_sse_line(protocol: &str, line: &str) -> Option<Usage> {
    let payload = line.trim().strip_prefix("data:")?.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return None;
    }
    let value: Value = serde_json::from_str(payload).ok()?;
    let usage = match protocol {
        // Responses 的用量挂在 `response.completed` 的 `response` 下。
        "openai-responses" => {
            let nested = value.get("response").unwrap_or(&value);
            extract_usage(protocol, nested)
        }
        // Anthropic 的 `message_start` 把用量放在 `message` 里，
        // `message_delta` 放在顶层——两处都要看。
        "anthropic" => {
            if value.get("usage").is_some() {
                extract_usage(protocol, &value)
            } else if let Some(message) = value.get("message") {
                extract_usage(protocol, message)
            } else {
                Usage::default()
            }
        }
        _ => extract_usage(protocol, &value),
    };
    (!usage.is_empty()).then_some(usage)
}

fn route(
    stream: &mut impl Write,
    resolver: &BindingResolver,
    head: &RequestHead,
    body: &[u8],
    started: Instant,
) -> Result<(), GatewayError> {
    let bindings = {
        let _registry_wait = request_runtime::registry_lock_scope()
            .map_err(|_| GatewayError::ConfigurationUnavailable)?;
        resolver().map_err(|_| GatewayError::ConfigurationUnavailable)?
    };
    request_runtime::remaining_time().map_err(|_| GatewayError::ConfigurationUnavailable)?;
    // 聚合模型目录由本机生成，不依赖任一上游 `/v1/models` 是否可用。
    if head.method == "GET" && normalize_api_path(&head.path) == "/models" {
        let token = token_from_headers(&head.headers).ok_or(GatewayError::UnknownToken)?;
        let scoped = bindings
            .iter()
            .filter(|binding| token_matches(&binding.token, &token))
            .collect::<Vec<_>>();
        if scoped.is_empty() {
            return Err(GatewayError::UnknownToken);
        }
        // 表面判定优先看令牌归属：Claude Desktop 的发现请求未必带自定义头，
        // 令牌属于谁比请求头可靠。
        let claude_desktop = is_claude_desktop_surface(&head.headers)
            || scoped
                .iter()
                .all(|binding| binding.client == "claude-desktop");
        return write_models_response(stream, &scoped, claude_desktop);
    }
    let required_protocol = path_protocol(&head.path).ok_or(GatewayError::UnsupportedPath)?;
    let candidates = authorize_candidates(&bindings, &head.headers, body, required_protocol)?;
    if crate::app::secure_import::contains_secret_body(body) {
        let _ = write_json_error(
            stream,
            400,
            "himind_secret_import_required",
            "检测到未处理的接入凭证。请通过安全导入通道重试；本次请求未转发到模型服务。",
        );
        return Ok(());
    }
    let binding = candidates
        .first()
        .cloned()
        .ok_or(GatewayError::UnknownModel)?;
    // 同请求故障转移只针对“同一 Provider、同一上游模型、同一协议”的路由：
    // 这样请求体改写结果完全一致，切换只需换 base_url / API Key。
    let translated_chat_batch =
        required_protocol == "openai-responses" && binding.protocol == "openai-chat";
    let retry_candidates = bounded_route_candidates(candidates, &binding, translated_chat_batch);
    // 单客户端并发闸门：槽在本次请求返回时释放，长流式请求会一直占槽。
    let Some(_request_slot) = acquire_request_slot(&binding.client) else {
        let message = format!(
            "客户端 {} 同时进行的推理请求过多（上限 {MAX_INFLIGHT_PER_CLIENT}），请稍后重试。request_id={}",
            binding.client,
            current_request_id()
        );
        let _ = write_json_error(stream, 429, "himind_gateway_too_many_requests", &message);
        let display_model = binding_exposed_model(&binding).to_string();
        record_usage(
            &binding,
            &display_model,
            false,
            429,
            Usage::default(),
            true,
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    };
    // 入口协议与上游协议不一致时走互译：
    // Anthropic → Chat/Responses、Responses → Chat、Chat → Responses。
    let translatable = matches!(
        (required_protocol, binding.protocol.as_str()),
        ("anthropic", "openai-chat" | "openai-responses")
            | ("openai-responses", "openai-chat")
            | ("openai-chat", "openai-responses")
    );
    if binding.protocol != required_protocol && !translatable {
        return Err(GatewayError::ProtocolMismatch);
    }
    forward(
        stream,
        &binding,
        &retry_candidates,
        head,
        body,
        required_protocol,
        started,
    )
}

fn models_payload(bindings: &[&GatewayBinding], claude_desktop: bool) -> String {
    let mut rows = bindings
        .iter()
        .map(|binding| {
            let exposed = binding_exposed_model(binding);
            let owner = if binding.profile_id.is_empty() {
                binding.service.clone()
            } else {
                binding.profile_id.clone()
            };
            let metadata = crate::api::ai::known_model_metadata(&binding.upstream_model);
            if claude_desktop {
                // id 必须中性（见 claude_desktop_model_alias 的说明），可读名字走
                // display_name：Claude 的过滤器只看 id。
                (
                    claude_desktop_model_alias(exposed),
                    owner,
                    Some(claude_desktop_display_name(exposed)),
                    metadata,
                )
            } else {
                (exposed.to_string(), owner, None, metadata)
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.0.cmp(&right.0));
    rows.dedup_by(|left, right| left.0 == right.0);
    let data = rows
        .into_iter()
        .map(|(id, owned_by, display_name, metadata)| {
            let mut item = json!({
                "id": id,
                "object": "model",
                "owned_by": owned_by,
            });
            if let Some(display_name) = display_name {
                item["display_name"] = json!(display_name);
                item["description"] = json!("HiMind 聚合模型");
            }
            if let Some(context_window) = metadata.context_window {
                item["context_window"] = json!(context_window);
                // Claude Desktop / Claude Code 读取 max_input_tokens；达到 1M 时
                // 再下 supports_1m，客户端才会生成 `<model>[1m]` 变体。
                item["max_input_tokens"] = json!(context_window);
                if context_window >= 1_000_000 {
                    item["supports_1m"] = json!(true);
                }
            }
            if let Some(max_output_tokens) = metadata.max_output_tokens {
                item["max_output_tokens"] = json!(max_output_tokens);
            }
            if !metadata.input_modalities.is_empty() {
                item["input_modalities"] = json!(metadata.input_modalities);
                if metadata.supports_image() {
                    item["supports_image_detail_original"] = json!(true);
                }
            }
            if !metadata.reasoning_efforts.is_empty() {
                item["reasoning_efforts"] = json!(metadata.reasoning_efforts);
                item["default_reasoning_effort"] = json!(metadata.default_reasoning_effort);
            }
            item
        })
        .collect::<Vec<_>>();
    let mut payload = json!({ "object": "list", "data": data });
    // magpie's App catalog projection (MIT; third-party/magpie). The HTTP parser
    // intentionally discards queries. Return both shapes for this token's surface,
    // so discovery and models.listSource?format=antigravity share the same allowlist.
    if !bindings.is_empty() && bindings.iter().all(|b| b.client == "antigravity") {
        let mut shown = bindings.to_vec();
        shown.sort_by(|a, b| {
            b.is_default
                .cmp(&a.is_default)
                .then_with(|| binding_exposed_model(a).cmp(binding_exposed_model(b)))
        });
        let mut ids = std::collections::HashSet::new();
        let list = shown
            .into_iter()
            .filter(|b| ids.insert(binding_exposed_model(b).to_string()))
            .take(32)
            .map(|b| {
                let id = binding_exposed_model(b);
                let metadata = crate::api::ai::known_model_metadata(&b.upstream_model);
                let mut entry = json!({"modelId":id,"displayName":id});
                if let Some(n) = metadata.context_window {
                    entry["maxTokens"] = json!(n);
                }
                // CC Switch v4.0.52: an output limit without sufficient context
                // can prevent agy from sending anything (maxMessageTokens).
                if let Some(n) = metadata.max_output_tokens.filter(|n| {
                    metadata
                        .context_window
                        .is_some_and(|c| *n > 0 && *n <= c / 2)
                }) {
                    entry["maxOutputTokens"] = json!(n);
                }
                // OpenAI-mode image transport and effort variants vary by client
                // version. Do not advertise either before real App verification.
                entry
            })
            .collect::<Vec<_>>();
        payload["list"] = json!(list);
    }
    payload.to_string()
}

fn write_models_response(
    stream: &mut impl Write,
    bindings: &[&GatewayBinding],
    claude_desktop: bool,
) -> Result<(), GatewayError> {
    let payload = models_payload(bindings, claude_desktop);
    let binding_id = bindings
        .first()
        .map(|binding| binding.id.as_str())
        .unwrap_or("models");
    let head = format!(
        "{}content-length: {}\r\n\r\n",
        gateway_response_head(200, "application/json", binding_id),
        payload.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(payload.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|_| GatewayError::Answered)
}
fn rewrite_request_model(body: &[u8], upstream_model: &str) -> Vec<u8> {
    if body.is_empty() || upstream_model.trim().is_empty() {
        return body.to_vec();
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };
    if !object.contains_key("model") {
        return body.to_vec();
    }
    object.insert("model".to_string(), json!(upstream_model));
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn rewrite_json_model(raw: &[u8], exposed_model: &str) -> Vec<u8> {
    if raw.is_empty() {
        return raw.to_vec();
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(raw) else {
        return raw.to_vec();
    };
    let has_model = value.get("model").is_some();
    let has_responses_output = value.get("output").is_some() || value.get("output_text").is_some();
    if !has_model && !has_responses_output {
        return raw.to_vec();
    }
    if has_model && !exposed_model.trim().is_empty() {
        value["model"] = json!(exposed_model);
    }
    sanitize_responses_output(&mut value);
    serde_json::to_vec(&value).unwrap_or_else(|_| raw.to_vec())
}

/// 清洗原生 Responses 响应里的可见文本。工具参数、结构化输出等字段不动，
/// 只处理最终给用户/客户端看的 `output_text`。
fn sanitize_responses_output(value: &mut Value) -> usize {
    let mut removed = sanitize_text_field(value, "output_text");
    if let Some(output) = value.get_mut("output").and_then(Value::as_array_mut) {
        for item in output {
            removed += sanitize_output_item(item);
        }
    }
    removed
}

fn sanitize_output_item(item: &mut Value) -> usize {
    if item.get("type").and_then(Value::as_str) != Some("message") {
        return 0;
    }
    item.get_mut("content")
        .and_then(Value::as_array_mut)
        .map(|parts| parts.iter_mut().map(sanitize_content_part).sum())
        .unwrap_or(0)
}

fn sanitize_content_part(part: &mut Value) -> usize {
    match part.get("type").and_then(Value::as_str) {
        Some("output_text" | "text") => sanitize_text_field(part, "text"),
        Some("refusal") => sanitize_text_field(part, "refusal"),
        _ => 0,
    }
}

fn sanitize_text_field(object: &mut Value, field: &str) -> usize {
    object
        .get_mut(field)
        .map(sanitize_string_value)
        .unwrap_or(0)
}

fn sanitize_string_value(value: &mut Value) -> usize {
    let Some(text) = value.as_str().map(str::to_string) else {
        return 0;
    };
    let (clean, removed) = sanitize_reasoning_tags(&text);
    if removed > 0 {
        *value = json!(clean);
    }
    removed
}

/// 入口是原生 Responses 时，assistant 历史里已有的闭合标签也会被上游模型看到。
/// 只清洗 assistant 消息，用户/系统消息保持原样，避免改写用户输入。
fn sanitize_responses_request_input(request: &mut Value) -> usize {
    let Some(input) = request.get_mut("input").and_then(Value::as_array_mut) else {
        return 0;
    };
    let mut removed = 0;
    for item in input {
        let is_assistant_message = item.get("type").and_then(Value::as_str) == Some("message")
            && item.get("role").and_then(Value::as_str) == Some("assistant");
        if !is_assistant_message {
            continue;
        }
        if let Some(content) = item.get_mut("content") {
            removed += match content {
                Value::String(_) => sanitize_string_value(content),
                Value::Array(parts) => parts.iter_mut().map(sanitize_content_part).sum(),
                _ => 0,
            };
        }
    }
    removed
}

/// 原生 SSE 事件里的文本字段清洗。`reasoning` 等事件不会命中这些字段。
fn sanitize_responses_stream_event(
    value: &mut Value,
    event_type: Option<&str>,
    sanitizer: &mut ReasoningTagSanitizer,
) -> Option<usize> {
    match event_type {
        Some("response.output_text.delta") => {
            let delta = value
                .get("delta")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let clean = sanitizer.push(delta);
            value["delta"] = json!(clean);
            Some(0)
        }
        Some("response.output_text.done") => Some(sanitize_text_field(value, "text")),
        Some("response.content_part.added" | "response.content_part.done") => Some(
            value
                .get_mut("part")
                .map(sanitize_content_part)
                .unwrap_or(0),
        ),
        Some("response.output_item.added" | "response.output_item.done") => {
            Some(value.get_mut("item").map(sanitize_output_item).unwrap_or(0))
        }
        Some("response.completed" | "response.incomplete" | "response.failed") => Some(
            value
                .get_mut("response")
                .map(sanitize_responses_output)
                .unwrap_or(0),
        ),
        _ => None,
    }
}

fn rewrite_sse_model_line(
    line: &str,
    exposed_model: &str,
    sanitizer: &mut ReasoningTagSanitizer,
) -> String {
    let trimmed = line.trim_end_matches('\r');
    let Some(payload) = trimmed.strip_prefix("data:") else {
        return line.to_string();
    };
    let payload = payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return line.to_string();
    }
    let Ok(mut value) = serde_json::from_str::<Value>(payload) else {
        return line.to_string();
    };
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .map(str::to_string);
    let handled = sanitize_responses_stream_event(&mut value, event_type.as_deref(), sanitizer);
    let has_model = value.get("model").is_some();
    if handled.is_none() && !has_model {
        return line.to_string();
    }
    if has_model && !exposed_model.trim().is_empty() {
        value["model"] = json!(exposed_model);
    }
    format!("data: {value}")
}
const TRANSIENT_UPSTREAM_MAX_ATTEMPTS: usize = 2;
const MAX_ROUTE_ATTEMPTS: usize = 4;

fn bounded_route_candidates(
    candidates: Vec<GatewayBinding>,
    primary: &GatewayBinding,
    translated_chat_batch: bool,
) -> Vec<GatewayBinding> {
    candidates
        .into_iter()
        .filter(|candidate| {
            if candidate.protocol != primary.protocol {
                return false;
            }
            if translated_chat_batch {
                // The Responses->Chat sender rebuilds and normalizes every
                // candidate's request independently, so different services and
                // upstream models may safely participate before first byte.
                return true;
            }
            // Direct/other translators currently share one serialized payload.
            candidate.upstream_model == primary.upstream_model
                && capability_provider_key(candidate).0 == capability_provider_key(primary).0
        })
        .take(MAX_ROUTE_ATTEMPTS)
        .collect()
}

/// Recovery is bounded, but a provider may already have charged or performed
/// work before an error. No retry is permitted after consuming a successful body.
fn send_with_transient_retry<F>(
    binding: &GatewayBinding,
    send: &mut F,
) -> Result<UpstreamResponse, UpstreamError>
where
    F: FnMut() -> Result<UpstreamResponse, UpstreamError>,
{
    for attempt in 1..=TRANSIENT_UPSTREAM_MAX_ATTEMPTS {
        let mut response = send()?;
        let class = response.failure_class();
        let delay = class.and_then(|class| {
            request_policy::retry_delay(
                class,
                attempt,
                response.retry_after(),
                request_runtime::retry_seed(),
            )
        });
        if let Some(delay) = delay.filter(|_| attempt < TRANSIENT_UPSTREAM_MAX_ATTEMPTS) {
            if request_runtime::permits_retry_wait(delay).is_ok() {
                persistence::event(GatewayEvent::TransientRetry {
                    status: response.status().as_u16(),
                    attempt,
                });
                drop(response);
                thread::sleep(delay);
                continue;
            }
        }
        return Ok(response);
    }
    unreachable!("transient retry loop always returns")
}

fn send_upstream_with_transient_retry<F>(
    binding: &GatewayBinding,
    payload: &[u8],
    send: &mut F,
) -> Result<UpstreamResponse, UpstreamError>
where
    F: FnMut(&[u8]) -> Result<UpstreamResponse, UpstreamError>,
{
    send_with_transient_retry(binding, &mut || send(payload))
}

fn forward(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    retry_candidates: &[GatewayBinding],
    head: &RequestHead,
    body: &[u8],
    kind: &str,
    started: Instant,
) -> Result<(), GatewayError> {
    // 客户端请求使用 exposed_model，上游只能看到真实 upstream_model。
    let rewritten_body = rewrite_request_model(body, &binding.upstream_model);
    let body = rewritten_body.as_slice();
    let display_model = binding_exposed_model(binding).to_string();
    // Claude Code / Claude Desktop 讲 Anthropic：按上游协议选择互译实现。
    if kind == "anthropic" {
        if binding.protocol == "openai-chat" {
            return forward_translated(stream, binding, retry_candidates, body, started);
        }
        if binding.protocol == "openai-responses" {
            return forward_anthropic_responses_translated(
                stream,
                binding,
                retry_candidates,
                body,
                started,
            );
        }
    }
    let request_summary = if kind == "openai-responses" {
        summarize_responses_request(body)
    } else {
        String::new()
    };
    // Anthropic 入口直通上游时，上游 400 只会被记成 status + 字节数，
    // 事后完全无法复盘。这里先按结构清点一次请求，失败日志直接带上它。
    let anthropic_request_profile = if kind == "anthropic" {
        serde_json::from_slice::<Value>(body)
            .map(|request| describe_request_structure(&request))
            .unwrap_or_else(|_| "invalid-json".to_string())
    } else {
        String::new()
    };
    let mut namespace_tools = crate::app::responses_tools::NamespaceTools::default();
    let normalized_responses = if kind == "openai-responses" {
        let request: Value = serde_json::from_slice(body)
            .map_err(|_| translate_error(stream, "Responses 请求体不是合法 JSON"))?;
        let normalized = if binding.client == crate::session_service::service_routes::CLIENT_ID {
            crate::app::responses_media::normalize_conversation_request(request)
        } else {
            crate::app::responses_media::normalize_request(request)
        }
        .map_err(|error| media_normalize_error(stream, &error))?;
        if normalized.stats.images_total > 0 {
            persistence::event(GatewayEvent::MediaNormalized);
        }
        for _warning in normalized.warnings {
            persistence::event(GatewayEvent::MediaWarning);
        }
        let mut request = normalized.request;
        if binding.protocol == "openai-chat" {
            namespace_tools = crate::app::responses_tools::NamespaceTools::flatten(&mut request)
                .map_err(|error| translate_error(stream, &error))?;
        }
        let removed = sanitize_responses_request_input(&mut request);
        if removed > 0 {
            persistence::event(GatewayEvent::InputTagsSanitized { count: removed });
        }
        Some(request)
    } else {
        None
    };
    // Codex 只讲 Responses，同样落在 Chat 上游上。
    if kind == "openai-responses" && binding.protocol == "openai-chat" {
        return forward_responses_translated(
            stream,
            binding,
            retry_candidates,
            normalized_responses
                .as_ref()
                .expect("Responses request was normalized above"),
            head.headers
                .get(OPENCODE_SESSION_HEADER)
                .map(String::as_str),
            &namespace_tools,
            started,
        );
    }
    // OpenCode 等通用客户端讲 Chat，落在只提供 Responses 的上游上。
    if kind == "openai-chat" && binding.protocol == "openai-responses" {
        return forward_chat_responses_translated(stream, binding, retry_candidates, body, started);
    }
    let compatibility_request = match normalized_responses {
        Some(request) => Some(request),
        None if kind == "openai-chat" => {
            serde_json::from_slice::<Value>(&inject_stream_usage_flag(body)).ok()
        }
        None => serde_json::from_slice::<Value>(body).ok(),
    };
    let (outgoing_body, mut attempted_normalizations) = match compatibility_request {
        Some(request) => {
            let normalized = normalize_compatibility_request(
                stream,
                binding,
                binding.protocol.as_str(),
                request,
            )?;
            let body = serde_json::to_vec(&normalized.request)
                .map_err(|error| media_normalize_error(stream, &error.to_string()))?;
            (body, normalized.attempted)
        }
        None => (body.to_vec(), Vec::new()),
    };
    let responses_entry = kind == "openai-responses" && binding.protocol == "openai-responses";
    if kind != "models" {
        enforce_outbound_body_limit(stream, outgoing_body.len())?;
    }
    let method =
        reqwest::Method::from_bytes(head.method.as_bytes()).unwrap_or(reqwest::Method::POST);
    let active_index = std::cell::Cell::new(0usize);
    let mut namespace_error = None;
    let response =
        send_with_route_failover_details(retry_candidates, &active_index, &mut |candidate| {
            let mut send_upstream = |payload: &[u8]| {
                let protocol = upstream_protocol(&candidate.protocol);
                let upstream_url = upstream_endpoint_url(
                    &candidate.base_url,
                    &protocol,
                    protocol_endpoint(&protocol),
                );
                let client = upstream_client(&upstream_url)?;
                let mut request = client
                    .request(method.clone(), &upstream_url)
                    .header("accept-encoding", "identity");
                for (name, value) in &head.headers {
                    if is_forwarded_request_header(name) {
                        request = request.header(name.as_str(), value.as_str());
                    }
                }
                // Anthropic 只用 `x-api-key`；同时发 Authorization 会被部分上游判为无效凭据。
                request = if candidate.protocol == "anthropic" {
                    request
                        .header("x-api-key", candidate.api_key.as_str())
                        .header("anthropic-version", ANTHROPIC_VERSION)
                } else {
                    request.header("authorization", format!("Bearer {}", candidate.api_key))
                };
                request = with_opencode_session(
                    request,
                    candidate,
                    head.headers
                        .get(OPENCODE_SESSION_HEADER)
                        .map(String::as_str),
                    body,
                );
                if kind != "models" {
                    request = request.body(payload.to_vec());
                }
                send_request(request)
            };
            let outcome = if responses_entry {
                match send_responses_with_compatibility_fallback(
                    candidate,
                    &outgoing_body,
                    &mut send_upstream,
                ) {
                    Ok(outcome) => outcome,
                    Err(ResponsesFallbackFailure::TooLarge(actual)) => {
                        return Err(UpstreamError::PayloadTooLarge(actual))
                    }
                    Err(ResponsesFallbackFailure::Upstream(error)) => return Err(error),
                    Err(ResponsesFallbackFailure::IncompatibleNamespace(error)) => {
                        namespace_error = Some(error);
                        return Err(UpstreamError::CircuitUnavailable);
                    }
                }
            } else {
                ResponsesFallbackOutcome {
                    response: send_upstream_with_transient_retry(
                        candidate,
                        &outgoing_body,
                        &mut send_upstream,
                    )?,
                    body: None,
                    applied: Vec::new(),
                    namespace_tools: Default::default(),
                    preapplied: 0,
                }
            };
            Ok(outcome)
        });
    if let Some(error) = namespace_error {
        return Err(translate_error(stream, &error));
    }
    let fallback_outcome = match response {
        Ok(outcome) => outcome,
        Err(UpstreamError::PayloadTooLarge(actual)) => {
            return enforce_outbound_body_limit(stream, actual)
        }
        Err(error) => return Err(write_upstream_failure(stream, &error)),
    };
    // 运行时回退也是“已经降级过”的事实，必须进诊断；否则最终仍 400 时
    // 用户会被告知去排查早已被移除的字段。
    for _ in &fallback_outcome.applied {
        attempted_normalizations.push(crate::app::ai_compatibility::NormalizationAction::Degrade);
    }
    let learned_features = &fallback_outcome.applied[fallback_outcome.preapplied..];
    let namespace_tools = fallback_outcome.namespace_tools;
    let mut response = fallback_outcome.response;
    let final_request_body = fallback_outcome.body;
    let response_binding = retry_candidates.get(active_index.get()).unwrap_or(binding);
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let streaming = content_type.contains("text/event-stream");

    // 上游失败时先完整收下错误体：既便于本机诊断，也避免把空 502
    // 当成正常的流式响应交给客户端，导致真正原因被吞掉。
    if !status.is_success() {
        let upstream_headers = response.headers().clone();
        let raw = read_error_body(response);
        let upstream_protocol = upstream_protocol(&response_binding.protocol);
        let upstream_url = upstream_endpoint_url(
            &response_binding.base_url,
            &upstream_protocol,
            protocol_endpoint(&upstream_protocol),
        );
        log_upstream_failure(
            response_binding,
            &upstream_url,
            status.as_u16(),
            &raw,
            &request_summary,
            &anthropic_request_profile,
        );
        if status.as_u16() == 404 {
            write_upstream_not_found_diagnostic(
                stream,
                kind,
                response_binding,
                &upstream_url,
                status.as_u16(),
                &raw,
            )?;
            record_usage(
                response_binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        if matches!(status.as_u16(), 400 | 422)
            || (status.as_u16() == 415
                && response_binding.client == crate::session_service::service_routes::CLIENT_ID)
        {
            let request = serde_json::from_slice::<Value>(
                final_request_body.as_deref().unwrap_or(&outgoing_body),
            )
            .unwrap_or_else(|_| json!({}));
            write_upstream_compatibility_diagnostic(
                stream,
                CompatibilityDiagnosticInput {
                    status,
                    binding: response_binding,
                    client_protocol: kind,
                    request: &request,
                    upstream_body: &raw,
                    upstream_headers: &upstream_headers,
                    attempted_normalizations: attempted_normalizations.clone(),
                },
            )?;
            if kind != "models" {
                record_usage(
                    response_binding,
                    &display_model,
                    streaming,
                    status.as_u16(),
                    Usage::default(),
                    true,
                    started.elapsed().as_millis() as u64,
                );
            }
            return Ok(());
        }
        write_json_error(
            stream,
            status.as_u16(),
            "himind_gateway_upstream_rejected",
            "上游拒绝请求；请凭 request_id 查询安全诊断。",
        )
        .map_err(|_| GatewayError::Answered)?;
        if kind != "models" {
            record_usage(
                response_binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
        }
        return Ok(());
    }

    // 流式：长度不可知，用 `Connection: close` 结束，客户端按 EOF 收尾。
    if streaming {
        if kind == "openai-responses"
            && response_binding.protocol == "openai-responses"
            && response_binding.client == crate::session_service::service_routes::CLIENT_ID
        {
            if let Some(observation) = conversation_timing::Observation::from_headers(
                &head.headers,
                &response_binding.upstream_model,
            ) {
                request_runtime::observe_conversation(observation);
            }
        }
        let mut content_sanitizer = ReasoningTagSanitizer::default();
        let mut scanner = StreamScanner::new(response_binding.protocol.clone());
        let complete = relay_stream(
            stream,
            &mut response,
            &response_binding.id,
            &response_binding.protocol,
            |line| {
                scanner.push(format!("{line}\n").as_bytes());
                format!(
                    "{}\n",
                    namespace_tools.restore_events(&rewrite_sse_model_line(
                        line,
                        &display_model,
                        &mut content_sanitizer
                    ))
                )
            },
        );
        if content_sanitizer.removed() > 0 {
            persistence::event(GatewayEvent::OutputTagsSanitized {
                count: content_sanitizer.removed(),
            });
        }
        if complete {
            record_successful_responses_fallbacks(response_binding, learned_features);
            observe_accepted_conversation_image(
                response_binding,
                final_request_body.as_deref().unwrap_or(&outgoing_body),
            );
        }
        let usage = scanner.usage;
        if kind == "models" {
            request_runtime::finish_route_outcome(
                &route_health_identity(response_binding),
                if complete { status.as_u16() } else { 502 },
            );
        }
        if kind != "models" {
            record_usage(
                response_binding,
                &display_model,
                true,
                if complete { status.as_u16() } else { 502 },
                usage,
                !complete || usage.is_empty(),
                started.elapsed().as_millis() as u64,
            );
        }
        return Ok(());
    }

    // 非流式：先收完再写，才能给出准确的 content-length。
    let raw = match read_success_body(response) {
        Ok(raw) => raw,
        Err(failure) => {
            let message = "上游响应读取未完成，已拒绝转发。";
            log_transport_outcome(failure.code(), false);
            let _ = write_json_error(stream, 502, failure.code(), message);
            record_usage(
                response_binding,
                &display_model,
                false,
                502,
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
    };
    let output_raw = namespace_tools.restore_json(&rewrite_json_model(&raw, &display_model));
    let delivered = write_buffered_head(
        stream,
        status.as_u16(),
        &content_type,
        &response_binding.id,
        output_raw.len(),
    )
    .and_then(|_| stream.write_all(&output_raw))
    .and_then(|_| stream.flush())
    .is_ok();
    if kind == "models" {
        request_runtime::finish_route_outcome(
            &route_health_identity(response_binding),
            if delivered { status.as_u16() } else { 502 },
        );
    }
    if !delivered {
        log_transport_outcome("himind_gateway_client_io", true);
    }
    if kind != "models" {
        let parsed = serde_json::from_slice::<Value>(&raw);
        if parsed
            .as_ref()
            .is_ok_and(|value| value.is_object() && value.get("error").is_none())
        {
            record_successful_responses_fallbacks(response_binding, learned_features);
        }
        if parsed
            .as_ref()
            .is_ok_and(|value| value["status"] == "completed")
        {
            observe_accepted_conversation_image(
                response_binding,
                final_request_body.as_deref().unwrap_or(&outgoing_body),
            );
        }
        let usage = parsed
            .map(|value| extract_usage(&response_binding.protocol, &value))
            .unwrap_or_default();
        record_usage(
            response_binding,
            &display_model,
            false,
            if delivered { status.as_u16() } else { 502 },
            usage,
            usage.is_empty(),
            started.elapsed().as_millis() as u64,
        );
    }
    Ok(())
}

/// Anthropic 入口 → OpenAI 上游：请求翻译、响应翻译，用量照记。
fn forward_translated(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    retry_candidates: &[GatewayBinding],
    body: &[u8],
    started: Instant,
) -> Result<(), GatewayError> {
    let kind = binding.entry_protocol.as_str();
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => {
            return Err(translate_error(stream, "Anthropic 请求体不是合法 JSON"));
        }
    };
    let streaming = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let display_model = binding_exposed_model(binding).to_string();
    let openai_body =
        match crate::app::anthropic_openai::request_to_openai(&request, &binding.default_model) {
            Ok(openai_body) => openai_body,
            Err(error) => return Err(translate_error(stream, &error)),
        };
    let openai_normalized =
        normalize_compatibility_request(stream, binding, "openai-chat", openai_body)?;
    let attempted_normalizations = openai_normalized.attempted.clone();
    let openai_payload = openai_normalized.request.to_string();
    enforce_outbound_body_limit(stream, openai_payload.len())?;
    let non_empty_candidates = if retry_candidates.is_empty() {
        std::slice::from_ref(binding)
    } else {
        retry_candidates
    };
    let active_index = std::cell::Cell::new(0usize);
    let mut send = |candidate: &GatewayBinding| {
        let client = upstream_client(&candidate.base_url)?;
        let request = client
            .post(upstream_endpoint_url(
                &candidate.base_url,
                &AIServiceProtocol::OpenaiChat,
                UpstreamEndpoint::ChatCompletions,
            ))
            .header("authorization", format!("Bearer {}", candidate.api_key))
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        send_request(
            with_opencode_session(request, candidate, None, body).body(openai_payload.clone()),
        )
    };
    let mut response =
        send_with_route_failover(non_empty_candidates, &active_index, &mut |candidate| {
            send_with_transient_retry(candidate, &mut || send(candidate))
        })
        .map_err(|error| write_upstream_failure(stream, &error))?;
    let binding = non_empty_candidates
        .get(active_index.get())
        .unwrap_or(binding);
    let status = response.status();
    if !status.is_success() {
        // 上游错误原样翻成 Anthropic 的错误体，客户端才能显示真实原因。
        let upstream_headers = response.headers().clone();
        let raw_error = read_error_body(response);
        let detail = "上游拒绝请求；请凭 request_id 查询安全诊断。";
        let upstream_url = upstream_endpoint_url(
            &binding.base_url,
            &AIServiceProtocol::OpenaiChat,
            UpstreamEndpoint::ChatCompletions,
        );
        log_upstream_failure(binding, &upstream_url, status.as_u16(), &raw_error, "", "");
        if status.as_u16() == 404 {
            write_upstream_not_found_diagnostic(
                stream,
                kind,
                binding,
                &upstream_url,
                status.as_u16(),
                &raw_error,
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        if matches!(status.as_u16(), 400 | 422) {
            let request = serde_json::from_slice::<Value>(body).unwrap_or_else(|_| json!({}));
            write_upstream_compatibility_diagnostic(
                stream,
                CompatibilityDiagnosticInput {
                    status,
                    binding,
                    client_protocol: kind,
                    request: &request,
                    upstream_body: &raw_error,
                    upstream_headers: &upstream_headers,
                    attempted_normalizations: attempted_normalizations.clone(),
                },
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        let payload = json!({
            "type": "error",
            "error": { "type": "api_error", "code": "himind_gateway_upstream_rejected", "request_id": current_request_id(), "message": detail },
        })
        .to_string();
        let head = format!(
            "{}content-length: {}\r\n\r\n",
            gateway_response_head(status.as_u16(), "application/json", &binding.id),
            payload.len()
        );
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush());
        record_usage(
            binding,
            &display_model,
            streaming,
            status.as_u16(),
            Usage::default(),
            true,
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    if streaming {
        let mut translator =
            crate::app::anthropic_openai::AnthropicStream::new(display_model.clone());
        let complete = relay_stream(stream, &mut response, &binding.id, "openai-chat", |line| {
            translator.push_line(line).concat()
        });
        let mut failed = !complete || translator.failed();
        if !failed {
            let tail = translator.finish().concat();
            let delivered = stream
                .write_all(tail.as_bytes())
                .and_then(|_| stream.flush())
                .is_ok();
            if !delivered {
                request_runtime::abandon_route_outcome();
            }
            failed = !delivered || translator.failed();
        }
        let (input, output) = translator.usage();
        record_usage(
            binding,
            &display_model,
            true,
            if failed { 502 } else { status.as_u16() },
            Usage {
                input,
                output,
                cached: 0,
                reasoning: 0,
            },
            failed || (input == 0 && output == 0),
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    let raw = match read_success_body(response) {
        Ok(raw) => raw,
        Err(failure) => {
            let message = "上游响应读取未完成，已拒绝转发。";
            log_transport_outcome(failure.code(), false);
            let _ = write_json_error(stream, 502, failure.code(), message);
            record_usage(
                binding,
                &display_model,
                false,
                502,
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
    };
    let openai: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let anthropic =
        match crate::app::anthropic_openai::response_to_anthropic(&openai, &display_model) {
            Ok(anthropic) => anthropic,
            Err(error) => return Err(translate_error(stream, &error)),
        };
    let usage = extract_usage("openai-chat", &openai);
    let payload = anthropic.to_string();
    let head = format!(
        "{}content-length: {}\r\n\r\n",
        gateway_response_head(status.as_u16(), "application/json", &binding.id),
        payload.len()
    );
    let delivered = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(payload.as_bytes()))
        .and_then(|_| stream.flush())
        .is_ok();
    if !delivered {
        log_transport_outcome("himind_gateway_client_io", true);
    }
    record_usage(
        binding,
        &display_model,
        false,
        if delivered { status.as_u16() } else { 502 },
        usage,
        usage.is_empty(),
        started.elapsed().as_millis() as u64,
    );
    Ok(())
}

/// Anthropic 入口 → Responses 上游：参考 cc-switch 的直接转换边界，
/// 把命名事件 SSE 转换为 Anthropic message/content_block 生命周期。
fn forward_anthropic_responses_translated(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    retry_candidates: &[GatewayBinding],
    body: &[u8],
    started: Instant,
) -> Result<(), GatewayError> {
    let kind = binding.entry_protocol.as_str();
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return Err(translate_error(stream, "Anthropic 请求体不是合法 JSON")),
    };
    let streaming = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let display_model = binding_exposed_model(binding).to_string();
    let responses_body = match crate::app::anthropic_responses::request_to_responses(
        &request,
        &binding.default_model,
    ) {
        Ok(body) => body,
        Err(error) => return Err(translate_error(stream, &error)),
    };
    let responses_normalized =
        normalize_compatibility_request(stream, binding, "openai-responses", responses_body)?;
    let attempted_normalizations = responses_normalized.attempted;
    let payload = responses_normalized.request.to_string().into_bytes();
    enforce_outbound_body_limit(stream, payload.len())?;
    let non_empty_candidates = if retry_candidates.is_empty() {
        std::slice::from_ref(binding)
    } else {
        retry_candidates
    };
    let active_index = std::cell::Cell::new(0usize);
    let mut send = |candidate: &GatewayBinding, payload: &[u8]| {
        let client = upstream_client(&candidate.base_url)?;
        let request_builder = client
            .post(upstream_endpoint_url(
                &candidate.base_url,
                &AIServiceProtocol::OpenaiResponses,
                UpstreamEndpoint::Responses,
            ))
            .header("authorization", format!("Bearer {}", candidate.api_key))
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        send_request(
            with_opencode_session(request_builder, candidate, None, body).body(payload.to_vec()),
        )
    };
    let mut response =
        send_with_route_failover(non_empty_candidates, &active_index, &mut |candidate| {
            send_with_transient_retry(candidate, &mut || send(candidate, &payload))
        })
        .map_err(|error| write_upstream_failure(stream, &error))?;
    let binding = non_empty_candidates
        .get(active_index.get())
        .unwrap_or(binding);
    let final_request_body = Some(payload.clone());
    let status = response.status();
    if !status.is_success() {
        let upstream_headers = response.headers().clone();
        let raw_error = read_error_body(response);
        let detail = "上游拒绝请求；请凭 request_id 查询安全诊断。";
        let upstream_url = upstream_endpoint_url(
            &binding.base_url,
            &AIServiceProtocol::OpenaiResponses,
            UpstreamEndpoint::Responses,
        );
        log_upstream_failure(binding, &upstream_url, status.as_u16(), &raw_error, "", "");
        if status.as_u16() == 404 {
            write_upstream_not_found_diagnostic(
                stream,
                kind,
                binding,
                &upstream_url,
                status.as_u16(),
                &raw_error,
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        if matches!(status.as_u16(), 400 | 422) {
            let request =
                serde_json::from_slice::<Value>(final_request_body.as_deref().unwrap_or(body))
                    .unwrap_or_else(|_| json!({}));
            write_upstream_compatibility_diagnostic(
                stream,
                CompatibilityDiagnosticInput {
                    status,
                    binding,
                    client_protocol: kind,
                    request: &request,
                    upstream_body: &raw_error,
                    upstream_headers: &upstream_headers,
                    attempted_normalizations: attempted_normalizations.clone(),
                },
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        let payload = json!({
            "type": "error",
            "error": { "type": "api_error", "code": "himind_gateway_upstream_rejected", "request_id": current_request_id(), "message": detail },
        })
        .to_string();
        let head = format!(
            "{}content-length: {}\r\n\r\n",
            gateway_response_head(status.as_u16(), "application/json", &binding.id),
            payload.len()
        );
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush());
        record_usage(
            binding,
            &display_model,
            streaming,
            status.as_u16(),
            Usage::default(),
            true,
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    if streaming && content_type.contains("text/event-stream") {
        let mut translator =
            crate::app::anthropic_responses::AnthropicResponsesStream::new(display_model.clone());
        let complete = relay_stream(
            stream,
            &mut response,
            &binding.id,
            "openai-responses",
            |line| translator.push_line(line).concat(),
        );
        let mut failed = !complete || translator.failed();
        if !failed {
            let tail = translator.finish().concat();
            let delivered = stream
                .write_all(tail.as_bytes())
                .and_then(|_| stream.flush())
                .is_ok();
            if !delivered {
                request_runtime::abandon_route_outcome();
            }
            failed = !delivered || translator.failed();
        }
        let (input, output) = translator.usage();
        record_usage(
            binding,
            &display_model,
            true,
            if failed { 502 } else { status.as_u16() },
            Usage {
                input,
                output,
                cached: 0,
                reasoning: 0,
            },
            failed || (input == 0 && output == 0),
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    let raw = match read_success_body(response) {
        Ok(raw) => raw,
        Err(failure) => {
            let message = "上游响应读取未完成，已拒绝转发。";
            log_transport_outcome(failure.code(), false);
            let _ = write_json_error(stream, 502, failure.code(), message);
            record_usage(
                binding,
                &display_model,
                false,
                502,
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
    };
    let upstream: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let usage = extract_usage("openai-responses", &upstream);
    let mut delivered = true;
    if streaming {
        let payload = match crate::app::anthropic_responses::response_to_anthropic_sse(
            &upstream,
            &display_model,
        ) {
            Ok(payload) => payload,
            Err(error) => return Err(translate_error(stream, &error)),
        };
        delivered &= write_stream_head(stream, status.as_u16(), "text/event-stream", &binding.id)
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush())
            .is_ok();
    } else {
        let payload =
            match crate::app::anthropic_responses::response_to_anthropic(&upstream, &display_model)
            {
                Ok(payload) => payload.to_string(),
                Err(error) => return Err(translate_error(stream, &error)),
            };
        let head = format!(
            "{}content-length: {}\r\n\r\n",
            gateway_response_head(status.as_u16(), "application/json", &binding.id),
            payload.len()
        );
        delivered &= stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush())
            .is_ok();
    }
    if !delivered {
        log_transport_outcome("himind_gateway_client_io", true);
    }
    record_usage(
        binding,
        &display_model,
        streaming,
        if delivered { status.as_u16() } else { 502 },
        usage,
        usage.is_empty(),
        started.elapsed().as_millis() as u64,
    );
    Ok(())
}

/// Responses 入口 → Chat 上游：请求翻译、响应翻译，用量照记。
///
/// Codex 0.150 起只讲 Responses（`wire_api = "chat"` 已被移除），所以这条路
/// 是它接任何 Chat 类上游的唯一入口。
fn forward_responses_translated(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    retry_candidates: &[GatewayBinding],
    request: &Value,
    client_session: Option<&str>,
    namespace_tools: &crate::app::responses_tools::NamespaceTools,
    started: Instant,
) -> Result<(), GatewayError> {
    let kind = binding.entry_protocol.as_str();
    let streaming = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let non_empty_candidates = if retry_candidates.is_empty() {
        std::slice::from_ref(binding)
    } else {
        retry_candidates
    };
    let active_index = std::cell::Cell::new(0usize);
    let mut candidate_attempted = Vec::new();
    let mut prepared_candidates = Vec::new();
    let mut preparation_error = "当前来源无法转换这份 Responses 请求".to_string();
    for candidate in non_empty_candidates.iter().cloned() {
        let chat_body =
            match crate::app::responses_chat::request_to_chat(request, &candidate.upstream_model) {
                Ok(body) => body,
                Err(error) => {
                    preparation_error = error;
                    continue;
                }
            };
        let normalized =
            match normalize_compatibility_candidate(&candidate, "openai-chat", chat_body) {
                Ok(normalized) => normalized,
                Err(error) => {
                    preparation_error = error;
                    continue;
                }
            };
        let payload = normalized.request.to_string();
        if payload.len() > OUTBOUND_BODY_LIMIT {
            continue;
        }
        prepared_candidates.push((candidate, payload, normalized.attempted));
    }
    if prepared_candidates.is_empty() {
        if preparation_error == crate::session_service::service_routes::IMAGE_NOT_SUPPORTED {
            let _ = write_json_error(
                stream,
                400,
                "himind_image_input_unsupported",
                &preparation_error,
            );
            return Err(GatewayError::Answered);
        }
        return Err(translate_error(stream, &preparation_error));
    }
    let candidate_bindings = prepared_candidates
        .iter()
        .map(|(b, _, _)| b.clone())
        .collect::<Vec<_>>();
    let prepared = prepared_candidates
        .iter()
        .map(|(binding, payload, attempted)| {
            (binding.id.clone(), (payload.clone(), attempted.clone()))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut send = |candidate: &GatewayBinding| -> Result<UpstreamResponse, UpstreamError> {
        let (payload, attempted) = prepared.get(&candidate.id).expect("prepared candidate");
        candidate_attempted = attempted.clone();
        let client = upstream_client(&candidate.base_url)?;
        let opencode_session = opencode_session_for_value(candidate, client_session, request);
        let mut upstream_request = client
            .post(upstream_endpoint_url(
                &candidate.base_url,
                &AIServiceProtocol::OpenaiChat,
                UpstreamEndpoint::ChatCompletions,
            ))
            .header("authorization", format!("Bearer {}", candidate.api_key))
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        if let Some(session) = opencode_session.as_deref() {
            upstream_request = upstream_request.header(OPENCODE_SESSION_HEADER, session);
        }
        send_request(upstream_request.body(payload.clone()))
    };
    let mut response =
        send_with_route_failover(&candidate_bindings, &active_index, &mut |candidate| {
            send_with_transient_retry(candidate, &mut || send(candidate))
        })
        .map_err(|error| write_upstream_failure(stream, &error))?;
    let binding = candidate_bindings
        .get(active_index.get())
        .unwrap_or(binding);
    let display_model = binding_exposed_model(binding).to_string();
    let attempted_normalizations = candidate_attempted;
    let sent_body = &prepared.get(&binding.id).expect("prepared candidate").0;
    let status = response.status();
    if !status.is_success() {
        let upstream_headers = response.headers().clone();
        let raw_error = read_error_body(response);
        let detail = "上游拒绝请求；请凭 request_id 查询安全诊断。";
        let upstream_url = upstream_endpoint_url(
            &binding.base_url,
            &AIServiceProtocol::OpenaiChat,
            UpstreamEndpoint::ChatCompletions,
        );
        log_upstream_failure(binding, &upstream_url, status.as_u16(), &raw_error, "", "");
        if status.as_u16() == 404 {
            write_upstream_not_found_diagnostic(
                stream,
                kind,
                binding,
                &upstream_url,
                status.as_u16(),
                &raw_error,
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        if matches!(status.as_u16(), 400 | 422)
            || (status.as_u16() == 415
                && binding.client == crate::session_service::service_routes::CLIENT_ID)
        {
            let request = if binding.client == crate::session_service::service_routes::CLIENT_ID {
                serde_json::from_str::<Value>(sent_body).unwrap_or_default()
            } else {
                request.clone()
            };
            write_upstream_compatibility_diagnostic(
                stream,
                CompatibilityDiagnosticInput {
                    status,
                    binding,
                    client_protocol: kind,
                    request: &request,
                    upstream_body: &raw_error,
                    upstream_headers: &upstream_headers,
                    attempted_normalizations: attempted_normalizations.clone(),
                },
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        let payload = json!({ "error": { "type": "api_error", "code": "himind_gateway_upstream_rejected", "request_id": current_request_id(), "message": detail } }).to_string();
        let head = format!(
            "{}content-length: {}\r\n\r\n",
            gateway_response_head(status.as_u16(), "application/json", &binding.id),
            payload.len()
        );
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush());
        record_usage(
            binding,
            &display_model,
            streaming,
            status.as_u16(),
            Usage::default(),
            true,
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    if streaming {
        let mut translator =
            crate::app::responses_chat::ResponsesStream::new(display_model.clone());
        let complete = relay_stream(stream, &mut response, &binding.id, "openai-chat", |line| {
            namespace_tools.restore_events(&translator.push_line(line).concat())
        });
        let mut failed = !complete || translator.failed();
        if !failed {
            let tail = namespace_tools.restore_events(&translator.finish().concat());
            let delivered = stream
                .write_all(tail.as_bytes())
                .and_then(|_| stream.flush())
                .is_ok();
            if !delivered {
                request_runtime::abandon_route_outcome();
            }
            failed = !delivered || translator.failed();
        }
        if !failed {
            observe_accepted_conversation_image(binding, sent_body.as_bytes());
        }
        let (input, output) = translator.usage();
        record_usage(
            binding,
            &display_model,
            true,
            if failed { 502 } else { status.as_u16() },
            Usage {
                input,
                output,
                cached: translator.cached_tokens(),
                reasoning: translator.reasoning_tokens(),
            },
            failed || (input == 0 && output == 0),
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    let raw = match read_success_body(response) {
        Ok(raw) => raw,
        Err(failure) => {
            let message = "上游响应读取未完成，已拒绝转发。";
            log_transport_outcome(failure.code(), false);
            let _ = write_json_error(stream, 502, failure.code(), message);
            record_usage(
                binding,
                &display_model,
                false,
                502,
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
    };
    let chat: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    if chat["choices"]
        .as_array()
        .is_some_and(|choices| !choices.is_empty())
    {
        observe_accepted_conversation_image(binding, sent_body.as_bytes());
    }
    let mut translated = crate::app::responses_chat::response_to_responses(&chat, &display_model);
    namespace_tools.restore_response(&mut translated);
    let payload = translated.to_string();
    let head = format!(
        "{}content-length: {}\r\n\r\n",
        gateway_response_head(status.as_u16(), "application/json", &binding.id),
        payload.len()
    );
    let delivered = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(payload.as_bytes()))
        .and_then(|_| stream.flush())
        .is_ok();
    let usage = extract_usage("openai-chat", &chat);
    if !delivered {
        log_transport_outcome("himind_gateway_client_io", true);
    }
    record_usage(
        binding,
        &display_model,
        false,
        if delivered { status.as_u16() } else { 502 },
        usage,
        usage.is_empty(),
        started.elapsed().as_millis() as u64,
    );
    Ok(())
}

/// Chat 入口 → Responses 上游：请求翻译、响应翻译，用量照记。
///
/// OpenCode 等通用客户端只讲 Chat Completions，而上游服务可能只声明
/// `openai-responses`；没有这条路，这些上游在 Chat 入口里就是不可用的。
fn forward_chat_responses_translated(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    retry_candidates: &[GatewayBinding],
    body: &[u8],
    started: Instant,
) -> Result<(), GatewayError> {
    let kind = binding.entry_protocol.as_str();
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return Err(translate_error(stream, "Chat 请求体不是合法 JSON")),
    };
    let streaming = request
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let display_model = binding_exposed_model(binding).to_string();
    let responses_body =
        match crate::app::chat_responses::request_to_responses(&request, &binding.default_model) {
            Ok(body) => body,
            Err(error) => return Err(translate_error(stream, &error)),
        };
    let responses_normalized =
        normalize_compatibility_request(stream, binding, "openai-responses", responses_body)?;
    let attempted_normalizations = responses_normalized.attempted;
    let payload = responses_normalized.request.to_string().into_bytes();
    enforce_outbound_body_limit(stream, payload.len())?;
    let non_empty_candidates = if retry_candidates.is_empty() {
        std::slice::from_ref(binding)
    } else {
        retry_candidates
    };
    let active_index = std::cell::Cell::new(0usize);
    let mut send = |candidate: &GatewayBinding, payload: &[u8]| {
        let client = upstream_client(&candidate.base_url)?;
        let upstream_request = client
            .post(upstream_endpoint_url(
                &candidate.base_url,
                &AIServiceProtocol::OpenaiResponses,
                UpstreamEndpoint::Responses,
            ))
            .header("authorization", format!("Bearer {}", candidate.api_key))
            .header("content-type", "application/json")
            .header("accept-encoding", "identity");
        send_request(
            with_opencode_session(upstream_request, candidate, None, body).body(payload.to_vec()),
        )
    };
    let mut response =
        send_with_route_failover(non_empty_candidates, &active_index, &mut |candidate| {
            send_with_transient_retry(candidate, &mut || send(candidate, &payload))
        })
        .map_err(|error| write_upstream_failure(stream, &error))?;
    let binding = non_empty_candidates
        .get(active_index.get())
        .unwrap_or(binding);
    let final_request_body = Some(payload.clone());
    let status = response.status();
    if !status.is_success() {
        let upstream_headers = response.headers().clone();
        let raw_error = read_error_body(response);
        let detail = "上游拒绝请求；请凭 request_id 查询安全诊断。";
        let upstream_url = upstream_endpoint_url(
            &binding.base_url,
            &AIServiceProtocol::OpenaiResponses,
            UpstreamEndpoint::Responses,
        );
        log_upstream_failure(binding, &upstream_url, status.as_u16(), &raw_error, "", "");
        if status.as_u16() == 404 {
            write_upstream_not_found_diagnostic(
                stream,
                kind,
                binding,
                &upstream_url,
                status.as_u16(),
                &raw_error,
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        if matches!(status.as_u16(), 400 | 422) {
            let request =
                serde_json::from_slice::<Value>(final_request_body.as_deref().unwrap_or(body))
                    .unwrap_or_else(|_| json!({}));
            write_upstream_compatibility_diagnostic(
                stream,
                CompatibilityDiagnosticInput {
                    status,
                    binding,
                    client_protocol: kind,
                    request: &request,
                    upstream_body: &raw_error,
                    upstream_headers: &upstream_headers,
                    attempted_normalizations: attempted_normalizations.clone(),
                },
            )?;
            record_usage(
                binding,
                &display_model,
                streaming,
                status.as_u16(),
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
        let payload = json!({ "error": { "type": "api_error", "code": "himind_gateway_upstream_rejected", "request_id": current_request_id(), "message": detail } }).to_string();
        let head = format!(
            "{}content-length: {}\r\n\r\n",
            gateway_response_head(status.as_u16(), "application/json", &binding.id),
            payload.len()
        );
        let _ = stream
            .write_all(head.as_bytes())
            .and_then(|_| stream.write_all(payload.as_bytes()))
            .and_then(|_| stream.flush());
        record_usage(
            binding,
            &display_model,
            streaming,
            status.as_u16(),
            Usage::default(),
            true,
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    if streaming {
        let mut translator = crate::app::chat_responses::ChatStream::new(display_model.clone());
        let complete = relay_stream(
            stream,
            &mut response,
            &binding.id,
            "openai-responses",
            |line| translator.push_line(line).concat(),
        );
        let mut failed = !complete || translator.failed();
        if !failed {
            let tail = translator.finish().concat();
            let delivered = stream
                .write_all(tail.as_bytes())
                .and_then(|_| stream.flush())
                .is_ok();
            if !delivered {
                request_runtime::abandon_route_outcome();
            }
            failed = !delivered || translator.failed();
        }
        let (input, output) = translator.usage();
        record_usage(
            binding,
            &display_model,
            true,
            if failed { 502 } else { status.as_u16() },
            Usage {
                input,
                output,
                cached: translator.cached_tokens(),
                reasoning: translator.reasoning_tokens(),
            },
            failed || (input == 0 && output == 0),
            started.elapsed().as_millis() as u64,
        );
        return Ok(());
    }

    let raw = match read_success_body(response) {
        Ok(raw) => raw,
        Err(failure) => {
            let message = "上游响应读取未完成，已拒绝转发。";
            log_transport_outcome(failure.code(), false);
            let _ = write_json_error(stream, 502, failure.code(), message);
            record_usage(
                binding,
                &display_model,
                false,
                502,
                Usage::default(),
                true,
                started.elapsed().as_millis() as u64,
            );
            return Ok(());
        }
    };
    let upstream: Value = serde_json::from_slice(&raw).unwrap_or_else(|_| json!({}));
    let usage = extract_usage("openai-responses", &upstream);
    let payload = match crate::app::chat_responses::response_to_chat(&upstream, &display_model) {
        Ok(payload) => payload.to_string(),
        Err(error) => {
            request_runtime::fail_route_outcome();
            let _ = write_json_error(stream, 502, "himind_gateway_translation_failed", &error);
            return Err(GatewayError::Answered);
        }
    };
    let head = format!(
        "{}content-length: {}\r\n\r\n",
        gateway_response_head(status.as_u16(), "application/json", &binding.id),
        payload.len()
    );
    let delivered = stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(payload.as_bytes()))
        .and_then(|_| stream.flush())
        .is_ok();
    if !delivered {
        log_transport_outcome("himind_gateway_client_io", true);
    }
    record_usage(
        binding,
        &display_model,
        false,
        if delivered { status.as_u16() } else { 502 },
        usage,
        usage.is_empty(),
        started.elapsed().as_millis() as u64,
    );
    Ok(())
}

fn translate_error(stream: &mut impl Write, detail: &str) -> GatewayError {
    request_runtime::fail_route_outcome();
    let _ = write_json_error(
        stream,
        400,
        "himind_gateway_translation_failed",
        &format!("{detail}（request_id={}）", current_request_id()),
    );
    GatewayError::Answered
}

/// Candidate-local compatibility normalization. This does not write a client
/// response; a rejected candidate is skipped so another route can be tried.
fn normalize_compatibility_candidate(
    binding: &GatewayBinding,
    protocol: &str,
    mut request: Value,
) -> Result<NormalizedOutbound, String> {
    let protocol = crate::store::ai_services::AIServiceProtocol::parse(protocol)?;
    request["model"] = json!(binding.upstream_model);
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let provider = matrix.resolve_provider(&binding.base_url, &protocol);
    let requested_model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let model_rule = matrix.model_rule(&provider.id, &requested_model);
    let fallback_client = crate::app::ai_compatibility::ClientCapability::default();
    let client = matrix.client(&binding.client).unwrap_or(&fallback_client);
    // Permit this explicit Codex image send to reach an unclassified Chat
    // endpoint. An explicit provider or model restriction still applies.
    let conversation_image = conversation_request_has_image(binding, &request);
    let mut provider = provider.clone();
    if conversation_image
        && provider.user_input_image == crate::app::ai_compatibility::CapabilitySupport::Unknown
    {
        provider.user_input_image = crate::app::ai_compatibility::CapabilitySupport::Supported;
    }
    let normalized = crate::app::ai_compatibility::normalize_provider_request(
        &protocol, request, client, &provider, model_rule,
    )
    .map_err(|error| {
        if conversation_image
            && matches!(
                error.feature,
                crate::app::ai_compatibility::CompatibilityFeature::UserInputImage
            )
        {
            crate::session_service::service_routes::IMAGE_NOT_SUPPORTED.into()
        } else {
            error.message
        }
    })?;
    Ok(NormalizedOutbound {
        attempted: normalized
            .changes
            .iter()
            .map(|change| change.action)
            .collect(),
        request: normalized.request,
    })
}

fn compatibility_normalize_error(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    protocol: &str,
    error: &crate::app::ai_compatibility::CompatibilityNormalizationError,
) -> GatewayError {
    if binding.client == crate::session_service::service_routes::CLIENT_ID
        && matches!(
            error.feature,
            crate::app::ai_compatibility::CompatibilityFeature::UserInputImage
        )
    {
        let _ = write_json_error(
            stream,
            400,
            "himind_image_input_unsupported",
            crate::session_service::service_routes::IMAGE_NOT_SUPPORTED,
        );
        return GatewayError::Answered;
    }
    persistence::event(GatewayEvent::CompatibilityRejected);
    let provider_protocol = crate::store::ai_services::AIServiceProtocol::parse(protocol)
        .unwrap_or(crate::store::ai_services::AIServiceProtocol::OpenaiChat);
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let provider = matrix.resolve_provider(&binding.base_url, &provider_protocol);
    let suggested_action = suggested_action_for_feature(error.feature.as_str());
    let safe_message = format!(
        "请求包含 Provider 无法安全降级的能力（{}）：{} {}（request_id={}）",
        error.feature.as_str(),
        error.message,
        suggested_action,
        current_request_id()
    );
    let diagnostic = crate::app::ai_compatibility::CompatibilityDiagnosticV1 {
        schema_version: crate::app::ai_compatibility::AI_COMPATIBILITY_SCHEMA_VERSION,
        client: binding.client.clone(),
        provider: provider.id.clone(),
        client_protocol: binding.entry_protocol.clone(),
        provider_protocol: provider_protocol.as_str().to_string(),
        unsupported_feature: error.feature.as_str().to_string(),
        upstream_status: 400,
        request_id: None,
        attempted_normalizations: vec![crate::app::ai_compatibility::NormalizationAction::Reject],
        suggested_action: suggested_action.to_string(),
        safe_message: safe_message.clone(),
        // 这一条是本地拒绝，没有上游响应；把拒绝理由放进 request_detail，
        // 两个字段都保持非空，前端不必区分"缺字段"和"没有内容"。
        upstream_detail: "local_reject=no_upstream_response".to_string(),
        request_detail: format!("feature={}", error.feature.as_str()),
    };
    let payload = if binding.entry_protocol == "anthropic" {
        json!({
            "type": "error",
            "error": {
                "type": "invalid_request_error",
                "code": "himind_gateway_compatibility_rejected",
                "request_id": current_request_id(),
                "message": safe_message,
                "diagnostic": diagnostic
            }
        })
    } else {
        json!({
            "error": {
                "type": "invalid_request_error",
                "code": "himind_gateway_compatibility_rejected",
                "request_id": current_request_id(),
                "message": safe_message,
                "diagnostic": diagnostic
            }
        })
    }
    .to_string();
    let _ = write_buffered_head(
        stream,
        400,
        "application/json; charset=utf-8",
        &binding.id,
        payload.len(),
    )
    .and_then(|_| stream.write_all(payload.as_bytes()))
    .and_then(|_| stream.flush());
    GatewayError::Answered
}

/// 兼容矩阵规格化。除了改写后的请求，也把本次做过的动作一并交回：
/// 上游随后返回 400 时，诊断里要写清"已经试着降级过什么"，否则用户会把
/// 早已被降级的字段（比如工具结果图片）当成真正的诱因。
fn normalize_compatibility_request(
    stream: &mut impl Write,
    binding: &GatewayBinding,
    protocol: &str,
    request: Value,
) -> Result<NormalizedOutbound, GatewayError> {
    let protocol = match crate::store::ai_services::AIServiceProtocol::parse(protocol) {
        Ok(protocol) => protocol,
        Err(error) => return Err(translate_error(stream, &error)),
    };
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let provider = matrix.resolve_provider(&binding.base_url, &protocol);
    let requested_model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let model_rule = matrix.model_rule(&provider.id, &requested_model);
    let fallback_client = crate::app::ai_compatibility::ClientCapability::default();
    let client = matrix.client(&binding.client).unwrap_or(&fallback_client);
    let normalized = crate::app::ai_compatibility::normalize_provider_request(
        &protocol, request, client, provider, model_rule,
    )
    .map_err(|error| compatibility_normalize_error(stream, binding, protocol.as_str(), &error))?;
    for _change in &normalized.changes {
        persistence::event(GatewayEvent::CompatibilityNormalized);
    }
    let attempted = normalized
        .changes
        .iter()
        .map(|change| change.action)
        .collect::<Vec<_>>();
    Ok(NormalizedOutbound {
        request: normalized.request,
        attempted,
    })
}

/// 规格化后的出站请求，连同已执行的兼容动作。
struct NormalizedOutbound {
    request: Value,
    attempted: Vec<crate::app::ai_compatibility::NormalizationAction>,
}

/// 诊断要写清的三件事凑在一起：上游回了什么、发出去的请求长什么样、
/// 兼容层已经改过什么。参数因此收进一个结构体，避免继续加字段就改签名。
struct CompatibilityDiagnosticInput<'a> {
    status: reqwest::StatusCode,
    binding: &'a GatewayBinding,
    client_protocol: &'a str,
    request: &'a Value,
    upstream_body: &'a [u8],
    upstream_headers: &'a reqwest::header::HeaderMap,
    attempted_normalizations: Vec<crate::app::ai_compatibility::NormalizationAction>,
}

fn write_upstream_compatibility_diagnostic(
    stream: &mut impl Write,
    input: CompatibilityDiagnosticInput<'_>,
) -> Result<(), GatewayError> {
    let CompatibilityDiagnosticInput {
        status,
        binding,
        client_protocol,
        request,
        upstream_body,
        upstream_headers,
        attempted_normalizations,
    } = input;
    if conversation_request_has_image(binding, request)
        && serde_json::from_slice::<Value>(upstream_body).is_ok_and(|error| {
            crate::session_service::runtime::codex_images::definite_rejection(
                Some(status.as_u16()),
                &error,
            )
        })
    {
        persistence::observation_success(
            &binding.exposed_model,
            &binding.protocol,
            "user_image_unsupported",
        );
        return write_json_error(
            stream,
            status.as_u16(),
            "himind_image_input_unsupported",
            crate::session_service::service_routes::IMAGE_NOT_SUPPORTED,
        )
        .map_err(|_| GatewayError::Answered);
    }
    let upstream_text = String::from_utf8_lossy(upstream_body);
    let gateway_request_id = current_request_id();
    let request_id = Some(gateway_request_id.clone());
    let _ = upstream_headers;
    let provider_protocol = crate::store::ai_services::AIServiceProtocol::parse(&binding.protocol)
        .unwrap_or(crate::store::ai_services::AIServiceProtocol::OpenaiChat);
    let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
    let provider = matrix.resolve_provider(&binding.base_url, &provider_protocol);
    let unsupported_feature = infer_unsupported_feature_with_normalizations(
        request,
        &upstream_text,
        &attempted_normalizations,
    );
    let suggested_action = suggested_action_for_feature(&unsupported_feature);
    // 上游 400 往往是泛化文案（"invalid request"），单看它定位不到字段。
    // 因此把两侧的画像一起记下来：请求侧的字段/块类型清单与已执行的降级动作，
    // 上游侧的错误骨架与原文摘要（凭据已脱敏）。两者都只记结构，不记用户内容。
    let request_profile = describe_request_structure(request);
    let attempted_profile = describe_attempted_normalizations(&attempted_normalizations);
    let upstream_profile = summarize_upstream_error(&upstream_text);
    let safe_message = format!(
        "{} 的请求与 Provider {} 不兼容（{}）。{} [诊断：client_request=[{}]；{}；已降级={}；request_id={}；gateway_request_id={}]",
        binding.client,
        provider.id,
        unsupported_feature,
        suggested_action,
        request_profile,
        upstream_profile,
        attempted_profile,
        request_id.as_deref().unwrap_or("none"),
        gateway_request_id,
    );
    let diagnostic = crate::app::ai_compatibility::CompatibilityDiagnosticV1 {
        schema_version: crate::app::ai_compatibility::AI_COMPATIBILITY_SCHEMA_VERSION,
        client: binding.client.clone(),
        provider: provider.id.clone(),
        client_protocol: client_protocol.to_string(),
        provider_protocol: provider_protocol.as_str().to_string(),
        unsupported_feature: unsupported_feature.clone(),
        upstream_status: status.as_u16(),
        request_id: request_id.clone(),
        attempted_normalizations: attempted_normalizations.clone(),
        suggested_action: suggested_action.to_string(),
        safe_message: safe_message.clone(),
        upstream_detail: upstream_profile.clone(),
        request_detail: request_profile.clone(),
    };
    persistence::event(GatewayEvent::CompatibilityDiagnostic {
        status: status.as_u16(),
    });
    persistence::event(GatewayEvent::CompatibilityDetail);
    let payload = if client_protocol == "anthropic" {
        json!({
            "type": "error",
            "error": {
                "type": "invalid_request_error",
                "code": "himind_gateway_compatibility_rejected",
                "request_id": current_request_id(),
                "message": safe_message,
                "diagnostic": diagnostic
            }
        })
    } else {
        json!({
            "error": {
                "type": "invalid_request_error",
                "code": "himind_gateway_compatibility_rejected",
                "request_id": current_request_id(),
                "message": safe_message,
                "diagnostic": diagnostic
            }
        })
    }
    .to_string();
    write_buffered_head(
        stream,
        status.as_u16(),
        "application/json; charset=utf-8",
        &binding.id,
        payload.len(),
    )
    .map_err(|_| GatewayError::Answered)?;
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|_| GatewayError::Answered)
}

/// 请求结构画像：只列字段名与内容块类型，不含任何用户文本。
///
/// 上游的 400 常常只说 "invalid request"，不从请求侧做一次结构清点，
/// 事后就无从判断是哪个字段撞上了兼容边界。这里的输出是稳定的单行文本，
/// 直接进事件日志与诊断文案，所以必须保证不携带凭据与正文。
fn describe_request_structure(request: &Value) -> String {
    let Some(object) = request.as_object() else {
        return format!("not-an-object kind={}", json_kind(request));
    };
    let mut parts = Vec::new();
    // 空内容块是真实的 400 诱因，必须一眼可见；否则光看块类型清单会以为
    // "text 块存在"就一切正常。
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        let empty_blocks = messages
            .iter()
            .filter_map(|message| message.get("content").and_then(Value::as_array))
            .flatten()
            .filter(|block| {
                block.get("type").and_then(Value::as_str) == Some("text")
                    && block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_none_or(str::is_empty)
            })
            .count();
        let empty_messages = messages
            .iter()
            .filter(|message| match message.get("content") {
                Some(Value::Array(blocks)) => blocks.is_empty(),
                Some(Value::String(text)) => text.is_empty(),
                _ => false,
            })
            .count();
        if empty_blocks > 0 || empty_messages > 0 {
            parts.push(format!(
                "empty_content={{blocks:{empty_blocks},messages:{empty_messages}}}"
            ));
        }
    }
    let mut keys = object.keys().map(String::as_str).collect::<Vec<_>>();
    keys.sort_unstable();
    for key in keys {
        let value = &object[key];
        let entry = match key {
            // 消息/输入是请求的主体，值得展开到内容块类型这一层。
            "messages" | "input" => {
                let Some(items) = value.as_array() else {
                    parts.push(format!("{key}={}", json_kind(value)));
                    continue;
                };
                let roles = items
                    .iter()
                    .filter_map(|item| item.get("role").and_then(Value::as_str))
                    .fold(BTreeMap::<&str, usize>::new(), |mut acc, role| {
                        *acc.entry(role).or_default() += 1;
                        acc
                    });
                let role_text = roles
                    .iter()
                    .map(|(role, count)| format!("{role}:{count}"))
                    .collect::<Vec<_>>()
                    .join("/");
                let mut blocks = Vec::new();
                collect_content_block_types(items, &mut blocks);
                format!(
                    "{key}=[{} roles={}] blocks={{{}}}",
                    items.len(),
                    if role_text.is_empty() {
                        "-".to_string()
                    } else {
                        role_text
                    },
                    blocks.join(",")
                )
            }
            "tools" => {
                let Some(tools) = value.as_array() else {
                    parts.push(format!("{key}={}", json_kind(value)));
                    continue;
                };
                let mut types = tools
                    .iter()
                    .map(|tool| {
                        tool.get("type")
                            .and_then(Value::as_str)
                            .or_else(|| {
                                // Anthropic 的 tool 定义不带 type 键，只有自定义工具。
                                tool.get("name").and_then(Value::as_str).map(|_| "custom")
                            })
                            .unwrap_or("?")
                            .to_string()
                    })
                    .collect::<Vec<_>>();
                types.sort_unstable();
                types.dedup();
                format!("{key}=[{} types={}]", tools.len(), types.join(","))
            }
            // 采样与开关类标量：值本身有价值（比如 thinking 的 type），也不敏感。
            "temperature" | "top_p" | "top_k" | "max_tokens" | "stream" => {
                format!("{key}={}", short_scalar(value))
            }
            "max_output_tokens" | "store" | "previous_response_id" | "truncation" => {
                format!("{key}={}", short_scalar(value))
            }
            "tool_choice" => format!("{key}={}", describe_tool_choice(value)),
            "system" => {
                // Claude Code 的 system 是带 cache_control 的文本块数组，
                // 版本差异正好集中在这里，值本身不能记，结构要记。
                let Some(blocks) = value.as_array() else {
                    parts.push(format!("{key}={}", json_kind(value)));
                    continue;
                };
                let mut kinds = Vec::new();
                let mut cached = 0usize;
                for block in blocks {
                    push_block_type(block.get("type"), &mut kinds);
                    if block.get("cache_control").is_some() {
                        cached += 1;
                    }
                }
                format!(
                    "{key}=[{} types={} cache_control={cached}]",
                    blocks.len(),
                    kinds.join(",")
                )
            }
            "thinking" => format!(
                "{key}={}",
                value
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or(json_kind(value))
            ),
            "output_config" => {
                let effort = value.get("effort").and_then(Value::as_str).unwrap_or("-");
                format!("{key}=effort:{effort}")
            }
            // 其余对象/数组只报形状与大小，正文与键名列表都不展开。
            _ => match value {
                Value::Array(items) => format!("{key}=[{}({})]", items.len(), json_kind(value)),
                Value::Object(fields) => {
                    format!("{key}={{{}({})}}", fields.len(), json_kind(value))
                }
                _ => format!("{key}={}", short_scalar(value)),
            },
        };
        parts.push(entry);
    }
    parts.join(" ")
}

/// 递归收集消息里的内容块类型，按出现顺序去重。
fn collect_content_block_types(items: &[Value], out: &mut Vec<String>) {
    for item in items {
        push_block_type(item.get("type"), out);
        let Some(content) = item.get("content") else {
            continue;
        };
        match content {
            Value::Array(blocks) => {
                for block in blocks {
                    push_block_type(block.get("type"), out);
                    // tool_result 的 content 里还套着一层块类型。
                    if let Some(Value::Array(nested)) = block.get("content") {
                        collect_content_block_types(nested, out);
                    }
                }
            }
            // 纯字符串内容没有 type 键，但语义上就是 text 块。
            Value::String(_) => push_block_type(Some(&Value::from("text")), out),
            _ => {}
        }
    }
}

fn push_block_type(kind: Option<&Value>, out: &mut Vec<String>) {
    let Some(kind) = kind.and_then(Value::as_str) else {
        return;
    };
    if !out.iter().any(|seen| seen == kind) {
        out.push(kind.to_string());
    }
}

/// 已执行的兼容动作：只写动作名与次数。用于回答"这个字段还可能是原因吗"。
fn describe_attempted_normalizations(
    attempted: &[crate::app::ai_compatibility::NormalizationAction],
) -> String {
    if attempted.is_empty() {
        return "none".to_string();
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for action in attempted {
        let label = match action {
            crate::app::ai_compatibility::NormalizationAction::Native => "native",
            crate::app::ai_compatibility::NormalizationAction::Translate => "translate",
            crate::app::ai_compatibility::NormalizationAction::Degrade => "degrade",
            crate::app::ai_compatibility::NormalizationAction::Reject => "reject",
        };
        *counts.entry(label.to_string()).or_default() += 1;
    }
    counts
        .iter()
        .map(|(label, count)| format!("{label}x{count}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn describe_tool_choice(value: &Value) -> String {
    match value {
        Value::String(mode) => mode.to_string(),
        Value::Object(fields) => {
            let kind = fields
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("object");
            let name = fields
                .get("name")
                .and_then(Value::as_str)
                .map(|name| format!(":{name}"))
                .unwrap_or_default();
            format!("{kind}{name}")
        }
        other => json_kind(other).to_string(),
    }
}

fn short_scalar(value: &Value) -> String {
    match value {
        Value::String(text) if text.len() <= 32 => text.clone(),
        Value::String(text) => format!("<str:{}>", text.chars().count()),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 上游错误画像：错误类型/错误码/错误字段 + 原文骨架。
///
/// 上游的 400 原文是定位这类问题的唯一一手证据，但直接整段落进日志既可能带
/// 凭据，也可能很长。这里只保留"骨架"：URL 收敛成 `<url>`，标点与数字去掉、
/// 连续空白压成一个空格，再按字符（不是字节）截断，避免切坏 UTF-8。
const UPSTREAM_ERROR_EXCERPT_CHARS: usize = 600;

fn summarize_upstream_error(upstream_text: &str) -> String {
    format!("upstream_body_withheld bytes={}", upstream_text.len())
}

/// 把上游错误体压成可安全落盘的骨架：URL 去掉，连续标点/数字折叠，限长。
fn upstream_skeleton(text: &str, limit: usize) -> String {
    let redacted = crate::approval::manager::redact_message(text);
    let mut skeleton = String::with_capacity(redacted.len().min(limit * 2));
    let mut last_was_space = true;
    for character in redacted.chars() {
        let normalized = if character.is_whitespace() || is_skeleton_noise(character) {
            ' '
        } else {
            character
        };
        if normalized == ' ' {
            if !last_was_space {
                skeleton.push(' ');
            }
            last_was_space = true;
            continue;
        }
        last_was_space = false;
        skeleton.push(normalized);
        if skeleton.chars().count() >= limit {
            skeleton.push('…');
            break;
        }
    }
    skeleton.trim().to_string()
}

/// 骨架里要抹掉的字符：标点、数字、URL 分隔符。留下的是"这个词出现了"的信息，
/// 足以判断上游在抱怨哪个字段，又不至于把整段错误原文抄进日志。
fn is_skeleton_noise(character: char) -> bool {
    character.is_ascii_punctuation() || character.is_numeric()
}

fn excerpt(text: &str, limit: usize) -> String {
    // 上游有时把整个请求头或凭据抄进错误 message，摘要必须先过脱敏再截断。
    let redacted = crate::approval::manager::redact_message(text);
    let trimmed = redacted.trim();
    let mut out = String::new();
    for character in trimmed.chars().take(limit) {
        out.push(if character.is_control() {
            ' '
        } else {
            character
        });
    }
    if trimmed.chars().count() > limit {
        out.push('…');
    }
    out
}

/// 判断上游 400 对应哪个能力缺口，并在证据不足时如实说明。
///
/// 先按请求内容与上游文案定位；都定不到时，把刚才已经做过的降级动作一并带出，
/// 因为"图片已被降级"和"图片可能就是原因"是互斥的两种结论——旧实现会把早已
/// 降级掉的字段又列进排查方向，等于把人往死路上引。
fn infer_unsupported_feature_with_normalizations(
    request: &Value,
    upstream_text: &str,
    attempted: &[crate::app::ai_compatibility::NormalizationAction],
) -> String {
    let feature = infer_unsupported_feature(request, upstream_text);
    if feature != "request_format" || attempted.is_empty() {
        return feature;
    }
    // 泛化 400 + 已有降级：明确标成"仍未定位"，避免与具体能力混淆。
    "request_format（已降级字段已排除）".to_string()
}

fn infer_unsupported_feature(request: &Value, upstream_text: &str) -> String {
    let detail = upstream_text.to_ascii_lowercase();
    let request_text = request.to_string().to_ascii_lowercase();
    // 空内容块的报错文案里常常顺带提到 content/type 字样，先按请求自身的
    // 结构判断，避免被下游文案里偶然出现的 "tool_choice" 带偏。
    if request_has_empty_content(request) && detail.contains("content") {
        return "empty_content".to_string();
    }
    for (needles, feature) in [
        (&["tool_choice"][..], "tool_choice"),
        (&["temperature"][..], "sampling_temperature"),
        (&["top_p", "top-p"][..], "sampling_top_p"),
        (
            &["max_output_tokens", "max_tokens"][..],
            "max_output_tokens",
        ),
        (&["namespace"][..], "namespace_tools"),
        (&["web_search", "web search"][..], "web_search_tool"),
        (
            &["function_call", "tool history", "tool_history"][..],
            "function_call_history",
        ),
    ] {
        if needles.iter().any(|needle| detail.contains(needle)) {
            return feature.to_string();
        }
    }
    if detail.contains("image") || detail.contains("vision") {
        if contains_tool_result_media(request, "image")
            || (detail.contains("tool") && request_text.contains("function_call_output"))
        {
            return "tool_result_image".to_string();
        }
        return "user_input_image".to_string();
    }
    if detail.contains("file") || detail.contains("pdf") || detail.contains("document") {
        return "tool_result_file".to_string();
    }
    if detail.contains("model") {
        return "model".to_string();
    }
    if detail.contains("tool") {
        return "tool_protocol".to_string();
    }
    "request_format".to_string()
}

/// 请求里是否还有空 text 块或空消息——上游会因此回泛化 400。
fn request_has_empty_content(request: &Value) -> bool {
    let Some(messages) = request.get("messages").and_then(Value::as_array) else {
        return false;
    };
    messages.iter().any(|message| match message.get("content") {
        Some(Value::Array(blocks)) => {
            blocks.is_empty()
                || blocks.iter().any(|block| {
                    block.get("type").and_then(Value::as_str) == Some("text")
                        && block
                            .get("text")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                })
        }
        Some(Value::String(text)) => text.is_empty(),
        _ => false,
    })
}

fn contains_tool_result_media(value: &Value, media_type: &str) -> bool {
    match value {
        Value::Object(object) => {
            if object.get("type").and_then(Value::as_str) == Some("tool_result") {
                if let Some(content) = object.get("content").and_then(Value::as_array) {
                    if content
                        .iter()
                        .any(|part| part.get("type").and_then(Value::as_str) == Some(media_type))
                    {
                        return true;
                    }
                }
            }
            object
                .values()
                .any(|child| contains_tool_result_media(child, media_type))
        }
        Value::Array(items) => items
            .iter()
            .any(|child| contains_tool_result_media(child, media_type)),
        _ => false,
    }
}

fn suggested_action_for_feature(feature: &str) -> &'static str {
    match feature {
        "tool_result_image" | "tool_result_file" => {
            "请使用本机网关并把工具结果媒体降级为文本占位，或换用支持富媒体工具结果的 Provider。"
        }
        "user_input_image" => "该 Provider 不支持用户图片；请换用视觉模型或移除图片后重试。",
        "tool_choice" => "请关闭强制工具选择或改用支持 tool_choice 的 Provider。",
        "sampling_temperature" | "sampling_top_p" => {
            "请移除 temperature/top_p 后重试，或在兼容矩阵中显式覆盖该 Provider 能力。"
        }
        "max_output_tokens" => "请降低 max_output_tokens/max_tokens 并确认模型输出上限。",
        "namespace_tools" | "web_search_tool" | "function_call_history" => {
            "请走本机网关并把扩展工具或工具历史降级后重试。"
        }
        "model" => "请从 /v1/models 中选择已登记的模型，不要在 Provider 间直接套用模型名。",
        "tool_protocol" => "请检查 tools/tool_choice/工具结果格式，或切换到兼容 Provider。",
        "empty_content" => {
            "请求里存在空内容块或空消息（Claude Code 在工具结果为空时会这样发）。本机网关会自动摘除后重试；仍失败请反馈参考编号。"
        }
        // 上游只回了泛化 400，网关据此猜不出具体字段。此时不要给出"逐项移除"的
        // 假指令：诊断里已经带了请求字段清单与错误原文摘要，让用户按那份证据定位。
        _ => {
            "上游只返回了泛化的 400，已记录请求字段清单与错误原文摘要；请按诊断明细定位具体字段，仍无法判断时反馈参考编号。"
        }
    }
}

fn upstream_request_id(headers: &reqwest::header::HeaderMap, body: &str) -> Option<String> {
    for name in [
        "x-request-id",
        "request-id",
        "x-requestid",
        "x-amzn-requestid",
        "x-volc-request-id",
    ] {
        if let Some(value) = headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .and_then(sanitize_request_id)
        {
            return Some(value);
        }
    }
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(found) = find_json_request_id(&value) {
            return Some(found);
        }
    }
    let lower = body.to_ascii_lowercase();
    let marker = "request id:";
    if let Some(position) = lower.find(marker) {
        let tail = &body[position + marker.len()..];
        if let Some(token) = tail.split_whitespace().next().and_then(sanitize_request_id) {
            return Some(token);
        }
    }
    None
}

fn find_json_request_id(value: &Value) -> Option<String> {
    match value {
        Value::Object(object) => {
            for key in [
                "request_id",
                "requestId",
                "requestID",
                "request-id",
                "trace_id",
            ] {
                if let Some(found) = object
                    .get(key)
                    .and_then(Value::as_str)
                    .and_then(sanitize_request_id)
                {
                    return Some(found);
                }
            }
            object.values().find_map(find_json_request_id)
        }
        Value::Array(items) => items.iter().find_map(find_json_request_id),
        _ => None,
    }
}

fn sanitize_request_id(raw: &str) -> Option<String> {
    let token = raw
        .trim()
        .trim_matches(|character: char| {
            matches!(character, '"' | '\'' | ',' | '}' | ']' | ':' | ';' | '.')
        })
        .trim();
    if !(8..=160).contains(&token.len()) {
        return None;
    }
    if token.chars().all(|character| {
        character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':')
    }) {
        Some(token.to_string())
    } else {
        None
    }
}
fn media_normalize_error(stream: &mut impl Write, detail: &str) -> GatewayError {
    let _ = write_json_error(
        stream,
        400,
        "himind_gateway_media_normalize_failed",
        &format!(
            "媒体请求规格化失败：{detail}（request_id={}）",
            current_request_id()
        ),
    );
    GatewayError::Answered
}

fn enforce_outbound_body_limit(stream: &mut impl Write, actual: usize) -> Result<(), GatewayError> {
    if actual <= OUTBOUND_BODY_LIMIT {
        return Ok(());
    }
    let message = format!(
        "媒体外置后请求体仍为 {:.1} MiB，超过本机网关 {} MiB 出站预算。请新建会话或减少历史工具输出后重试。",
        actual as f64 / (1024.0 * 1024.0),
        OUTBOUND_BODY_LIMIT / (1024 * 1024),
    );
    let _ = write_json_error(
        stream,
        413,
        "himind_gateway_request_budget_exceeded",
        &message,
    );
    Err(GatewayError::Answered)
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        417 => "Expectation Failed",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "OK",
    }
}

fn gateway_response_head(status: u16, content_type: &str, binding_id: &str) -> String {
    request_runtime::trace_result(status);
    format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncache-control: no-store\r\nconnection: close\r\nx-himind-gateway: {binding_id}\r\n",
        reason = reason_phrase(status),
    )
}

fn write_stream_head(
    stream: &mut impl Write,
    status: u16,
    content_type: &str,
    binding_id: &str,
) -> std::io::Result<()> {
    let head = format!(
        "{}\r\n",
        gateway_response_head(status, content_type, binding_id)
    );
    stream.write_all(head.as_bytes())
}

fn write_buffered_head(
    stream: &mut impl Write,
    status: u16,
    content_type: &str,
    binding_id: &str,
    length: usize,
) -> std::io::Result<()> {
    let head = format!(
        "{}content-length: {length}\r\n\r\n",
        gateway_response_head(status, content_type, binding_id)
    );
    stream.write_all(head.as_bytes())
}

/// 只转发与推理相关的请求头：本机令牌、长度、连接管理都不透传。
fn is_forwarded_request_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "accept"
            | "anthropic-version"
            | "anthropic-beta"
            | "openai-beta"
            | "user-agent"
            | "x-stainless-arch"
    )
}

fn read_error_body(response: impl Read) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut reader = response.take(ERROR_BODY_LIMIT as u64 + 1);
    let _ = reader.read_to_end(&mut raw);
    if raw.len() > ERROR_BODY_LIMIT {
        raw.truncate(ERROR_BODY_LIMIT);
    }
    raw
}

/// 非流式成功响应也必须有上界；超过时返回实际读到的字节数，由调用方回 502，
/// 而不是悄悄截断成一个非法 JSON。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyFailure {
    TooLarge,
    Timeout,
    Truncated,
    Io,
}
impl BodyFailure {
    fn code(self) -> &'static str {
        match self {
            Self::TooLarge => "himind_gateway_response_too_large",
            Self::Timeout => "himind_gateway_upstream_timeout",
            Self::Truncated => "himind_gateway_response_truncated",
            Self::Io => "himind_gateway_upstream_io",
        }
    }
}
fn classify_read_error(error: &std::io::Error) -> BodyFailure {
    // reqwest wraps hyper errors in io::ErrorKind::Other. Inspect the private
    // chain only for classification; never publish or log its text/URL.
    let text = format!("{error:?}").to_ascii_lowercase();
    if matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    ) || text.contains("timeout")
        || text.contains("timedout")
    {
        BodyFailure::Timeout
    } else if error.kind() == std::io::ErrorKind::UnexpectedEof
        || text.contains("incomplete")
        || text.contains("unexpected eof")
        || text.contains("body length")
    {
        BodyFailure::Truncated
    } else {
        BodyFailure::Io
    }
}
fn read_success_body(response: impl Read) -> Result<Vec<u8>, BodyFailure> {
    let mut raw = Vec::new();
    response
        .take(RESPONSE_BODY_LIMIT as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|error| classify_read_error(&error))?;
    if raw.len() > RESPONSE_BODY_LIMIT {
        return Err(BodyFailure::TooLarge);
    }
    // A clean EOF is not proof of a complete JSON response.
    let value = serde_json::from_slice::<Value>(&raw).map_err(|_| BodyFailure::Truncated)?;
    // OpenAI Responses payloads legitimately carry a top-level `"error": null`
    // on success (DeepSeek and several relays do). Only a non-null error object
    // means the buffered body is unusable.
    if value.get("error").is_some_and(|error| !error.is_null()) {
        return Err(BodyFailure::Truncated);
    }
    request_runtime::trace_buffered_complete();
    Ok(raw)
}

fn write_upstream_failure(stream: &mut impl Write, error: &UpstreamError) -> GatewayError {
    if matches!(error, UpstreamError::ServiceBusy(_)) {
        let _ = write_json_error(
            stream,
            503,
            "himind_gateway_service_busy",
            "路由暂不可用，请稍后重试。",
        );
        return GatewayError::Answered;
    }
    if matches!(error, UpstreamError::CircuitUnavailable) {
        let _ = write_json_error(
            stream,
            503,
            "himind_gateway_routes_unavailable",
            "路由暂不可用，请稍后重试。",
        );
        return GatewayError::Answered;
    }
    persistence::event(GatewayEvent::UpstreamRequestFailed);
    let _ = write_json_error(
        stream,
        502,
        "himind_gateway_upstream_failed",
        "上游请求失败；请凭 request_id 查询安全诊断。",
    );
    GatewayError::Answered
}

fn log_upstream_failure(
    _binding: &GatewayBinding,
    _upstream_url: &str,
    status: u16,
    raw: &[u8],
    _request_summary: &str,
    _request_profile: &str,
) {
    persistence::event(GatewayEvent::UpstreamRejected {
        status,
        bytes: raw.len(),
    });
}

/// 上游 404 的可读错误体。不能把上游原文直接丢给客户端：
/// Claude Desktop 会把 404 统一解释成“模型不可用”，真实原因被吞掉。
fn upstream_not_found_payload(
    client_protocol: &str,
    upstream_url: &str,
    upstream_status: u16,
    raw: &[u8],
) -> String {
    let detail = summarize_upstream_error(&String::from_utf8_lossy(raw));
    let message = format!(
        "上游返回 {upstream_status}（端点或模型未找到）：{upstream_url}。请检查服务 Base URL、接口类型与上游模型名是否匹配；Anthropic 地址不要包含 /v1/messages，OpenAI 兼容地址应保留 /v1 或厂商版本前缀。上游响应：{detail}"
    );
    if client_protocol == "anthropic" {
        json!({
            "type": "error",
            "error": {
                "type": "api_error",
                "code": "himind_gateway_upstream_not_found",
                "request_id": current_request_id(),
                "message": message,
                "upstream_url": upstream_url,
                "upstream_status": upstream_status,
            }
        })
    } else {
        json!({
            "error": {
                "type": "api_error",
                "code": "himind_gateway_upstream_not_found",
                "request_id": current_request_id(),
                "message": message,
                "upstream_url": upstream_url,
                "upstream_status": upstream_status,
            }
        })
    }
    .to_string()
}

fn write_upstream_not_found_diagnostic(
    stream: &mut impl Write,
    client_protocol: &str,
    binding: &GatewayBinding,
    upstream_url: &str,
    upstream_status: u16,
    raw: &[u8],
) -> Result<(), GatewayError> {
    if binding.client == crate::session_service::service_routes::CLIENT_ID && upstream_status == 404
    {
        return write_json_error(
            stream,
            404,
            "himind_conversation_service_not_found",
            crate::session_service::service_routes::UPSTREAM_NOT_FOUND,
        )
        .map_err(|_| GatewayError::Answered);
    }
    let payload = upstream_not_found_payload(client_protocol, upstream_url, upstream_status, raw);
    write_buffered_head(
        stream,
        502,
        "application/json; charset=utf-8",
        &binding.id,
        payload.len(),
    )
    .map_err(|_| GatewayError::Answered)?;
    stream
        .write_all(payload.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|_| GatewayError::Answered)
}

/// No retry is permitted once an upstream 200 body is being consumed. A clean
/// socket EOF without a protocol terminal marker is still an interrupted stream.
fn relay_stream<F: FnMut(&str) -> String>(
    stream: &mut impl Write,
    response: &mut impl Read,
    binding_id: &str,
    protocol: &str,
    mut translate: F,
) -> bool {
    let mut pending = Vec::<u8>::new();
    let mut event = Vec::<String>::new();
    let mut event_bytes = 0usize;
    let mut chunk = [0u8; 8192];
    let mut written = false;
    let mut terminal = false;
    let mut chat_finish_seen = false;
    let mut total = 0usize;
    let failure = loop {
        let count = match response.read(&mut chunk) {
            Ok(0) => {
                if terminal && pending.is_empty() && event.is_empty() {
                    return true;
                }
                if protocol == "openai-chat"
                    && chat_finish_seen
                    && pending.is_empty()
                    && event.is_empty()
                {
                    return true;
                }
                break BodyFailure::Truncated;
            }
            Ok(count) => count,
            Err(error) => break classify_read_error(&error),
        };
        total = total.saturating_add(count);
        if total > RESPONSE_BODY_LIMIT {
            break BodyFailure::TooLarge;
        }
        pending.extend_from_slice(&chunk[..count]);
        if pending.len() > SSE_LINE_LIMIT && !pending.contains(&b'\n') {
            break BodyFailure::TooLarge;
        }
        let mut protocol_error = false;
        let mut line_too_large = false;
        while let Some(position) = pending.iter().position(|byte| *byte == b'\n') {
            if position > SSE_LINE_LIMIT {
                line_too_large = true;
                protocol_error = true;
                break;
            }
            let line = match std::str::from_utf8(&pending[..position]) {
                Ok(line) => line.trim_end_matches('\r').to_string(),
                Err(_) => {
                    protocol_error = true;
                    break;
                }
            };
            pending.drain(..=position);
            event_bytes = event_bytes.saturating_add(position + 1);
            if event_bytes > SSE_LINE_LIMIT {
                line_too_large = true;
                protocol_error = true;
                break;
            }
            if !line.is_empty() {
                event.push(line);
                continue;
            }
            // A blank line dispatches ONE SSE event. Never expose a field before
            // all data fields have been joined and the event has been classified.
            let mut data_fields = Vec::new();
            let mut event_kind = "";
            for field in &event {
                let (name, value) = field.split_once(':').unwrap_or((field, ""));
                let value = value.strip_prefix(' ').unwrap_or(value);
                match name {
                    "data" => data_fields.push(value),
                    "event" => event_kind = value,
                    _ => {}
                }
            }
            let data = data_fields.join("\n");
            if !data_fields.is_empty() {
                let data = data.trim();
                if data == "[DONE]" {
                    terminal = protocol == "openai-chat";
                } else if let Ok(value) = serde_json::from_str::<Value>(data) {
                    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
                    if value.get("error").is_some()
                        || matches!(kind, "error" | "response.failed" | "response.incomplete")
                    {
                        protocol_error = true;
                        break;
                    }
                    terminal |= matches!(
                        (protocol, kind),
                        ("openai-responses", "response.completed") | ("anthropic", "message_stop")
                    );
                    if protocol == "openai-chat" {
                        chat_finish_seen |= value
                            .get("choices")
                            .and_then(Value::as_array)
                            .is_some_and(|choices| {
                                choices.iter().any(|choice| {
                                    choice
                                        .get("finish_reason")
                                        .is_some_and(|reason| !reason.is_null())
                                })
                            });
                    }
                } else {
                    // Provider protocols carry JSON (or [DONE]); unclassifiable
                    // data must fail closed, not become a raw-body escape hatch.
                    protocol_error = true;
                    break;
                }
            }
            if matches!(
                event_kind,
                "error" | "response.failed" | "response.incomplete"
            ) {
                protocol_error = true;
                break;
            }
            // Delay headers until a complete, classified event. Canonicalize JSON
            // to one data field for the existing line-oriented protocol adapters;
            // its decoded payload (including embedded newlines) is unchanged.
            let canonical = serde_json::from_str::<Value>(&data).ok();
            if let Some(value) = canonical.as_ref() {
                request_runtime::trace_content(protocol, event_kind, value);
            }
            let mut output = String::new();
            if let Some(value) = canonical {
                for field in &event {
                    if field.split(':').next() != Some("data") {
                        output.push_str(&translate(field));
                    }
                }
                output.push_str(&translate(&format!("data: {value}")));
            } else {
                for field in &event {
                    output.push_str(&translate(field));
                }
            }
            output.push_str(&translate(""));
            event.clear();
            event_bytes = 0;
            // No raw fields from a rejected or unfinished event reach this point.
            if !written {
                if write_stream_head(stream, 200, "text/event-stream", binding_id).is_err() {
                    request_runtime::abandon_route_outcome();
                    return false;
                }
                written = true;
            }
            if stream
                .write_all(output.as_bytes())
                .and_then(|_| stream.flush())
                .is_err()
            {
                log_transport_outcome("himind_gateway_client_io", true);
                return false;
            }
        }
        if protocol_error {
            break if line_too_large {
                BodyFailure::TooLarge
            } else {
                BodyFailure::Truncated
            };
        }
    };
    log_transport_outcome(failure.code(), written);
    if !written {
        let _ = write_json_error(stream, 502, failure.code(), "上游响应未完成。");
    } else {
        let payload = json!({"type":"error","error":{"type":"api_error","code":failure.code(),
            "request_id":current_request_id(),"message":"上游流已中断；不会自动重放。"}});
        let _ = write!(stream, "event: error\ndata: {payload}\n\n");
        let _ = stream.flush();
    }
    false
}
fn log_transport_outcome(code: &str, written: bool) {
    if code == "himind_gateway_client_io" {
        request_runtime::abandon_route_outcome();
    }
    persistence::event(GatewayEvent::TransportOutcome {
        response_started: written,
        client_io: code == "himind_gateway_client_io",
    });
}

/// SSE 行扫描：只在行边界解析，避免把半个 JSON 当成用量。
struct StreamScanner {
    protocol: String,
    pending: String,
    usage: Usage,
}

impl StreamScanner {
    fn new(protocol: String) -> Self {
        Self {
            protocol,
            pending: String::new(),
            usage: Usage::default(),
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.pending.push_str(&String::from_utf8_lossy(bytes));
        while let Some(position) = self.pending.find('\n') {
            let line = self.pending[..position].trim_end_matches('\r').to_string();
            self.pending.drain(..=position);
            if let Some(usage) = usage_from_sse_line(&self.protocol, &line) {
                self.usage = merge_usage(self.usage, usage);
            }
        }
        if self.pending.len() > SSE_LINE_LIMIT {
            self.pending.clear();
        }
    }
}

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// 本机请求 ID。上游没有 request id 时，日志和用量台账靠它关联。
/// 每个 TCP 连接只处理一个请求，因此线程局部足够，且不引入跨请求状态。
fn new_request_id() -> String {
    let sequence = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let millis = chrono::Utc::now().timestamp_millis();
    format!("req_himind_{millis:x}_{sequence:x}")
}

fn current_request_id() -> String {
    request_runtime::request_id()
}

static INFLIGHT_BY_CLIENT: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

struct RequestSlot {
    client: String,
}

impl Drop for RequestSlot {
    fn drop(&mut self) {
        let Some(counts) = INFLIGHT_BY_CLIENT.get() else {
            return;
        };
        let Ok(mut counts) = counts.lock() else {
            return;
        };
        if let Some(count) = counts.get_mut(&self.client) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.client);
            }
        }
    }
}

/// 单客户端并发闸门。达到上限时返回 `None`，调用方回 429。
fn acquire_request_slot(client: &str) -> Option<RequestSlot> {
    let counts = INFLIGHT_BY_CLIENT.get_or_init(|| Mutex::new(HashMap::new()));
    let mut counts = counts.lock().ok()?;
    let count = counts.entry(client.to_string()).or_default();
    if *count >= MAX_INFLIGHT_PER_CLIENT {
        return None;
    }
    *count += 1;
    Some(RequestSlot {
        client: client.to_string(),
    })
}

fn record_usage(
    binding: &GatewayBinding,
    model: &str,
    streaming: bool,
    status: u16,
    usage: Usage,
    unreported: bool,
    latency_ms: u64,
) {
    request_runtime::finish_route_outcome(&route_health_identity(binding), status);
    request_runtime::trace_result(status);
    let record = LocalUsageRecord {
        occurred_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        request_id: current_request_id(),
        binding_id: persistence::metadata(&binding.id),
        client: persistence::metadata(&binding.client),
        service: persistence::metadata(&binding.service),
        profile_id: persistence::metadata(&binding.profile_id),
        model: persistence::metadata(model),
        upstream_model: persistence::metadata(&binding.upstream_model),
        protocol: persistence::metadata(&binding.protocol),
        stream: streaming,
        input_tokens: usage.input,
        output_tokens: usage.output,
        cached_tokens: usage.cached,
        reasoning_tokens: usage.reasoning,
        status: if status < 400 { "success" } else { "failure" }.to_string(),
        usage_unreported: unreported,
        latency_ms,
        platform_metered: binding.platform_metered,
    };
    persistence::usage(&record);
}

fn write_json_error(
    stream: &mut impl Write,
    status: u16,
    code: &str,
    message: &str,
) -> std::io::Result<()> {
    request_runtime::trace_result(status);
    let safe_message = if code.contains("translation") || code.contains("upstream") {
        "上游请求或协议处理失败；请凭 request_id 查询安全诊断。"
    } else {
        message
    };
    let body = json!({ "type": "error", "error": { "type": "api_error", "code": code,
        "request_id": current_request_id(), "message": safe_message } })
    .to_string();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json; charset=utf-8\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}",
        reason = reason_phrase(status),
        length = body.len(),
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_catalog_is_token_scoped_default_first_and_bounded() {
        let mut rows = (0..35)
            .map(|i| {
                let mut b = binding("antigravity", "openai-chat", "fixture");
                b.exposed_model = format!("service/model-{i:02}");
                b.is_default = i == 34;
                b
            })
            .collect::<Vec<_>>();
        let refs = rows.iter().collect::<Vec<_>>();
        let payload: Value = serde_json::from_str(&models_payload(&refs, false)).unwrap();
        assert_eq!(payload["list"].as_array().unwrap().len(), 32);
        assert_eq!(payload["list"][0]["modelId"], "service/model-34");
        assert!(payload["list"][0].get("supportsImages").is_none());
        assert!(payload["list"][0].get("supportsThinking").is_none());
        for entry in payload["list"].as_array().unwrap() {
            if let Some(output) = entry["maxOutputTokens"].as_u64() {
                assert!(entry["maxTokens"].as_u64().unwrap() >= output * 2);
            }
        }
        assert_eq!(payload["data"].as_array().unwrap().len(), 35);
        assert!(payload["list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["modelId"].as_str().unwrap().starts_with("service/")));
        rows[0].client = "opencode".into();
        let payload: Value = serde_json::from_str(&models_payload(&[&rows[0]], false)).unwrap();
        assert!(payload.get("list").is_none());
    }

    // OpenAI Responses payloads may carry `"error": null` on success. Treating
    // the presence of the key as a failure rejected DeepSeek and relay replies.
    #[test]
    fn buffered_success_body_accepts_null_error_field() {
        let success =
            br#"{"id":"resp_1","object":"response","status":"completed","error":null,"output":[]}"#;
        let raw = read_success_body(std::io::Cursor::new(success.to_vec()))
            .expect("a null error field is a successful response");
        assert_eq!(raw, success);

        let failed = br#"{"id":"resp_2","error":{"type":"server_error","message":"boom"}}"#;
        assert_eq!(
            read_success_body(std::io::Cursor::new(failed.to_vec())).unwrap_err(),
            BodyFailure::Truncated
        );
    }

    /// 相邻同角色消息（尤其连续两条 user）会让要求角色交替的上游直接 400。
    fn has_adjacent_same_role(value: &Value) -> bool {
        let Some(input) = value.get("input").and_then(Value::as_array) else {
            return false;
        };
        let mut previous: Option<&str> = None;
        for item in input {
            let role = item.get("role").and_then(Value::as_str);
            if role.is_some() && role == previous {
                return true;
            }
            previous = role;
        }
        false
    }

    pub(super) fn binding(client: &str, protocol: &str, token: &str) -> GatewayBinding {
        GatewayBinding {
            id: format!("{client}:svc"),
            client: client.to_string(),
            service: "svc".to_string(),
            profile_id: String::new(),
            entry_protocol: protocol.to_string(),
            exposed_model: "deepseek-v4-flash".to_string(),
            models: vec!["deepseek-v4-flash".to_string()],
            default_model: "deepseek-v4-flash".to_string(),
            upstream_model: "deepseek-v4-flash".to_string(),
            is_default: true,
            protocol: protocol.to_string(),
            base_url: "https://api.example.com/v1".to_string(),
            api_key: "real-secret".to_string(),
            token: token.to_string(),
            allow_legacy_tokenless: false,
            platform_metered: false,
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn opencode_session_header_is_stable_per_conversation() {
        let mut opencode = binding("opencode", "openai-chat", "tok-oc");
        opencode.base_url = "https://opencode.ai/zen/go/v1".to_string();
        let first = br#"{"model":"m","messages":[{"role":"system","content":"rules"},{"role":"user","content":"hello"}]}"#;
        // 同一会话的第二轮：prefix 不变、后面多了历史，必须复用同一个 session。
        let second = br#"{"model":"m","messages":[{"role":"system","content":"rules"},{"role":"user","content":"hello"},{"role":"assistant","content":"hi"},{"role":"tool","tool_call_id":"c1","content":"ok"},{"role":"user","content":"next"}]}"#;
        let other = br#"{"model":"m","messages":[{"role":"system","content":"rules"},{"role":"user","content":"another"}]}"#;
        let session = opencode_session_for(&opencode, None, first).expect("session header");
        assert!(session.starts_with("ses_himind_"));
        assert_eq!(
            session,
            opencode_session_for(&opencode, None, first).unwrap()
        );
        assert_eq!(
            session,
            opencode_session_for(&opencode, None, second).unwrap()
        );
        assert_ne!(
            session,
            opencode_session_for(&opencode, None, other).unwrap()
        );
        // 客户端自己带 session 时原样透传，网关不覆盖。
        assert_eq!(
            opencode_session_for(&opencode, Some("ses_client"), first).as_deref(),
            Some("ses_client")
        );
        // 其它上游不额外发送陌生头。
        assert!(
            opencode_session_for(&binding("codex", "openai-chat", "tok-1"), None, first).is_none()
        );
        // Anthropic / Responses 入口同样按会话锚点派生。
        let anthropic = br#"{"system":"rules","messages":[{"role":"user","content":[{"type":"text","text":"hello"}]}]}"#;
        assert_eq!(
            session,
            opencode_session_for(&opencode, None, anthropic).unwrap()
        );
    }

    #[test]
    fn head_parsing_keeps_method_path_and_lowercase_headers() {
        let head = parse_head("POST /v1/chat/completions?x=1 HTTP/1.1\r\nAuthorization: Bearer abc\r\nContent-Type: application/json")
            .unwrap();
        assert_eq!(head.method, "POST");
        assert_eq!(head.path, "/v1/chat/completions");
        assert_eq!(head.headers.get("authorization").unwrap(), "Bearer abc");
        assert_eq!(
            head.headers.get("content-type").unwrap(),
            "application/json"
        );
    }

    #[test]
    fn token_is_read_from_either_authorization_or_api_key() {
        assert_eq!(
            token_from_headers(&headers(&[("authorization", "Bearer tok-1")])),
            Some("tok-1".to_string())
        );
        assert_eq!(
            token_from_headers(&headers(&[("x-api-key", "tok-2")])),
            Some("tok-2".to_string())
        );
        assert_eq!(
            token_from_headers(&headers(&[("authorization", "Basic zz")])),
            None
        );
    }

    #[test]
    fn authorize_prefers_token_and_rejects_unknown_tokens() {
        let bindings = vec![binding("codex", "openai-chat", "tok-1")];
        let ok = authorize(
            &bindings,
            &headers(&[("authorization", "Bearer tok-1")]),
            b"",
            "openai-chat",
        );
        assert_eq!(ok.unwrap().client, "codex");
        let unknown = authorize(
            &bindings,
            &headers(&[("authorization", "Bearer nope")]),
            b"",
            "openai-chat",
        );
        assert_eq!(unknown.unwrap_err(), GatewayError::UnknownToken);
    }

    #[test]
    fn authorize_defaults_to_token_and_requires_explicit_legacy_grant() {
        let mut route = binding("codex", "openai-chat", "tok-1");
        let body = br#"{"model":"deepseek-v4-flash"}"#;
        assert_eq!(
            authorize(&[route.clone()], &HashMap::new(), body, "openai-chat").unwrap_err(),
            GatewayError::UnknownToken
        );
        route.allow_legacy_tokenless = true;
        assert!(authorize(&[route.clone()], &HashMap::new(), body, "openai-chat").is_ok());
        let mut other = binding("claude", "openai-chat", "tok-2");
        other.allow_legacy_tokenless = true;
        assert_eq!(
            authorize(&[route, other], &HashMap::new(), body, "openai-chat").unwrap_err(),
            GatewayError::AmbiguousModel
        );
    }

    #[test]
    fn token_selects_route_by_exposed_model() {
        let mut first = binding("codex", "openai-chat", "tok-1");
        first.id = "codex:profile:alias-a".to_string();
        first.profile_id = "profile".to_string();
        first.exposed_model = "service-a/model-a".to_string();
        first.upstream_model = "gpt-6.1-sol".to_string();
        first.models = vec![first.exposed_model.clone()];
        first.upstream_model = "model-a".to_string();
        first.is_default = true;
        let mut second = first.clone();
        second.id = "codex:profile:alias-b".to_string();
        second.exposed_model = "service-b/model-b".to_string();
        second.models = vec![second.exposed_model.clone()];
        second.upstream_model = "model-b".to_string();
        second.is_default = false;
        let bindings = vec![first, second];

        let selected = authorize(
            &bindings,
            &headers(&[("authorization", "Bearer tok-1")]),
            br#"{"model":"service-b/model-b"}"#,
            "openai-chat",
        )
        .unwrap();
        assert_eq!(selected.upstream_model, "model-b");

        assert_eq!(
            authorize(
                &bindings,
                &headers(&[("authorization", "Bearer tok-1")]),
                br#"{"model":"missing"}"#,
                "openai-chat",
            )
            .unwrap_err(),
            GatewayError::UnknownModel
        );
    }

    #[test]
    fn aggregated_models_payload_uses_exposed_aliases() {
        let mut first = binding("codex", "openai-chat", "tok-1");
        first.profile_id = "profile".to_string();
        first.exposed_model = "service-a/model-a".to_string();
        first.upstream_model = "gpt-6.1-sol".to_string();
        first.models = vec![first.exposed_model.clone()];
        let mut second = binding("codex", "openai-chat", "tok-1");
        second.profile_id = "profile".to_string();
        second.exposed_model = "service-b/model-b".to_string();
        second.models = vec![second.exposed_model.clone()];
        let refs = vec![&first, &second];
        let payload: Value = serde_json::from_str(&models_payload(&refs, false)).unwrap();
        let ids = payload["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["service-a/model-a", "service-b/model-b"]);
        let first_item = &payload["data"].as_array().unwrap()[0];
        assert_eq!(
            first_item["reasoning_efforts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(first_item["default_reasoning_effort"], "medium");
    }

    /// Claude Desktop 表面：`/v1/models` 必须给 Anthropic 形态的名字，否则
    /// 客户端能发现模型、选择器却为空。
    #[test]
    fn claude_desktop_models_payload_uses_anthropic_aliases() {
        let mut first = binding("claude-desktop", "anthropic", "tok-1");
        first.exposed_model = "service-a/deepseek-v4.1-flash".to_string();
        first.models = vec![first.exposed_model.clone()];
        first.upstream_model = "deepseek-v4.1-flash".to_string();
        let mut second = binding("claude-desktop", "anthropic", "tok-1");
        second.exposed_model = "service-b/kimi-k3".to_string();
        second.models = vec![second.exposed_model.clone()];
        second.upstream_model = "kimi-k3".to_string();
        let refs = vec![&first, &second];

        let payload: Value = serde_json::from_str(&models_payload(&refs, true)).unwrap();
        let items = payload["data"].as_array().unwrap();
        let ids = items
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                claude_desktop_model_alias("service-a/deepseek-v4.1-flash").as_str(),
                claude_desktop_model_alias("service-b/kimi-k3").as_str(),
            ]
        );
        for item in items {
            let id = item["id"].as_str().unwrap();
            assert!(id.starts_with("claude-"), "别名必须是 Anthropic 形态：{id}");
            assert!(
                id.chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-'),
                "别名只能包含字母、数字和连字符：{id}"
            );
            assert!(
                claude_accepts_model_id(id),
                "别名必须能过 Claude 的家族词过滤：{id}"
            );
            assert!(
                item["display_name"]
                    .as_str()
                    .is_some_and(|name| name.contains("service-a") || name.contains("service-b")),
                "可读名字要留在 display_name 里"
            );
            assert_eq!(item["max_input_tokens"], 1_000_000);
            assert_eq!(item["supports_1m"], true);
            assert_eq!(item["max_output_tokens"], 64_000);
            assert_eq!(item["supports_image_detail_original"], true);
        }
    }

    /// 别名要稳定且互不碰撞：可读部分相同的两个不同 exposed 名不能共用一个
    /// 别名，否则请求会被路由到另一个服务的同名模型上。
    #[test]
    fn claude_desktop_alias_is_stable_and_collision_resistant() {
        let first = claude_desktop_model_alias("service-a/model-a");
        assert_eq!(first, claude_desktop_model_alias("service-a/model-a"));
        assert_ne!(first, claude_desktop_model_alias("service-a-model-a"));
        assert_ne!(
            claude_desktop_model_alias("himind-v41flash/deepseek-v4.1-flash"),
            claude_desktop_model_alias("opencode-go/deepseek-v4.1-flash")
        );
    }

    /// Claude 的模型过滤器（`app.asar` 里的 `Do()`）：id 含第三方家族词就丢弃，
    /// 否则必须像 Anthropic 模型。这里复刻同一判据，防止别名再退回可读但被丢弃的写法。
    fn claude_accepts_model_id(id: &str) -> bool {
        const FOREIGN: &[&str] = &[
            "ark-code",
            "astron",
            "command-r",
            "deepseek",
            "doubao",
            "gemini",
            "gemma",
            "glm",
            "gpt",
            "grok",
            "hermes",
            "hy3",
            "kimi",
            "lfm",
            "ling",
            "llama",
            "longcat",
            "mimo",
            "minimax",
            "mistral",
            "mixtral",
            "moonshot",
            "nemotron",
            "openai",
            "phi-",
            "qianfan",
            "qwen",
            "tc-code",
            "unic",
            "yi-",
            "stepfun",
            "step-3",
            "seed-",
            "bytedance",
            "hunyuan",
            "granite",
            "nova",
            "devstral",
            "ministral",
            "ernie",
            "codex",
            "arcee",
            "trinity",
            "abab",
            "k2.",
            "m2.",
            "jamba",
            "arctic",
            "solar",
            "mercury",
            "zamba",
            "kat-coder",
            "ds-",
            "dpsk",
        ];
        let lower = id.to_lowercase();
        if FOREIGN.iter().any(|token| lower.contains(token)) {
            return false;
        }
        [
            "claude",
            "sonnet",
            "opus",
            "haiku",
            "fable",
            "mythos",
            "anthropic",
        ]
        .iter()
        .any(|token| lower.contains(token))
    }

    /// 客户端拿别名请求时，网关要反查回原始绑定，并把「对外名字」换成别名，
    /// 这样响应里的 `model` 回显的也是客户端认识的那个名字。
    #[test]
    fn claude_desktop_alias_resolves_back_to_the_route() {
        let mut route = binding("claude-desktop", "anthropic", "tok-1");
        route.exposed_model = "service-a/model-a".to_string();
        route.models = vec![route.exposed_model.clone()];
        route.upstream_model = "model-a".to_string();
        let bindings = vec![route];
        let alias = claude_desktop_model_alias("service-a/model-a");
        let body = format!(r#"{{"model":"{alias}","max_tokens":1}}"#);
        let headers = headers(&[("authorization", "Bearer tok-1")]);

        let selected = authorize(&bindings, &headers, body.as_bytes(), "anthropic").unwrap();
        assert_eq!(selected.upstream_model, "model-a");
        assert_eq!(selected.exposed_model, alias);
        assert_eq!(selected.models, vec![alias.clone()]);

        let one_million = format!(r#"{{"model":"{alias}[1m]","max_tokens":1}}"#);
        let selected = authorize(&bindings, &headers, one_million.as_bytes(), "anthropic").unwrap();
        assert_eq!(selected.upstream_model, "model-a");
        assert_eq!(selected.exposed_model, format!("{alias}[1m]"));

        let unknown = format!(r#"{{"model":"claude-himind-not-a-route-00000000"}}"#);
        assert_eq!(
            authorize(&bindings, &headers, unknown.as_bytes(), "anthropic").unwrap_err(),
            GatewayError::UnknownModel
        );
    }

    #[test]
    fn request_and_response_models_are_mapped_to_aliases() {
        let request =
            rewrite_request_model(br#"{"model":"service-a/model-a","input":"hi"}"#, "model-a");
        let request: Value = serde_json::from_slice(&request).unwrap();
        assert_eq!(request["model"], "model-a");

        let response =
            rewrite_json_model(br#"{"model":"model-a","output":"ok"}"#, "service-a/model-a");
        let response: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(response["model"], "service-a/model-a");

        let mut sanitizer = ReasoningTagSanitizer::default();
        let line = rewrite_sse_model_line(
            r#"data: {"model":"model-a","delta":"ok"}"#,
            "service-a/model-a",
            &mut sanitizer,
        );
        assert!(line.contains(r#""model":"service-a/model-a""#));
    }

    #[test]
    fn native_responses_request_sanitizes_assistant_history_only() {
        let mut request = json!({
            "model": "model-a",
            "input": [
                {"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "ok</thought></thought>"}
                ]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "keep</thought>"}
                ]}
            ]
        });
        assert_eq!(sanitize_responses_request_input(&mut request), 2);
        assert_eq!(request["input"][0]["content"][0]["text"], "ok");
        assert_eq!(request["input"][1]["content"][0]["text"], "keep</thought>");
    }

    #[test]
    fn native_responses_non_streaming_sanitizes_output_text() {
        let raw = br#"{"model":"model-a","output":[{"type":"message","content":[{"type":"output_text","text":"ok</thought></thought>"}]}]}"#;
        let response = rewrite_json_model(raw, "service-a/model-a");
        let value: Value = serde_json::from_slice(&response).unwrap();
        assert_eq!(value["output"][0]["content"][0]["text"], "ok");
    }

    #[test]
    fn native_responses_sse_sanitizes_split_reasoning_tags() {
        let mut sanitizer = ReasoningTagSanitizer::default();
        let first = rewrite_sse_model_line(
            r#"data: {"type":"response.output_text.delta","delta":"ok</thou"}"#,
            "service-a/model-a",
            &mut sanitizer,
        );
        let second = rewrite_sse_model_line(
            r#"data: {"type":"response.output_text.delta","delta":"ght>done"}"#,
            "service-a/model-a",
            &mut sanitizer,
        );
        let done = rewrite_sse_model_line(
            r#"data: {"type":"response.output_text.done","text":"okdone</thought>"}"#,
            "service-a/model-a",
            &mut sanitizer,
        );
        assert!(first.contains(r#""delta":"ok""#), "{first}");
        assert!(second.contains(r#""delta":"done""#), "{second}");
        assert!(done.contains(r#""text":"okdone""#), "{done}");
        assert!(!first.contains("</thought>"), "{first}");
        assert!(!second.contains("</thought>"), "{second}");
        assert!(!done.contains("</thought>"), "{done}");
    }

    #[test]
    fn upstream_url_does_not_duplicate_v1() {
        assert_eq!(
            upstream_endpoint_url(
                "https://api.example.com/v1",
                &AIServiceProtocol::OpenaiChat,
                UpstreamEndpoint::ChatCompletions,
            ),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            upstream_endpoint_url(
                "https://api.example.com",
                &AIServiceProtocol::OpenaiChat,
                UpstreamEndpoint::ChatCompletions,
            ),
            "https://api.example.com/v1/chat/completions"
        );
        assert_eq!(
            upstream_endpoint_url(
                "https://api.example.com/v1/",
                &AIServiceProtocol::OpenaiResponses,
                UpstreamEndpoint::Models,
            ),
            "https://api.example.com/v1/models"
        );
    }

    #[test]
    fn upstream_url_handles_versioned_and_full_endpoint_bases() {
        // Anthropic 上游：Base URL 误填完整端点时不能重复拼 `/v1/messages`。
        assert_eq!(
            upstream_endpoint_url(
                "https://vectide.cn/v1/messages",
                &AIServiceProtocol::Anthropic,
                UpstreamEndpoint::Messages,
            ),
            "https://vectide.cn/v1/messages"
        );
        assert_eq!(
            upstream_endpoint_url(
                "https://vectide.cn/v1/messages",
                &AIServiceProtocol::Anthropic,
                UpstreamEndpoint::Models,
            ),
            "https://vectide.cn/v1/models"
        );
        assert_eq!(
            upstream_endpoint_url(
                "https://api.moonshot.cn/anthropic/v1",
                &AIServiceProtocol::Anthropic,
                UpstreamEndpoint::Messages,
            ),
            "https://api.moonshot.cn/anthropic/v1/messages"
        );
        // OpenAI 兼容上游：保留 `/api/v3` 这类厂商版本前缀，不再额外补 `/v1`。
        assert_eq!(
            upstream_endpoint_url(
                "https://ark.cn-beijing.volces.com/api/v3",
                &AIServiceProtocol::OpenaiResponses,
                UpstreamEndpoint::Responses,
            ),
            "https://ark.cn-beijing.volces.com/api/v3/responses"
        );
        assert_eq!(
            upstream_endpoint_url(
                "https://ark.cn-beijing.volces.com/api/plan/v3",
                &AIServiceProtocol::OpenaiChat,
                UpstreamEndpoint::ChatCompletions,
            ),
            "https://ark.cn-beijing.volces.com/api/plan/v3/chat/completions"
        );
        // query/fragment 必须被清掉，否则拼接出的地址非法。
        assert_eq!(
            upstream_endpoint_url(
                "https://api.example.com/v1?x=1#y",
                &AIServiceProtocol::OpenaiResponses,
                UpstreamEndpoint::Responses,
            ),
            "https://api.example.com/v1/responses"
        );
    }

    #[test]
    fn api_path_accepts_both_v1_and_bare_forms() {
        assert_eq!(path_protocol("/v1/chat/completions"), Some("openai-chat"));
        assert_eq!(path_protocol("/chat/completions"), Some("openai-chat"));
        assert_eq!(path_protocol("/v1/responses"), Some("openai-responses"));
        assert_eq!(path_protocol("/responses"), Some("openai-responses"));
        assert_eq!(path_protocol("/v1/messages"), Some("anthropic"));
        assert_eq!(path_protocol("/messages"), Some("anthropic"));
        assert_eq!(path_protocol("/v1/embeddings"), None);
    }

    #[test]
    fn stream_usage_flag_is_injected_only_when_missing() {
        let injected = inject_stream_usage_flag(br#"{"model":"m","stream":true}"#);
        let value: Value = serde_json::from_slice(&injected).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);

        let untouched = inject_stream_usage_flag(
            br#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#,
        );
        let value: Value = serde_json::from_slice(&untouched).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);

        let non_stream = inject_stream_usage_flag(br#"{"model":"m"}"#);
        let value: Value = serde_json::from_slice(&non_stream).unwrap();
        assert!(value.get("stream_options").is_none());
    }

    #[test]
    fn usage_extraction_matches_each_protocol() {
        let chat: Value = serde_json::from_str(
            r#"{"usage":{"prompt_tokens":100,"completion_tokens":20,"prompt_tokens_details":{"cached_tokens":64},"completion_tokens_details":{"reasoning_tokens":7}}}"#,
        )
        .unwrap();
        assert_eq!(
            extract_usage("openai-chat", &chat),
            Usage {
                input: 100,
                output: 20,
                cached: 64,
                reasoning: 7
            }
        );

        let responses: Value = serde_json::from_str(
            r#"{"usage":{"input_tokens":11,"output_tokens":2,"input_tokens_details":{"cached_tokens":3}}}"#,
        )
        .unwrap();
        assert_eq!(
            extract_usage("openai-responses", &responses),
            Usage {
                input: 11,
                output: 2,
                cached: 3,
                reasoning: 0
            }
        );

        let anthropic: Value = serde_json::from_str(
            r#"{"usage":{"input_tokens":5,"output_tokens":6,"cache_read_input_tokens":7,"cache_creation_input_tokens":8}}"#,
        )
        .unwrap();
        assert_eq!(
            extract_usage("anthropic", &anthropic),
            Usage {
                input: 5,
                output: 6,
                cached: 7,
                reasoning: 0
            }
        );
    }

    #[test]
    fn downgrades_responses_tool_history_to_messages() {
        let original = json!({
            "model": "model-a",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "继续"}]},
                {"type": "function_call", "call_id": "call-1", "name": "read", "arguments": "{\"path\":\"a\"}"},
                {"type": "function_call_output", "call_id": "call-1", "output": "file body"}
            ],
            "tools": [{"type": "function", "name": "read", "parameters": {"type": "object"}}]
        });
        let fallback = response_tool_history_fallback(original.to_string().as_bytes()).unwrap();
        let value: Value = serde_json::from_slice(&fallback).unwrap();
        let types = value["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(types, vec!["message"]);
        let message = &value["input"][0];
        assert_eq!(message["role"], "user");
        let transcript = message["content"][1]["text"].as_str().unwrap();
        assert!(transcript
            .trim_start()
            .starts_with(crate::app::ai_compatibility::TOOL_HISTORY_PREFIX));
        assert!(transcript.contains("read"));
        assert!(transcript.contains("file body"));
        assert!(value.get("tools").is_some());
    }

    #[test]
    fn sse_scanner_merges_split_anthropic_usage() {
        let mut scanner = StreamScanner::new("anthropic".to_string());
        scanner.push(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":30}}}\n\n");
        scanner.push(b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":9}}\n\n");
        assert_eq!(
            scanner.usage,
            Usage {
                input: 12,
                output: 9,
                cached: 30,
                reasoning: 0
            }
        );
    }

    #[test]
    fn sse_scanner_reads_responses_completed_usage() {
        let mut scanner = StreamScanner::new("openai-responses".to_string());
        scanner.push(b"data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":8,\"output_tokens\":4}}}\n\n");
        assert_eq!(
            scanner.usage,
            Usage {
                input: 8,
                output: 4,
                cached: 0,
                reasoning: 0
            }
        );
    }

    #[test]
    fn sse_scanner_ignores_done_and_partial_lines() {
        let mut scanner = StreamScanner::new("openai-chat".to_string());
        scanner.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n");
        scanner.push(b"data: {\"usa");
        assert!(scanner.usage.is_empty());
        scanner.push(b"ge\":{\"prompt_tokens\":4,\"completion_tokens\":1}}\n\n");
        assert_eq!(
            scanner.usage,
            Usage {
                input: 4,
                output: 1,
                cached: 0,
                reasoning: 0
            }
        );
    }

    #[test]
    fn oversized_declared_body_returns_structured_413() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let resolver: BindingResolver = Arc::new(|| Ok(Vec::new()));
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle_connection(
                stream,
                &resolver,
                Arc::new(connection_control::Lifetime::new(
                    Instant::now(),
                    upstream_request_timeout(),
                    Arc::new(AtomicBool::new(false)),
                )),
                persistence::Destination::capture(),
            )
            .unwrap();
        });
        let mut client = TcpStream::connect(address).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            inbound_body_limit_bytes() + 1
        );
        client.write_all(head.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        server.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"));
        assert!(response.contains("himind_gateway_request_too_large"));
        assert!(response.contains(&format!("{} MiB", inbound_body_limit_mib())));
    }

    #[test]
    fn unavailable_binding_store_returns_503_before_upstream_for_all_endpoints() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        upstream.set_nonblocking(true).unwrap();
        let mut configured = binding("codex", "openai-chat", "fixture-token");
        configured.base_url = format!("http://{}", upstream.local_addr().unwrap());
        let available = Arc::new(AtomicBool::new(true));
        let resolver_available = Arc::clone(&available);
        let resolver = Box::new(move || {
            if resolver_available.load(Ordering::Acquire) {
                Ok(vec![configured.clone()])
            } else {
                Err("private-fixture-must-not-appear".into())
            }
        });
        let mut gateway = InferenceGateway::start(Some(0), resolver, false).unwrap();
        let request = |endpoint: &str| {
            let body = r#"{"model":"fixture-model","messages":[],"input":"hi"}"#;
            let method = if endpoint.ends_with("models") {
                "GET"
            } else {
                "POST"
            };
            let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write!(client, "{method} {endpoint} HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer fixture-token\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            response
        };
        assert!(request("/v1/models").starts_with("HTTP/1.1 200"));
        // A store failure after a successful request must not keep authorizing
        // through the previous route or fall back to an empty token directory.
        available.store(false, Ordering::Release);
        for endpoint in [
            "/v1/models",
            "/v1/chat/completions",
            "/v1/responses",
            "/v1/messages",
        ] {
            let response = request(endpoint);
            assert!(
                response.starts_with("HTTP/1.1 503 Service Unavailable"),
                "{response}"
            );
            assert!(response.contains("himind_gateway_configuration_unavailable"));
            assert!(!response.contains("private-fixture-must-not-appear"));
            assert_eq!(
                upstream.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
        gateway.stop();
    }

    #[test]
    fn outbound_budget_exceeded_returns_structured_413() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let error =
                enforce_outbound_body_limit(&mut stream, OUTBOUND_BODY_LIMIT + 1).unwrap_err();
            assert_eq!(error, GatewayError::Answered);
        });
        let mut client = TcpStream::connect(address).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        server.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 413 Payload Too Large"));
        assert!(response.contains("himind_gateway_request_budget_exceeded"));
        assert!(response.contains("24 MiB"));
    }
    #[test]
    fn gateway_routes_alias_and_rewrites_upstream_model() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let (_, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected request"),
            };
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["model"], "model-a");
            let response = br#"{"id":"chatcmpl-test","model":"model-a","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(response).unwrap();
            stream.flush().unwrap();
        });

        let token = "alias-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "codex:profile:service/model-a".to_string(),
                client: "codex".to_string(),
                service: "custom:service".to_string(),
                profile_id: "profile".to_string(),
                entry_protocol: "openai-chat".to_string(),
                exposed_model: "service/model-a".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-chat".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body =
            br#"{"model":"service/model-a","messages":[{"role":"user","content":"hi"}]}"#;
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "response={response}"
        );
        assert!(
            response.contains(r#""model":"service/model-a""#),
            "response={response}"
        );
    }
    #[test]
    fn upstream_404_returns_gateway_diagnostic_with_upstream_url() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let head = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, _) => head,
                _ => panic!("expected request"),
            };
            assert_eq!(head.path, "/v1/messages");
            let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"接口路径不存在或不受支持。请检查基础地址与接口路径是否重复拼接","code":"VectorTide_invalid_api_endpoint"}}"#.as_bytes();
            let response = format!(
                "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.flush().unwrap();
        });

        let token = "k2-404-token".to_string();
        let resolver_token = token.clone();
        let upstream_base = format!("http://{upstream_address}/v1/messages");
        let resolver_base = upstream_base.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "claude-desktop:profile:vector-tide-k2".to_string(),
                client: "claude-desktop".to_string(),
                service: "custom:vector-tide-copy-copy".to_string(),
                profile_id: "himind-proxy".to_string(),
                entry_protocol: "anthropic".to_string(),
                exposed_model: "vector-tide-k2/deepseek-v4.1-flash-1017".to_string(),
                models: vec!["vector-tide-k2/deepseek-v4.1-flash-1017".to_string()],
                default_model: "deepseek-v4.1-flash-1017".to_string(),
                upstream_model: "deepseek-v4.1-flash-1017".to_string(),
                is_default: true,
                protocol: "anthropic".to_string(),
                base_url: resolver_base.clone(),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = br#"{"model":"vector-tide-k2/deepseek-v4.1-flash-1017","max_tokens":8,"messages":[{"role":"user","content":"hi"}]}"#;
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\nx-api-key: {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();

        assert!(
            response.starts_with("HTTP/1.1 502 Bad Gateway"),
            "response={response}"
        );
        assert!(
            response.contains("himind_gateway_upstream_not_found"),
            "response={response}"
        );
        assert!(
            response.contains(&format!("\"upstream_url\":\"{upstream_base}\"")),
            "response={response}"
        );
        assert!(response.contains("Base URL"), "response={response}");
    }

    #[test]
    fn responses_gateway_keeps_unverified_tool_history_and_media() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let (_, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected normalized request"),
            };
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["input"][1]["type"], "function_call");
            assert_eq!(value["input"][2]["type"], "function_call_output");
            assert_eq!(value["input"][2]["output"][1]["type"], "input_image");
            assert!(value.get("temperature").is_none());
            assert!(value.get("top_p").is_none());
            let accepted = br#"{"id":"resp-test","usage":{"input_tokens":3,"output_tokens":1}}"#;
            let accepted_head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                accepted.len()
            );
            stream.write_all(accepted_head.as_bytes()).unwrap();
            stream.write_all(accepted).unwrap();
            stream.flush().unwrap();
        });

        let token = "responses-pre-normalize-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "opencode:profile:service/model-a".to_string(),
                client: "opencode".to_string(),
                service: "custom:service".to_string(),
                profile_id: "profile".to_string(),
                entry_protocol: "openai-responses".to_string(),
                exposed_model: "service/model-a".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "service/model-a",
            "temperature": 0.2,
            "top_p": 0.9,
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "继续"}]},
                {"type": "function_call", "call_id": "call-1", "name": "read", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "call-1", "output": [
                    {"type": "input_text", "text": "screenshot"},
                    {"type": "input_image", "image_url": "https://images.example.invalid/screenshot.png"}
                ]}
            ],
            "tools": [{"type": "function", "name": "read", "parameters": {"type": "object"}}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "response={response}"
        );
    }
    /// 能力不足的上游收到降级后的工具历史时，文本必须是模型不会照抄的形态。
    ///
    /// 回归背景：旧降级产物写成助手口吻的 "Earlier the assistant used the
    /// exec_command tool"，模型读到自己历史里的这句话就把它当成正文续写，客户端
    /// 把这段伪叙述当最终答复，工具永远不执行（codex 会话里反复出现的就是这一句）。
    ///
    /// 命中真实域名才能拿到 opencode_zen 之类的指纹，而测试的上游只能是 127.0.0.1，
    /// 所以这里覆盖的是「降级发生时产物长什么样」这一半；「该上游本不该降级」由
    /// `ai_compatibility::tests::opencode_zen_keeps_structured_tool_history` 保证。
    #[test]
    fn degraded_gateway_tool_history_is_not_imitable_prose() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut initial, _) = upstream.accept().unwrap();
            let RequestRead::Request(_, original) = read_request(&mut initial).unwrap() else {
                panic!("expected unmodified request");
            };
            let original: Value = serde_json::from_slice(&original).unwrap();
            assert_eq!(original["input"][1]["type"], "function_call");
            let rejection = r#"{"error":{"message":"Unsupported function_call item in input"}}"#;
            write!(initial, "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{rejection}", rejection.len()).unwrap();
            drop(initial);
            let (mut stream, _) = upstream.accept().unwrap();
            let (_, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected upstream request"),
            };
            let value: Value = serde_json::from_slice(&body).unwrap();
            let input = value["input"].as_array().unwrap();
            // 降级确实发生了（能力不足的上游拿不到结构化历史）……
            assert!(
                input.iter().all(|item| item["type"] == "message"),
                "expected degraded history: {value}"
            );
            // ……但产物必须是第三方转述，不能是助手口吻，也不能伪装成工具调用语法，
            // 否则模型会照着续写，客户端把续写当成最终答复。
            let encoded = String::from_utf8_lossy(&body);
            for banned in ["Earlier the assistant", "[工具调用", "[历史工具调用"] {
                assert!(
                    !encoded.contains(banned),
                    "imitable transcript leaked upstream ({banned}): {encoded}"
                );
            }
            assert!(
                encoded.contains(crate::app::ai_compatibility::TOOL_HISTORY_PREFIX.trim_end()),
                "transcript should be attributed as a record: {encoded}"
            );
            // 相邻 user 消息会让要求角色交替的上游 400，轨迹必须合并成一条。
            let user_runs = input.iter().filter(|item| item["role"] == "user").count();
            assert!(
                user_runs >= 1 && !has_adjacent_same_role(&value),
                "degraded turns must not produce adjacent user messages: {value}"
            );
            let accepted = br#"{"id":"resp-test","usage":{"input_tokens":3,"output_tokens":1}}"#;
            let accepted_head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                accepted.len()
            );
            stream.write_all(accepted_head.as_bytes()).unwrap();
            stream.write_all(accepted).unwrap();
            stream.flush().unwrap();
        });

        let token = "opencode-zen-structured-history-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "codex:profile:opencode-go/deepseek-v4.1-flash".to_string(),
                client: "codex".to_string(),
                service: "custom:opencode-go".to_string(),
                profile_id: "profile".to_string(),
                entry_protocol: "openai-responses".to_string(),
                exposed_model: "opencode-go/deepseek-v4.1-flash".to_string(),
                models: vec!["opencode-go/deepseek-v4.1-flash".to_string()],
                default_model: "deepseek-v4.1-flash".to_string(),
                upstream_model: "deepseek-v4.1-flash".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                // 真实上游的 Zen 路径前缀，用于命中 opencode_zen_responses 指纹。
                base_url: format!("http://{upstream_address}/zen/go/v1"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "opencode-go/deepseek-v4.1-flash",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "继续"}]},
                {"type": "function_call", "call_id": "call-1", "name": "exec_command", "arguments": "{\"cmd\":\"pwd\"}"},
                {"type": "function_call_output", "call_id": "call-1", "output": "/home/user"}
            ],
            "tools": [{"type": "function", "name": "exec_command", "parameters": {"type": "object"}}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "response={response}"
        );
    }

    #[test]
    fn responses_request_through_gateway_offloads_large_images_before_upstream() {
        use base64::Engine as _;
        use image::{ImageBuffer, Rgb};

        let _guard = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!(
            "himind-gateway-media-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);

        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let (head, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("mock upstream expected a request"),
            };
            assert_eq!(head.path, "/v1/responses");
            let response = br#"{"id":"resp_test","usage":{"input_tokens":1,"output_tokens":1}}"#;
            let response_head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response.len()
            );
            stream.write_all(response_head.as_bytes()).unwrap();
            stream.write_all(response).unwrap();
            stream.flush().unwrap();
            body
        });

        let token = "local-test-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "codex:test".to_string(),
                client: "codex".to_string(),
                service: "test".to_string(),
                profile_id: String::new(),
                entry_protocol: "openai-responses".to_string(),
                exposed_model: "test-model".to_string(),
                models: vec!["test-model".to_string()],
                default_model: "test-model".to_string(),
                upstream_model: "test-model".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();

        let image: ImageBuffer<Rgb<u8>, Vec<u8>> = ImageBuffer::from_fn(512, 512, |x, y| {
            let value = (x.wrapping_mul(31) ^ y.wrapping_mul(17)) as u8;
            Rgb([value, value.wrapping_add(41), value.wrapping_add(83)])
        });
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(png)
        );
        let request = json!({
            "model": "test-model",
            "input": [{
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_image",
                    "image_url": data_url,
                    "detail": "original"
                }]
            }],
            "stream": false
        });
        let request_body = serde_json::to_vec(&request).unwrap();
        let input_size = request_body.len();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let request_head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(request_head.as_bytes()).unwrap();
        client.write_all(&request_body).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "gateway response={response}"
        );
        let forwarded = upstream_thread.join().unwrap();
        let forwarded_json: Value = serde_json::from_slice(&forwarded).unwrap();
        let forwarded_url = forwarded_json["input"][0]["content"][0]["image_url"]
            .as_str()
            .unwrap();
        assert!(forwarded_url.starts_with("data:image/jpeg;base64,"));
        assert!(forwarded.len() < input_size * 3 / 4);
        assert!(forwarded_json["input"][0]["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["type"] == "input_text"
                && part["text"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("media_id=")));

        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
    /// 已有客户端走网关时，优先端口被占用必须失败：换端口会让那些客户端
    /// 配置里的地址立刻失效，而且界面上看不出来。
    #[test]
    fn startup_uses_raw_presence_without_calling_resolver_while_state_is_locked() {
        for occupied_registration in [true, false] {
            let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = occupied.local_addr().unwrap().port();
            let calls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&calls);
            let mut state = GatewayState {
                gateway: None,
                last_error: String::new(),
                notice: String::new(),
            };
            let result = start_locked(
                &mut state,
                Some(port),
                Box::new(move || {
                    observed.fetch_add(1, Ordering::SeqCst);
                    Err("private-unavailable-routes".into())
                }),
                occupied_registration,
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            if occupied_registration {
                assert!(result.is_err());
                assert!(state.gateway.is_none());
            } else {
                result.unwrap();
                assert_ne!(state.gateway.as_ref().unwrap().port(), port);
            }
        }
    }

    #[test]
    fn strict_start_requires_a_valid_fixed_port_even_when_routes_are_empty() {
        for preferred in [None, Some(0)] {
            assert!(InferenceGateway::start(preferred, Box::new(|| Ok(Vec::new())), true).is_err());
        }
    }

    #[test]
    fn occupied_preferred_port_fails_when_clients_are_bound() {
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupied.local_addr().unwrap().port();
        let result = InferenceGateway::start(Some(port), Box::new(|| Ok(Vec::new())), true);
        let error = result.err().expect("端口被占用时不应静默换端口");
        assert!(
            error.contains("不换端口"),
            "错误应说明为什么不换端口：{error}"
        );
    }

    /// 还没有任何绑定时允许退到临时端口，但必须把这件事记成提示。
    #[test]
    fn occupied_preferred_port_falls_back_only_without_bindings() {
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = occupied.local_addr().unwrap().port();
        let gateway =
            InferenceGateway::start(Some(port), Box::new(|| Ok(Vec::new())), false).unwrap();
        assert_ne!(gateway.port(), port);
        assert!(
            gateway.url().starts_with("http://localhost:"),
            "客户端侧地址必须使用 localhost，避免 Windows 系统代理拦截裸 127.0.0.1"
        );
        assert!(!gateway.notice.is_empty(), "换端口必须留下提示");
    }

    /// 端口解析优先级：环境变量 > 持久化设置 > 默认值；`0` 视为未设置。
    #[test]
    fn gateway_port_resolution_prefers_env_then_setting_then_default() {
        assert_eq!(resolve_gateway_port(Some(19_001), Some(19_002)), 19_001);
        assert_eq!(resolve_gateway_port(None, Some(19_002)), 19_002);
        assert_eq!(resolve_gateway_port(None, None), DEFAULT_GATEWAY_PORT);
        assert_eq!(resolve_gateway_port(Some(0), Some(19_002)), 19_002);
        assert_eq!(resolve_gateway_port(Some(0), Some(0)), DEFAULT_GATEWAY_PORT);
    }

    /// 持久化端口写到 `gateway.json`，`configured_port` 能原样读回。
    #[test]
    fn gateway_port_round_trips_through_settings_file() {
        let _env_guard = crate::store::paths::test_env_lock();
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                if let Some(value) = &self.0 {
                    std::env::set_var("HIMIND_AGENT_HOME", value);
                } else {
                    std::env::remove_var("HIMIND_AGENT_HOME");
                }
            }
        }
        let _home = RestoreHome(std::env::var_os("HIMIND_AGENT_HOME"));
        std::env::remove_var(GATEWAY_PORT_ENV);
        let dir = std::env::temp_dir().join(format!("himind-gateway-port-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        let state_path = dir.join("data").join("state.json");
        std::env::set_var("HIMIND_AGENT_HOME", dir.join("agent"));

        assert_eq!(configured_port(&state_path), DEFAULT_GATEWAY_PORT);
        set_configured_port(&state_path, 19_250).unwrap();
        assert_eq!(configured_port(&state_path), 19_250);
        assert!(dir.join("data").join(GATEWAY_CONFIG_FILE).is_file());
        assert!(
            set_configured_port(&state_path, 0).is_err(),
            "0 不是合法端口"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn anthropic_native_400_diagnostic_carries_request_structure() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let rejected = br#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid request"}}"#;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                rejected.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(rejected);
            let _ = stream.flush();
        });

        let token = "anthropic-native-diag-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "claude-desktop:custom:vectide:model-a".to_string(),
                client: "claude-desktop".to_string(),
                service: "custom:vectide".to_string(),
                profile_id: String::new(),
                entry_protocol: "anthropic".to_string(),
                exposed_model: "model-a".to_string(),
                models: vec!["model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                // 直通：入口 anthropic，上游 anthropic，正是出事的那条路。
                protocol: "anthropic".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-secret".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "model-a",
            "max_tokens": 32000,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"},
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "SECRET-USER-TEXT"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                        {"type": "text", "text": "SECRET-TOOL-OUTPUT"}
                    ]}
                ]}
            ],
            "tools": [{"name": "Read", "input_schema": {"type": "object"}}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\nx-api-key: {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        let _ = client.write_all(head.as_bytes());
        let _ = client.write_all(request_body.as_bytes());
        let _ = client.flush();
        let mut response = String::new();
        let _ = client.read_to_string(&mut response);
        gateway.stop();
        upstream_thread.join().unwrap();

        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "response={response}"
        );
        // 上游只说了 "invalid request"，但诊断里必须能从请求结构定位到字段。
        assert!(response.contains("messages=[3"), "{response}");
        assert!(response.contains("tool_result"), "{response}");
        assert!(response.contains("thinking=adaptive"), "{response}");
        assert!(response.contains("output_config=effort:high"), "{response}");
        assert!(
            response.contains("upstream_body_withheld bytes="),
            "{response}"
        );
        // 结构化字段也要落到 diagnostic 里，便于前端直接展示而不是解析文案。
        assert!(response.contains(r#""request_detail""#), "{response}");
        assert!(response.contains(r#""upstream_detail""#), "{response}");
        // 正文与凭据一律不得外泄。
        assert!(!response.contains("SECRET-USER-TEXT"), "{response}");
        assert!(!response.contains("SECRET-TOOL-OUTPUT"), "{response}");
        assert!(!response.contains("upstream-secret"), "{response}");
    }

    #[test]
    fn anthropic_entry_translates_to_responses_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let (head, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected request"),
            };
            assert_eq!(head.path, "/v1/responses");
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["model"], "model-a");
            assert_eq!(request["instructions"], "系统提示");
            assert_eq!(request["input"][0]["content"][0]["text"], "你好");
            assert_eq!(request["tools"][0]["strict"], false);
            let response = br#"{"id":"resp_test","object":"response","model":"model-a","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}],"usage":{"input_tokens":3,"output_tokens":1}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(response);
            let _ = stream.flush();
        });

        let token = "anthropic-responses-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "claude-desktop:profile:service/model-a".to_string(),
                client: "claude-desktop".to_string(),
                service: "custom:service".to_string(),
                profile_id: "profile".to_string(),
                entry_protocol: "anthropic".to_string(),
                exposed_model: "service/model-a".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = r#"{"model":"service/model-a","max_tokens":8,"system":"系统提示","messages":[{"role":"user","content":"你好"}],"tools":[{"name":"read","input_schema":{"type":"object","properties":{"path":{"type":"string"}}}}]}"#.as_bytes();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/messages HTTP/1.1\r\nhost: 127.0.0.1\r\nx-api-key: {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        let _ = client.write_all(head.as_bytes());
        let _ = client.write_all(request_body);
        let _ = client.flush();
        let mut response = String::new();
        let _ = client.read_to_string(&mut response);
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "response={response}"
        );
        assert!(
            response.contains(r#""type":"message""#),
            "response={response}"
        );
        assert!(response.contains(r#""text":"ok""#), "response={response}");
        assert!(
            response.contains(r#""model":"service/model-a""#),
            "response={response}"
        );
    }

    #[test]
    fn chat_entry_translates_to_responses_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let (head, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected request"),
            };
            assert_eq!(head.path, "/v1/responses");
            let request: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(request["model"], "model-a");
            assert_eq!(request["instructions"], "系统提示");
            assert_eq!(request["input"][0]["content"][0]["text"], "你好");
            assert_eq!(request["max_output_tokens"], 16);
            assert_eq!(request["store"], false);
            assert_eq!(request["tools"][0]["name"], "read");
            let response = r#"{"id":"resp_chat_test","object":"response","model":"model-a","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"你好，我在"}]},{"type":"function_call","call_id":"call_7","name":"read","arguments":"{\"path\":\"a\"}"}],"usage":{"input_tokens":3,"output_tokens":2}}"#.as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(response);
            let _ = stream.flush();
        });

        let token = "chat-responses-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "opencode:profile:service/model-a".to_string(),
                client: "opencode".to_string(),
                service: "custom:service".to_string(),
                profile_id: "profile".to_string(),
                entry_protocol: "openai-chat".to_string(),
                exposed_model: "service/model-a".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = r#"{"model":"service/model-a","max_tokens":8,"messages":[{"role":"system","content":"系统提示"},{"role":"user","content":"你好"}],"tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}]}"#.as_bytes();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        let _ = client.write_all(head.as_bytes());
        let _ = client.write_all(request_body);
        let _ = client.flush();
        let mut response = String::new();
        let _ = client.read_to_string(&mut response);
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 200 OK"),
            "response={response}"
        );
        assert!(
            response.contains(r#""object":"chat.completion""#),
            "response={response}"
        );
        assert!(
            response.contains(r#""content":"你好，我在""#),
            "response={response}"
        );
        assert!(
            response.contains(r#""finish_reason":"tool_calls""#),
            "response={response}"
        );
        assert!(
            response.contains(r#""model":"service/model-a""#),
            "response={response}"
        );
    }
    #[test]
    fn request_profile_lists_structure_without_content() {
        let request = serde_json::json!({
            "model": "deepseek-v4.1-flash-1017",
            "max_tokens": 32000,
            "stream": true,
            "temperature": 0.3,
            "thinking": {"type": "adaptive"},
            "output_config": {"effort": "high"},
            "system": [{"type": "text", "text": "TOP SECRET SYSTEM PROMPT", "cache_control": {"type": "ephemeral"}}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "请检查这张截图 SECRET-USER-TEXT"}]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "SECRET-THOUGHT"},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.png"}}
                ]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                    {"type": "text", "text": "SECRET-TOOL-OUTPUT"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}}
                ]}]}
            ],
            "tools": [{"name": "Read", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "auto"}
        });
        let profile = describe_request_structure(&request);
        // 结构信息必须到位：块类型、角色计数、工具数量、采样参数。
        // 角色计数走 BTreeMap，顺序按角色名排序，保证同一请求永远同一行。
        assert!(
            profile.contains("messages=[3 roles=assistant:1/user:2]"),
            "{profile}"
        );
        for block in ["text", "thinking", "tool_use", "tool_result", "image"] {
            assert!(profile.contains(block), "{profile} missing {block}");
        }
        assert!(profile.contains("tools=[1 types=custom]"), "{profile}");
        assert!(profile.contains("tool_choice=auto"), "{profile}");
        assert!(profile.contains("thinking=adaptive"), "{profile}");
        assert!(profile.contains("output_config=effort:high"), "{profile}");
        assert!(profile.contains("temperature=0.3"), "{profile}");
        // system 的版本差异集中在块与 cache_control，形态要记，正文不记。
        assert!(
            profile.contains("system=[1 types=text cache_control=1]"),
            "{profile}"
        );
        // 正文一个字都不能出现。
        for secret in [
            "SECRET-USER-TEXT",
            "SECRET-TOOL-OUTPUT",
            "SECRET-THOUGHT",
            "TOP SECRET SYSTEM PROMPT",
            "AAAA",
        ] {
            assert!(!profile.contains(secret), "{profile} leaked {secret}");
        }
    }

    #[test]
    fn upstream_error_summary_keeps_shape_and_redacts_credentials() {
        let summarised = summarize_upstream_error(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.2.content.1: unexpected field `cache_control`; Authorization: Bearer sk-secret-value\nrequest id: req_vt_abc123"}}"#,
        );
        assert!(
            summarised.contains("upstream_body_withheld bytes="),
            "{summarised}"
        );
        assert!(!summarised.contains("cache_control"), "{summarised}");
        assert!(!summarised.contains("sk-secret-value"), "{summarised}");
    }

    #[test]
    fn upstream_not_found_payload_is_actionable_for_both_client_shapes() {
        let raw = r#"{"type":"error","error":{"type":"invalid_request_error","message":"接口路径不存在或不受支持","code":"VectorTide_invalid_api_endpoint"}}"#.as_bytes();
        let anthropic =
            upstream_not_found_payload("anthropic", "https://vectide.cn/v1/messages", 404, raw);
        let value: Value = serde_json::from_str(&anthropic).unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["error"]["code"], "himind_gateway_upstream_not_found");
        assert_eq!(
            value["error"]["upstream_url"],
            "https://vectide.cn/v1/messages"
        );
        assert_eq!(value["error"]["upstream_status"], 404);
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.contains("Base URL"), "{message}");
        assert!(
            !message.contains("VectorTide_invalid_api_endpoint"),
            "{message}"
        );
        assert!(message.contains("upstream_body_withheld"), "{message}");

        let openai = upstream_not_found_payload(
            "openai-chat",
            "https://api.example.com/v1/chat/completions",
            404,
            b"{}",
        );
        let value: Value = serde_json::from_str(&openai).unwrap();
        assert!(value.get("type").is_none());
        assert_eq!(value["error"]["code"], "himind_gateway_upstream_not_found");
    }

    #[test]
    fn upstream_skeleton_is_char_bounded_and_keeps_words() {
        let long = "messages.3.content.0.type must be one of text image".repeat(20);
        let skeleton = upstream_skeleton(&long, 80);
        assert!(skeleton.chars().count() <= 81, "{skeleton}");
        assert!(skeleton.contains("messages"), "{skeleton}");
        assert!(skeleton.contains("one of"), "{skeleton}");
        // 中文字符不能被按字节切断。
        let chinese = upstream_skeleton("不支持该字段：缓存控制", 600);
        assert!(chinese.contains("不支持该字段"), "{chinese}");
    }

    #[test]
    fn empty_content_in_request_wins_over_misleading_upstream_wording() {
        // Vector Tide 对空内容块的报错里会带 "type"/"content" 字样，老用户在
        // 线上看到的却是 tool_choice —— 因为旧实现只按上游文案匹配关键字。
        let request = serde_json::json!({
            "model": "model-a",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": ""}]}
            ]
        });
        assert!(request_has_empty_content(&request));
        assert_eq!(
            infer_unsupported_feature(
                &request,
                "消息 content 字段缺失或结构不合法：请检查 content 中每个块的 type，参考 tool_choice 文档"
            ),
            "empty_content"
        );
        // 请求本身没有空内容时，仍然按上游文案判断。
        let clean = serde_json::json!({
            "model": "model-a",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        });
        assert!(!request_has_empty_content(&clean));
        assert_eq!(
            infer_unsupported_feature(&clean, "tool_choice is not supported"),
            "tool_choice"
        );
        assert!(suggested_action_for_feature("empty_content").contains("自动摘除"));
    }

    #[test]
    fn generic_request_format_diagnostic_no_longer_gives_false_instruction() {
        assert!(!suggested_action_for_feature("request_format").contains("逐项移除"));
        assert!(suggested_action_for_feature("request_format").contains("参考编号"));
    }

    #[test]
    fn already_degraded_features_are_not_relisted_as_cause() {
        let request = serde_json::json!({
            "model": "model-a",
            "max_tokens": 32000,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        });
        // 上游只回泛化 400，且本次已经做了降级：必须标明"仍未定位"，
        // 而不是把 request_format 当成一个可以逐项排除的结论。
        let feature = infer_unsupported_feature_with_normalizations(
            &request,
            r#"{"error":{"message":"invalid request"}}"#,
            &[crate::app::ai_compatibility::NormalizationAction::Degrade],
        );
        assert!(feature.contains("request_format"), "{feature}");
        assert!(feature.contains("已降级"), "{feature}");
        // 没有降级动作时保持原样，避免把标签变得不可预测。
        assert_eq!(
            infer_unsupported_feature_with_normalizations(
                &request,
                r#"{"error":{"message":"invalid request"}}"#,
                &[]
            ),
            "request_format"
        );
        // 能定位到具体能力时，降级动作不参与判断。
        assert_eq!(
            infer_unsupported_feature_with_normalizations(
                &request,
                r#"{"error":{"message":"tool_choice is unsupported"}}"#,
                &[crate::app::ai_compatibility::NormalizationAction::Degrade]
            ),
            "tool_choice"
        );
        assert_eq!(
            describe_attempted_normalizations(&[
                crate::app::ai_compatibility::NormalizationAction::Degrade,
                crate::app::ai_compatibility::NormalizationAction::Degrade,
                crate::app::ai_compatibility::NormalizationAction::Translate,
            ]),
            "degradex2,translatex1"
        );
        assert_eq!(describe_attempted_normalizations(&[]), "none");
    }

    #[test]
    fn anthropic_tool_result_image_gets_specific_diagnostic_feature() {
        let request = serde_json::json!({
            "model": "model-a",
            "messages": [
                {"role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "AAAA"}}]
                }]}
            ]
        });
        assert_eq!(
            infer_unsupported_feature(&request, "tool result image is not supported"),
            "tool_result_image"
        );
        assert_eq!(
            infer_unsupported_feature(&request, "invalid request"),
            "request_format"
        );
    }

    #[test]
    fn generic_upstream_400_returns_safe_structured_diagnostic() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let rejected = br#"{"error":{"message":"tool_choice unsupported; Authorization: Bearer sk-secret-value; request id: req_vt_test_123","type":"invalid_request_error"}}"#;
            let head = format!(
                "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\nx-request-id: req_vt_header_456\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                rejected.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(rejected).unwrap();
            stream.flush().unwrap();
        });

        let token = "diagnostic-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "opencode:diagnostic".to_string(),
                client: "opencode".to_string(),
                service: "custom:diagnostic".to_string(),
                profile_id: String::new(),
                entry_protocol: "openai-responses".to_string(),
                exposed_model: "model-a".to_string(),
                models: vec!["model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-secret".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "model-a",
            "tool_choice": "auto",
            "tools": [{"type": "function", "name": "read", "parameters": {"type": "object"}}],
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(
            response.starts_with("HTTP/1.1 400 Bad Request"),
            "{response}"
        );
        assert!(response.contains(r#""code":"himind_gateway_compatibility_rejected""#));
        assert!(response.contains(r#""client":"opencode""#));
        assert!(response.contains(r#""provider":"openai_responses_limited""#));
        assert!(response.contains(r#""unsupported_feature":"tool_choice""#));
        assert!(response.contains(r#""request_id":"req_himind_"#));
        assert!(!response.contains("req_vt_header_456"));
        assert!(response.contains(r#""suggested_action""#));
        // 泛化 400 也要把两侧画像带出来，否则用户手里没有任何可定位的证据。
        assert!(response.contains("诊断："), "{response}");
        assert!(response.contains("request_id=req_himind_"), "{response}");
        // 上游把 "Authorization: Bearer sk-secret-value" 写进了错误原文，
        // 两个画像都必须先脱敏：响应体与日志里都不能出现它。
        assert!(!response.contains("sk-secret-value"), "{response}");
        assert!(!response.contains("upstream-secret"));
        assert!(!response.contains("Bearer sk-"));
    }
    #[test]
    fn responses_gateway_retries_transient_upstream_500_once() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_address = upstream.local_addr().unwrap();
        let upstream_thread = thread::spawn(move || {
            for attempt in 1..=2 {
                let (mut stream, _) = upstream.accept().unwrap();
                let _ = read_request(&mut stream).unwrap();
                let (status, body) = if attempt == 1 {
                    (
                        "500 Internal Server Error",
                        br#"{"error":{"type":"service_unavailable_error","message":"temporary upstream failure"}}"#.as_slice(),
                    )
                } else {
                    (
                        "200 OK",
                        br#"{"id":"resp-retry-test","object":"response","output":[],"usage":{"input_tokens":2,"output_tokens":1}}"#.as_slice(),
                    )
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                stream.flush().unwrap();
            }
        });

        let token = "retry-token".to_string();
        let resolver_token = token.clone();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new(move || {
            vec![GatewayBinding {
                id: "opencode:retry".to_string(),
                client: "opencode".to_string(),
                service: "custom:vector-tide".to_string(),
                profile_id: String::new(),
                entry_protocol: "openai-responses".to_string(),
                exposed_model: "service/model-a".to_string(),
                models: vec!["service/model-a".to_string()],
                default_model: "model-a".to_string(),
                upstream_model: "model-a".to_string(),
                is_default: true,
                protocol: "openai-responses".to_string(),
                base_url: format!("http://{upstream_address}"),
                api_key: "upstream-key".to_string(),
                token: resolver_token.clone(),
                allow_legacy_tokenless: false,
                platform_metered: false,
            }]
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "service/model-a",
            "stream": false,
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("resp-retry-test"), "{response}");
    }

    #[test]
    fn per_client_inflight_slots_are_bounded_and_released() {
        let client = format!("slot-test-{}", new_request_id());
        let mut slots = Vec::new();
        for _ in 0..MAX_INFLIGHT_PER_CLIENT {
            slots.push(acquire_request_slot(&client).expect("slot within limit"));
        }
        assert!(acquire_request_slot(&client).is_none(), "limit must hold");
        slots.pop();
        assert!(
            acquire_request_slot(&client).is_some(),
            "released slot must be reusable"
        );
    }

    #[test]
    fn invalid_provider_url_is_never_used_as_observation_identity() {
        let mut binding = binding("codex", "openai-responses", "FAKE_token");
        binding.base_url = "not-a-url?key=FAKE_query_secret".to_string();
        let (provider, protocol) = capability_provider_key(&binding);
        assert!(!provider.contains("FAKE_"));
        assert!(!crate::store::ai_capability_observations::valid_identity(
            &provider, &protocol
        ));
    }

    #[test]
    fn capability_learning_is_scoped_to_endpoint_protocol_and_model() {
        let mut route = binding("codex", "openai-responses", "secret");
        route.base_url = "https://vectide.cn/v1".into();
        let original = capability_observation_key(&route);
        route.base_url = "https://vectide.cn/another-api".into();
        assert_ne!(original, capability_observation_key(&route));
        route.base_url = "https://vectide.cn:8443/v1".into();
        assert_ne!(original, capability_observation_key(&route));
        route.base_url = "https://vectide.cn/v1".into();
        route.upstream_model.push_str("-another");
        assert_ne!(original, capability_observation_key(&route));
        route.protocol = "anthropic".into();
        assert_ne!(original, capability_observation_key(&route));
        assert!(!original.0.contains("secret"));
    }

    #[test]
    fn namespace_tools_round_trip_through_real_responses_and_chat_upstreams() {
        for protocol in ["openai-responses", "openai-chat"] {
            for streaming in [false, true] {
                let _scope = RequestScope::enter(Instant::now(), Duration::from_secs(10), 8);
                let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
                let address = upstream.local_addr().unwrap();
                let worker = thread::spawn(move || {
                    if protocol == "openai-responses" {
                        let (mut native, _) = upstream.accept().unwrap();
                        let RequestRead::Request(_, body) = read_request(&mut native).unwrap()
                        else {
                            panic!("native request required");
                        };
                        let sent: Value = serde_json::from_slice(&body).unwrap();
                        assert_eq!(sent["tools"][0]["type"], "namespace");
                        let rejection = r#"{"error":{"message":"Unsupported tool type: namespace","param":"tools[0].type"}}"#;
                        write!(native, "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{rejection}", rejection.len()).unwrap();
                    }
                    let (mut socket, _) = upstream.accept().unwrap();
                    let RequestRead::Request(_, body) = read_request(&mut socket).unwrap() else {
                        panic!("request required");
                    };
                    let sent: Value = serde_json::from_slice(&body).unwrap();
                    let name = if protocol == "openai-chat" {
                        &sent["tools"][0]["function"]["name"]
                    } else {
                        &sent["tools"][0]["name"]
                    };
                    assert_eq!(name, "files__read");
                    let call = json!({"type":"function_call","id":"fc_1","call_id":"original-call","name":"files__read","arguments":"{}"});
                    let reply = match (protocol, streaming) {
                        ("openai-chat", false) => json!({"id":"chat","choices":[{"message":{"role":"assistant","tool_calls":[{"id":"original-call","type":"function","function":{"name":"files__read","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}).to_string(),
                        ("openai-chat", true) => format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                            json!({"id":"chat","choices":[{"delta":{"tool_calls":[{"index":0,"id":"original-call","type":"function","function":{"name":"files__read","arguments":"{}"}}]}}]}),
                            json!({"id":"chat","choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
                        (_, false) => json!({"id":"response","output":[call]}).to_string(),
                        (_, true) => format!("data: {}\n\ndata: {}\n\n", json!({"type":"response.output_item.added","output_index":0,"item":call}),json!({"type":"response.completed","response":{"id":"response","output":[call]}})),
                    };
                    let content_type = if streaming {
                        "text/event-stream"
                    } else {
                        "application/json"
                    };
                    write!(socket,"HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",reply.len()).unwrap();
                });
                let mut route = binding("codex", protocol, "fake");
                route.base_url = format!("http://{address}/v1");
                route.entry_protocol = "openai-responses".into();
                let body = json!({"model":"m","stream":streaming,"input":"Read the file","tools":[{"type":"namespace","name":"files","tools":[{"type":"function","name":"read","parameters":{"type":"object"}}]}]}).to_string();
                let head = RequestHead {
                    method: "POST".into(),
                    path: "/v1/responses".into(),
                    headers: HashMap::new(),
                };
                let mut output = Vec::new();
                forward(
                    &mut output,
                    &route,
                    std::slice::from_ref(&route),
                    &head,
                    body.as_bytes(),
                    "openai-responses",
                    Instant::now(),
                )
                .unwrap();
                worker.join().unwrap();
                let reply = String::from_utf8(output).unwrap();
                assert!(
                    reply.starts_with("HTTP/1.1 200"),
                    "{protocol} {streaming}: {reply}"
                );
                assert!(
                    reply.contains("\"namespace\":\"files\""),
                    "{protocol} {streaming}: {reply}"
                );
                assert!(reply.contains("original-call"), "{reply}");
                assert!(!reply.contains("files__read"), "{reply}");
            }
        }
    }

    #[test]
    fn observed_fallbacks_predegrade_future_requests() {
        let _guard = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!(
            "himind-gateway-observed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let previous = std::env::var_os("HIMIND_AGENT_HOME");
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        persistence::initialize();
        persistence::flush_for_test();
        let destination = persistence::Destination::capture();
        persistence::prime_observations(destination.clone());
        persistence::flush_for_test();
        let scope = request_runtime::RequestScope::enter_with_destination(
            Instant::now(),
            Duration::from_secs(5),
            8,
            Arc::new(AtomicBool::new(false)),
            destination,
        );

        let mut binding = binding("codex", "openai-responses", "observed-token");
        binding.base_url = "https://vectide.cn/v1".to_string();
        let body = json!({
            "model": "m",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "x"}
            ]
        })
        .to_string();
        let (provider, protocol) = capability_observation_key(&binding);
        for _ in 0..2 {
            persistence::observation_success(&provider, &protocol, "tool_history");
        }
        persistence::flush_for_test();
        let (next, applied) = apply_observed_responses_fallbacks(&binding, body.as_bytes());
        assert_eq!(applied, vec!["tool_history"]);
        let mut other = binding.clone();
        other.base_url = "https://vectide.cn/another-api".to_string();
        let (unchanged, applied_elsewhere) =
            apply_observed_responses_fallbacks(&other, body.as_bytes());
        assert!(applied_elsewhere.is_empty());
        assert_eq!(unchanged, body.as_bytes());
        let next: Value = serde_json::from_slice(&next).unwrap();
        assert!(
            next["input"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item.get("type").and_then(Value::as_str) != Some("function_call")),
            "next={next}"
        );

        drop(scope);
        persistence::flush_for_test();
        match previous {
            Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
            None => std::env::remove_var("HIMIND_AGENT_HOME"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn translated_responses_chat_candidates_are_rebuilt_per_endpoint() {
        let matrix = crate::app::ai_compatibility::CapabilityMatrixV1::builtin();
        let client = matrix.client("codex").unwrap();
        let provider = matrix.provider("opencode_zen_chat").unwrap();
        let model_rule = matrix.model_rule("opencode_zen_chat", "backup-chat");
        let request = json!({
            "model": "primary-chat",
            "messages": [{"role":"user","content":"continue"}]
        });
        let normalized = crate::app::ai_compatibility::normalize_provider_request(
            &crate::store::ai_services::AIServiceProtocol::OpenaiChat,
            request,
            client,
            provider,
            model_rule,
        )
        .unwrap();
        assert_eq!(normalized.request["model"], "primary-chat");
        let mut candidate = binding("codex", "openai-chat", "candidate-token");
        candidate.base_url = "https://opencode.ai/zen/go/v1".to_string();
        candidate.upstream_model = "backup-chat".to_string();
        let rebuilt =
            normalize_compatibility_candidate(&candidate, "openai-chat", normalized.request)
                .unwrap();
        assert_eq!(rebuilt.request["model"], "backup-chat");
        assert_eq!(rebuilt.request["messages"][0]["content"], "continue");
    }

    #[test]
    fn route_health_identity_contains_no_api_key() {
        let binding = binding("codex", "openai-chat", "local-token");
        let identity = route_health_identity(&binding);
        assert_eq!(identity.len(), 70);
        assert!(identity.starts_with("route:"));
        let mut rotated = binding.clone();
        rotated.api_key = "rotated-secret".into();
        assert_ne!(identity, route_health_identity(&rotated));
        assert!(!identity.contains("real-secret"));
        assert!(!identity.contains("local-token"));
    }

    #[test]
    fn gateway_binding_debug_redacts_upstream_and_local_secrets() {
        let binding = binding("codex", "openai-responses", "local-token-secret");
        let debug = format!("{binding:?}");
        assert!(!debug.contains("real-secret"), "{debug}");
        assert!(!debug.contains("local-token-secret"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    #[test]
    fn request_ids_are_unique_and_thread_local() {
        let first = new_request_id();
        let second = new_request_id();
        assert_ne!(first, second);
        let _scope = RequestScope::enter(Instant::now(), REQUEST_TIMEOUT, 8);
        assert!(!current_request_id().is_empty());
        assert_eq!(current_request_id(), request_runtime::request_id());
        assert!(first.starts_with("req_himind_"));
    }

    #[test]
    fn route_candidates_are_ordered_filtered_and_limited_to_four() {
        let primary = binding("codex", "openai-chat", "route-limit-token");
        let mut candidates = Vec::new();
        for index in 0..6 {
            let mut candidate = primary.clone();
            candidate.id = format!("candidate-{index}");
            candidate.service = format!("custom:account-{index}");
            candidate.upstream_model = format!("model-{index}");
            candidate.exposed_model = "shared".to_string();
            candidate.default_model = candidate.upstream_model.clone();
            candidates.push(candidate);
        }
        let mut wrong_protocol = primary.clone();
        wrong_protocol.id = "wrong-protocol".to_string();
        wrong_protocol.protocol = "openai-responses".to_string();
        candidates.insert(2, wrong_protocol);

        let bounded = bounded_route_candidates(candidates, &primary, true);
        assert_eq!(bounded.len(), MAX_ROUTE_ATTEMPTS);
        assert_eq!(
            bounded
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["candidate-0", "candidate-1", "candidate-2", "candidate-3"]
        );
        assert!(bounded.iter().all(|item| item.protocol == "openai-chat"));
    }

    #[test]
    fn route_failover_treats_auth_rate_limit_and_transient_as_retryable() {
        for status in [401, 403, 408, 429, 500, 502, 503, 504] {
            assert!(route_status_is_retryable(status), "status={status}");
        }
        for status in [400, 404, 422] {
            assert!(!route_status_is_retryable(status), "status={status}");
        }
    }

    #[test]
    fn route_health_generation_protects_new_failure_from_old_success() {
        use crate::store::ai_route_health::{admit, is_healthy, Outcome};
        let binding = binding("codex", "openai-responses", "health-token");
        let key = route_health_identity(&binding);
        let old = admit(&key).unwrap();
        let failed = admit(&key).unwrap();
        failed.finish(Outcome::Failure(Duration::from_secs(30)));
        assert!(!old.finish(Outcome::Healthy));
        assert!(!is_healthy(&key));
    }

    fn assert_route_failover_for_status(status_line: &'static str, good_body: &'static str) {
        let bad = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_address = bad.local_addr().unwrap();
        let bad_thread = thread::spawn(move || {
            let (mut stream, _) = bad.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let body = br#"{"error":{"message":"primary unavailable"}}"#;
            let head = format!(
                "HTTP/1.1 {status_line}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.flush().unwrap();
        });
        let good = TcpListener::bind("127.0.0.1:0").unwrap();
        let good_address = good.local_addr().unwrap();
        let good_thread = thread::spawn(move || {
            let (mut stream, _) = good.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                good_body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(good_body.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let token = format!("failover-token-{}", new_request_id());
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new({
            let token = token.clone();
            move || {
                let mut primary = binding("codex", "openai-responses", &token);
                primary.id = "codex:profile:service/model-a:one:model-a".to_string();
                primary.base_url = format!("http://{bad_address}");
                let mut secondary = primary.clone();
                secondary.id = "codex:profile:service/model-a:two:model-a".to_string();
                secondary.base_url = format!("http://{good_address}");
                vec![primary, secondary]
            }
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "deepseek-v4-flash",
            "input": [{"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "hi"}
            ]}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        bad_thread.join().unwrap();
        good_thread.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains(good_body), "{response}");
    }

    #[test]
    fn translated_responses_chat_failover_rebuilds_payload_for_backup_candidate() {
        let bad = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_address = bad.local_addr().unwrap();
        let bad_thread = thread::spawn(move || {
            let (mut stream, _) = bad.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let body = br#"{"error":{"message":"primary unavailable"}}"#;
            write!(stream, "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), String::from_utf8_lossy(body)).unwrap();
        });
        let good = TcpListener::bind("127.0.0.1:0").unwrap();
        let good_address = good.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Value::Null));
        let seen_thread = Arc::clone(&seen);
        let good_thread = thread::spawn(move || {
            let (mut stream, _) = good.accept().unwrap();
            let (_, body) = match read_request(&mut stream).unwrap() {
                RequestRead::Request(head, body) => (head, body),
                _ => panic!("expected request"),
            };
            *seen_thread.lock().unwrap() = serde_json::from_slice(&body).unwrap();
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"backup ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n";
            write!(stream, "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", body.len(), body).unwrap();
        });
        let token = "translated-failover-token".to_string();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new({
            let token = token.clone();
            move || {
                let mut primary = binding("codex", "openai-chat", &token);
                primary.id = "codex:profile:shared:account-a:chat-primary".to_string();
                primary.service = "custom:account-a".to_string();
                primary.exposed_model = "shared".to_string();
                primary.default_model = "primary-chat".to_string();
                primary.upstream_model = "primary-chat".to_string();
                primary.base_url = format!("http://{bad_address}");
                let mut backup = binding("codex", "openai-chat", &token);
                backup.id = "codex:profile:shared:account-b:chat-backup".to_string();
                backup.service = "custom:account-b".to_string();
                backup.exposed_model = "shared".to_string();
                backup.default_model = "backup-chat".to_string();
                backup.upstream_model = "backup-chat".to_string();
                backup.base_url = format!("http://{good_address}");
                vec![primary, backup]
            }
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "shared",
            "stream": true,
            "input": [{"type":"message","role":"user","content":[{"type":"input_text","text":"continue"}]}]
        }).to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        write!(client, "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{request_body}", request_body.len()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        bad_thread.join().unwrap();
        good_thread.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.contains("response.completed"), "{response}");
        assert!(!response.contains("event: error"), "{response}");
        let seen = seen.lock().unwrap();
        assert_eq!(seen["model"], "backup-chat", "backup request={seen}");
        assert_eq!(seen["messages"][0]["content"], "continue");
    }

    #[test]
    fn route_failover_handles_403() {
        assert_route_failover_for_status(
            "403 Forbidden",
            r#"{"id":"resp-failover-403","object":"response","output":[],"usage":{"input_tokens":2,"output_tokens":1}}"#,
        );
    }

    #[test]
    fn route_failover_handles_429() {
        assert_route_failover_for_status(
            "429 Too Many Requests",
            r#"{"id":"resp-failover-429","object":"response","output":[],"usage":{"input_tokens":2,"output_tokens":1}}"#,
        );
    }

    #[test]
    fn same_request_route_failover_skips_failed_primary() {
        let bad = TcpListener::bind("127.0.0.1:0").unwrap();
        let bad_address = bad.local_addr().unwrap();
        let bad_thread = thread::spawn(move || {
            let (mut stream, _) = bad.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let body = br#"{"error":{"message":"primary down"}}"#;
            let head = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.flush().unwrap();
        });
        let good = TcpListener::bind("127.0.0.1:0").unwrap();
        let good_address = good.local_addr().unwrap();
        let good_thread = thread::spawn(move || {
            let (mut stream, _) = good.accept().unwrap();
            let _ = read_request(&mut stream).unwrap();
            let body = br#"{"id":"resp-failover","object":"response","output":[],"usage":{"input_tokens":2,"output_tokens":1}}"#;
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
            stream.flush().unwrap();
        });

        let token = "failover-token".to_string();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new({
            let token = token.clone();
            move || {
                let mut primary = binding("codex", "openai-responses", &token);
                primary.id = "codex:profile:service/model-a:one:model-a".to_string();
                primary.base_url = format!("http://{bad_address}");
                let mut secondary = primary.clone();
                secondary.id = "codex:profile:service/model-a:two:model-a".to_string();
                secondary.base_url = format!("http://{good_address}");
                vec![primary, secondary]
            }
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "deepseek-v4-flash",
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        bad_thread.join().unwrap();
        good_thread.join().unwrap();
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("resp-failover"), "{response}");
    }

    #[test]
    fn native_responses_stream_sanitizes_reasoning_tags_end_to_end() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
        let upstream_seen = seen.clone();
        let upstream_thread = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            if let Ok(RequestRead::Request(_, body)) = read_request(&mut stream) {
                *upstream_seen.lock().unwrap() = body;
            }
            let body = concat!(
                r#"data: {"type":"response.output_text.delta","delta":"ok</thou"}"#,
                "\n\n",
                r#"data: {"type":"response.output_text.delta","delta":"ght>done"}"#,
                "\n\n",
                r#"data: {"type":"response.completed","response":{"id":"resp-native","object":"response","status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"okdone</thought>"}]}]}}"#,
                "\n\n",
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
            stream.flush().unwrap();
        });

        let token = "native-stream-token".to_string();
        let resolver: Box<dyn Fn() -> Vec<GatewayBinding> + Send + Sync> = Box::new({
            let token = token.clone();
            move || {
                let mut binding = binding("codex", "openai-responses", &token);
                binding.base_url = format!("http://{address}");
                vec![binding]
            }
        });
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(resolver())), false).unwrap();
        let request_body = json!({
            "model": "deepseek-v4-flash",
            "input": [
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "before"}
                ]},
                {"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": "prior</thought></thought>"}
                ]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "hi"}
                ]}
            ],
            "stream": true
        })
        .to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        let head = format!(
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {token}\r\ncontent-type: application/json\r\naccept: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            request_body.len()
        );
        client.write_all(head.as_bytes()).unwrap();
        client.write_all(request_body.as_bytes()).unwrap();
        client.flush().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        gateway.stop();
        upstream_thread.join().unwrap();

        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        assert!(response.contains("event-stream"), "{response}");
        assert!(!response.contains("</thought>"), "{response}");
        assert!(!response.contains("</think>"), "{response}");
        assert!(response.contains(r#""delta":"ok""#), "{response}");
        assert!(response.contains(r#""delta":"done""#), "{response}");
        assert!(response.contains(r#""text":"okdone""#), "{response}");

        let upstream_request = String::from_utf8_lossy(&seen.lock().unwrap()).to_string();
        assert!(
            !upstream_request.contains("</thought>"),
            "{upstream_request}"
        );
        assert!(
            upstream_request.contains(r#""role":"assistant""#),
            "{upstream_request}"
        );
    }

    #[test]
    fn translated_send_helper_retries_transient_500_once() {
        let _scope = RequestScope::enter(Instant::now(), REQUEST_TIMEOUT, 8);
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let thread = thread::spawn(move || {
            for attempt in 1..=2 {
                let (mut stream, _) = upstream.accept().unwrap();
                let _ = read_request(&mut stream).unwrap();
                let (status, body) = if attempt == 1 {
                    ("500 Internal Server Error", "temporary")
                } else {
                    ("200 OK", "ok")
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let url = format!("http://{address}/v1/chat/completions");
        let mut send = || send_request(client.post(&url).body("{}"));
        let binding = binding("codex", "openai-chat", "retry-token");
        let response = send_with_transient_retry(&binding, &mut send).unwrap();
        let status = response.status();
        let body = response.text().unwrap();
        thread.join().unwrap();
        assert_eq!(status, reqwest::StatusCode::OK);
        assert_eq!(body, "ok");
    }

    #[test]
    fn responses_dialect_removes_only_reasoning_history_before_retry() {
        let _scope = RequestScope::enter(Instant::now(), REQUEST_TIMEOUT, 8);
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let seen_thread = Arc::clone(&seen);
        let worker = thread::spawn(move || {
            for attempt in 1..=2 {
                let (mut socket, _) = upstream.accept().unwrap();
                let (_, body) = match read_request(&mut socket).unwrap() {
                    RequestRead::Request(head, body) => (head, body),
                    _ => panic!("expected request"),
                };
                seen_thread
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap());
                let (status, response) = if attempt == 1 {
                    (
                        "400 Bad Request",
                        r#"{"error":{"message":"Unsupported reasoning item in input"}}"#,
                    )
                } else {
                    ("200 OK", r#"{"ok":true}"#)
                };
                write!(socket, "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response}", response.len()).unwrap();
            }
        });
        let body = json!({
            "model": "m",
            "reasoning": {"effort": "medium"},
            "include": ["reasoning.encrypted_content"],
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "brief"}]},
                {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "ok"}
            ],
            "tools": [{"type": "function", "name": "read", "parameters": {"type": "object"}}],
            "tool_choice": "auto"
        }).to_string();
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let url = format!("http://{address}/v1/responses");
        let mut send = |payload: &[u8]| send_request(client.post(&url).body(payload.to_vec()));
        let binding = binding("codex", "openai-responses", "reasoning-token");
        let outcome =
            send_responses_with_compatibility_fallback(&binding, body.as_bytes(), &mut send)
                .unwrap();
        assert_eq!(outcome.response.status(), reqwest::StatusCode::OK);
        assert_eq!(outcome.applied, vec!["reasoning_history"]);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["input"][1]["type"], "reasoning");
        assert!(seen[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["type"] != "reasoning"));
        assert!(seen[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "function_call"));
        assert!(seen[1]["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["type"] == "function_call_output"));
        assert_eq!(seen[1]["reasoning"]["effort"], "medium");
        worker.join().unwrap();
    }

    #[test]
    fn generic_400_preserves_tools_media_and_history_without_retry() {
        let _scope = RequestScope::enter(Instant::now(), REQUEST_TIMEOUT, 8);
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let seen_thread = Arc::clone(&seen);
        let thread = thread::spawn(move || {
            for _ in 0..1 {
                let (mut stream, _) = upstream.accept().unwrap();
                let (_, body) = match read_request(&mut stream).unwrap() {
                    RequestRead::Request(head, body) => (head, body),
                    _ => panic!("expected request"),
                };
                seen_thread.lock().unwrap().push(body);
                let (status, response) = ("400 Bad Request", r#"{"error":{"message":"bad"}}"#);
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    response.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(response.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let body = json!({
            "model": "m",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "c1", "name": "view_image", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": [
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}
                ]}
            ],
            "tools": [
                {"type": "function", "name": "read", "parameters": {"type": "object"}},
                {"type": "web_search"}
            ]
        })
        .to_string();

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let url = format!("http://{address}/v1/responses");
        let mut send = |payload: &[u8]| send_request(client.post(&url).body(payload.to_vec()));
        let binding = binding("codex", "openai-responses", "fallback-token");
        let outcome =
            send_responses_with_compatibility_fallback(&binding, body.as_bytes(), &mut send)
                .unwrap();
        assert_eq!(outcome.response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert!(outcome.applied.is_empty());
        assert!(outcome.body.is_none());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "attempt count");
        assert_eq!(seen[0], body.as_bytes());
        thread.join().unwrap();
    }
    // Real TCP upstream fixture: each request is counted; EOF/truncation never replays.
    fn remediation_exchange(
        entry: &str,
        protocol: &str,
        status: u16,
        body: Vec<u8>,
        declared: usize,
        sse: bool,
    ) -> String {
        remediation_exchange_chunks(entry, protocol, status, body, declared, sse, 0)
    }

    fn remediation_exchange_chunks(
        entry: &str,
        protocol: &str,
        status: u16,
        body: Vec<u8>,
        declared: usize,
        sse: bool,
        chunk_size: usize,
    ) -> String {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = upstream.local_addr().unwrap();
        let worker = thread::spawn(move || {
            // Error statuses may use the pre-body transient retry (never body replay).
            upstream.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut count = 0;
            while Instant::now() < deadline {
                let (mut socket, _) = match upstream.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                count += 1;
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let _ = read_request(&mut socket).unwrap();
                let ct = if sse {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                if body == b"BAD_CHUNK" {
                    write!(socket, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\nZZZ\r\ninvalid\r\n").unwrap();
                    break;
                }
                write!(socket,"HTTP/1.1 {status} Test\r\ncontent-type: {ct}\r\ncontent-length: {declared}\r\nconnection: close\r\n\r\n").unwrap();
                if body == b"TIMEOUT" {
                    thread::sleep(Duration::from_millis(250));
                } else {
                    for part in body.chunks(if chunk_size == 0 {
                        body.len().max(1)
                    } else {
                        chunk_size
                    }) {
                        if socket.write_all(part).and_then(|_| socket.flush()).is_err() {
                            break;
                        }
                        if chunk_size != 0 {
                            thread::sleep(Duration::from_millis(1));
                        }
                    }
                }
                if status == 200 {
                    break;
                }
            }
            count
        });
        let mut b = binding("remediation", protocol, "local-fixture-token");
        b.entry_protocol = entry.to_string();
        b.exposed_model = "model-a".into();
        b.models = vec!["model-a".into()];
        b.default_model = "model-a".into();
        b.upstream_model = "model-a".into();
        b.base_url = format!("http://{address}");
        b.api_key = "FAKE_BEARER_unpatterned_secret".into();
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(vec![b.clone()])), false).unwrap();
        let path = match entry {
            "anthropic" => "/v1/messages",
            "openai-responses" => "/v1/responses",
            _ => "/v1/chat/completions",
        };
        let request = json!({"model":"model-a","messages":[{"role":"user","content":"hi"}],"input":"hi","max_tokens":8,"stream":sse}).to_string();
        let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(client,"POST {path} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer local-fixture-token\r\nx-api-key: local-fixture-token\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{request}",request.len()).unwrap();
        let mut result = String::new();
        client.read_to_string(&mut result).unwrap();
        gateway.stop();
        let count = worker.join().unwrap();
        persistence::flush_for_test();
        let (records, _) = local_usage::read_all().unwrap();
        let record = records
            .iter()
            .rev()
            .find(|r| r.client == "remediation")
            .expect("real gateway usage record");
        assert!(!record.request_id.is_empty());
        let failed = status != 200
            || result.is_empty()
            || result.starts_with("HTTP/1.1 502")
            || result.contains("event: error");
        if result.is_empty() {
            // EOF is not success. The original whole-request budget forbids a
            // fresh error response after expiry; require the matching facts.
            let traces = std::fs::read_to_string(
                crate::store::paths::agent_home().join("logs/ai-gateway-traces.jsonl"),
            )
            .unwrap();
            let trace = traces
                .lines()
                .rev()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .find(|value| value["trace"]["request_id"] == record.request_id)
                .unwrap()["trace"]
                .clone();
            assert_eq!(trace["outcome"], "deadline");
            assert_eq!(trace["last_upstream_status"], status);
            assert_eq!(trace["downstream"]["bytes_accepted"], 0);
            assert_eq!(trace["downstream"]["failure"]["operation"], "prepare");
            assert_eq!(trace["downstream"]["failure"]["kind"], "timeout");
            assert_eq!(trace["attempts"].as_array().unwrap().len(), 1);
        }
        assert_eq!(record.status, if failed { "failure" } else { "success" });
        if failed {
            assert!(
                record.usage_unreported,
                "incomplete usage must not be complete"
            );
        } else if !sse {
            assert!(!record.usage_unreported);
            assert_eq!(record.input_tokens, 3);
            assert_eq!(record.output_tokens, 1);
        }
        for relative in [
            "logs/ai-gateway-events.jsonl",
            "logs/ai-gateway-traces.jsonl",
            "data/ai-usage-local.jsonl",
        ] {
            let captured =
                std::fs::read_to_string(crate::store::paths::agent_home().join(relative))
                    .unwrap_or_default();
            assert!(!captured.contains("FAKE_BEARER_unpatterned_secret"));
            assert!(!captured.contains("FAKE_XAPI_unpatterned_secret"));
        }
        if status == 200 {
            assert_eq!(count, 1, "body failure must not replay");
        }
        result
    }
    #[test]
    fn remediation_error_matrix_real_loopback() {
        for (entry, protocol) in [
            ("openai-chat", "openai-chat"),
            ("openai-responses", "openai-responses"),
            ("anthropic", "anthropic"),
            ("anthropic", "openai-chat"),
            ("anthropic", "openai-responses"),
            ("openai-responses", "openai-chat"),
            ("openai-chat", "openai-responses"),
        ] {
            for status in [401, 403, 500] {
                let body=format!("<html>Bearer FAKE_BEARER_unpatterned_secret x-api-key FAKE_XAPI_unpatterned_secret {}</html>","x".repeat(ERROR_BODY_LIMIT+10)).into_bytes();
                let result =
                    remediation_exchange(entry, protocol, status, body.clone(), body.len(), false);
                assert!(!result.contains("FAKE_"), "{entry}/{protocol}/{status}");
                assert!(result.contains("request_id"), "{result}");
                assert!(result.contains("himind_gateway_"), "{result}");
                assert!(result.len() < 4096, "public error must be bounded");
            }
        }
    }
    #[test]
    fn remediation_body_truncated_and_complete_real_loopback() {
        let raw = br#"{"choices":[],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#.to_vec();
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            raw.clone(),
            raw.len() + 40,
            false,
        );
        assert!(result.starts_with("HTTP/1.1 502"), "{result}");
        assert!(
            result.contains("truncated") || result.contains("upstream_io"),
            "{result}"
        );
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            raw.clone(),
            raw.len(),
            false,
        );
        assert!(result.starts_with("HTTP/1.1 200"), "{result}");
    }
    #[test]
    fn remediation_stream_boundaries_real_loopback() {
        for (entry, protocol) in [
            ("openai-chat", "openai-chat"),
            ("anthropic", "openai-chat"),
            ("openai-responses", "openai-chat"),
            ("anthropic", "openai-responses"),
            ("openai-chat", "openai-responses"),
        ] {
            let first = if protocol == "openai-chat" {
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n"
            } else {
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\",\"output\":[]}}\n\n"
            };
            let result = remediation_exchange(
                entry,
                protocol,
                200,
                first.as_bytes().to_vec(),
                first.len() + 100,
                true,
            );
            assert!(
                result.contains("event: error"),
                "{entry}/{protocol}: {result}"
            );
            assert!(
                !result.contains("response.completed") && !result.contains("message_stop"),
                "must not synthesize completion: {result}"
            );
            let result = remediation_exchange(entry, protocol, 200, b"data: {".to_vec(), 100, true);
            assert!(result.starts_with("HTTP/1.1 502"), "{result}");
            let error = b"data: {\"type\":\"error\",\"error\":{\"message\":\"Bearer FAKE_BEARER_unpatterned_secret x-api-key FAKE_XAPI_unpatterned_secret\"}}\n\n";
            let result =
                remediation_exchange(entry, protocol, 200, error.to_vec(), error.len(), true);
            assert!(
                result.starts_with("HTTP/1.1 502") && !result.contains("FAKE_"),
                "{result}"
            );
        }
        let full = b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n";
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            full.to_vec(),
            full.len(),
            true,
        );
        assert!(
            result.contains("[DONE]") && !result.contains("event: error"),
            "{result}"
        );
        persistence::flush_for_test();
        let (records, _) = local_usage::read_all().unwrap();
        let record = records
            .iter()
            .rev()
            .find(|r| r.client == "remediation")
            .unwrap();
        assert_eq!(record.status, "success");
        assert!(!record.usage_unreported);
        assert_eq!(record.input_tokens, 3);

        let finish_without_done = b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n";
        let result = remediation_exchange(
            "openai-responses",
            "openai-chat",
            200,
            finish_without_done.to_vec(),
            finish_without_done.len(),
            true,
        );
        assert!(result.starts_with("HTTP/1.1 200"), "{result}");
        assert!(result.contains("response.completed"), "{result}");
        assert!(!result.contains("event: error"), "{result}");

        let unfinished_finish =
            b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n";
        let result = remediation_exchange(
            "openai-responses",
            "openai-chat",
            200,
            unfinished_finish.to_vec(),
            unfinished_finish.len(),
            true,
        );
        assert!(result.contains("event: error"), "{result}");
        assert!(!result.contains("response.completed"), "{result}");
    }
    #[test]
    fn remediation_stream_multidata_error_no_leak() {
        let _env = crate::store::paths::test_env_lock();
        let root = std::env::temp_dir().join(format!(
            "gateway-multidata-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        struct Restore {
            previous: Option<std::ffi::OsString>,
            root: std::path::PathBuf,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                persistence::flush_for_test();
                match self.previous.take() {
                    Some(value) => std::env::set_var("HIMIND_AGENT_HOME", value),
                    None => std::env::remove_var("HIMIND_AGENT_HOME"),
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
        let _restore = Restore {
            previous: std::env::var_os("HIMIND_AGENT_HOME"),
            root: root.clone(),
        };
        std::env::set_var("HIMIND_AGENT_HOME", &root);
        for (entry, protocol) in [
            ("openai-chat", "openai-chat"),
            ("openai-responses", "openai-responses"),
            ("anthropic", "anthropic"),
            ("anthropic", "openai-chat"),
            ("openai-responses", "openai-chat"),
            ("anthropic", "openai-responses"),
            ("openai-chat", "openai-responses"),
        ] {
            let normal = match protocol {
                "openai-chat" => "data: {\"choices\":[],\ndata: \"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n",
                "anthropic" => "data: {\"type\":\"message_start\",\ndata: \"message\":{\"id\":\"r\",\"usage\":{\"input_tokens\":3},\"content\":[]}}\n\n",
                _ => "data: {\"type\":\"response.created\",\ndata: \"response\":{\"id\":\"r\",\"output\":[]}}\n\n",
            };
            for newline in ["\n", "\r\n"] {
                for prefix in ["", normal] {
                    for chunk_size in [0, 7] {
                        for ended in [true, false] {
                            let error = "data: {\"error\":\ndata: {\"message\":\"FAKE_BEARER_unpatterned_secret\"}}";
                            let body =
                                format!("{prefix}{error}{}", if ended { "\n\n" } else { "\n" })
                                    .replace('\n', newline)
                                    .into_bytes();
                            let result = remediation_exchange_chunks(
                                entry,
                                protocol,
                                200,
                                body.clone(),
                                body.len(),
                                true,
                                chunk_size,
                            );
                            for secret in [
                                "FAKE_BEARER_unpatterned_secret",
                                "unpatterned_secret",
                                "FAKE_BEARER",
                                "\"message\":\"FAKE",
                            ] {
                                assert!(
                                    !result.contains(secret),
                                    "response leaked {entry}/{protocol}"
                                );
                            }
                            assert!(
                                result.contains("request_id") && result.contains("himind_gateway_"),
                                "{result}"
                            );
                            assert!(
                                if prefix.is_empty() {
                                    result.starts_with("HTTP/1.1 502")
                                } else {
                                    result.contains("event: error")
                                },
                                "{result}"
                            );
                        }
                    }
                }
            }
            // A valid multiline event is not discarded: terminal events and usage
            // remain visible to both native relays and line-oriented translators.
            let terminal = match protocol {
                "openai-chat" => "data: [DONE]\n\n",
                "anthropic" => "data: {\"type\":\"message_stop\"}\n\n",
                _ => "data: {\"type\":\"response.completed\",\ndata: \"response\":{\"id\":\"r\",\"output\":[],\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n",
            };
            let body = format!("{normal}{terminal}").into_bytes();
            let result = remediation_exchange_chunks(
                entry,
                protocol,
                200,
                body.clone(),
                body.len(),
                true,
                7,
            );
            assert!(
                result.starts_with("HTTP/1.1 200") && !result.contains("event: error"),
                "{entry}/{protocol}: {result}"
            );
        }
        let oversized = format!(
            "data: {{\"error\":\n{}",
            "data:  \n".repeat(SSE_LINE_LIMIT / 8 + 1)
        );
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            oversized.as_bytes().to_vec(),
            oversized.len(),
            true,
        );
        assert!(
            result.starts_with("HTTP/1.1 502") && result.contains("response_too_large"),
            "{result}"
        );
        // Seven protocol pairs, sixteen failures and one success per pair,
        // plus the oversized event: never satisfy this from ambient old logs.
        const REQUESTS: usize = 7 * (16 + 1) + 1;
        const FAILURES: usize = 7 * 16 + 1;
        let until = Instant::now() + Duration::from_secs(2);
        let trace_text = loop {
            persistence::flush_for_test();
            let text = std::fs::read_to_string(root.join("logs/ai-gateway-traces.jsonl"))
                .unwrap_or_default();
            if text.lines().count() >= REQUESTS {
                break text;
            }
            assert!(
                Instant::now() < until,
                "missing request finalization traces"
            );
            thread::sleep(Duration::from_millis(5));
        };
        let event_text = std::fs::read_to_string(root.join("logs/ai-gateway-events.jsonl"))
            .expect("actual captured gateway events");
        let usage_text = std::fs::read_to_string(root.join("data/ai-usage-local.jsonl"))
            .expect("actual captured gateway usage");
        for text in [&trace_text, &event_text, &usage_text] {
            for secret in [
                "FAKE_BEARER_unpatterned_secret",
                "unpatterned_secret",
                "FAKE_BEARER",
                "FAKE_XAPI",
                "local-fixture-token",
            ] {
                assert!(
                    !text.contains(secret),
                    "captured sink leaked secret fragment"
                );
            }
        }
        let (records, skipped) = local_usage::read_all().unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(records.len(), REQUESTS);
        let usage_by_id: std::collections::HashMap<_, _> = records
            .iter()
            .map(|record| (record.request_id.as_str(), record))
            .collect();
        assert_eq!(usage_by_id.len(), REQUESTS);
        let failed_ids: std::collections::HashSet<_> = records
            .iter()
            .filter(|record| record.status == "failure")
            .map(|record| record.request_id.as_str())
            .collect();
        assert_eq!(failed_ids.len(), FAILURES);
        for record in &records {
            assert_eq!(record.client, "remediation");
            assert!(record.stream);
            assert_eq!(record.usage_unreported, record.status == "failure");
        }
        let mut traced_ids = std::collections::HashSet::new();
        for line in trace_text.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            let trace = &row["trace"];
            assert_eq!(trace["schema"], 1);
            let id = trace["request_id"].as_str().unwrap();
            assert!(id.starts_with("req_himind_"));
            assert!(traced_ids.insert(id.to_string()), "duplicate request trace");
            let record = usage_by_id.get(id).expect("trace has matching usage");
            let failed = record.status == "failure";
            assert_eq!(trace["status"], if failed { 502 } else { 200 });
            assert_eq!(
                trace["outcome"],
                if failed { "rejected" } else { "completed" }
            );
            assert_eq!(trace["last_upstream_status"], 200);
            assert_eq!(trace["attempts"].as_array().unwrap().len(), 1);
        }
        assert_eq!(traced_ids.len(), REQUESTS);
        let mut event_ids = std::collections::HashSet::new();
        for line in event_text.lines() {
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["schema"], 1);
            let id = row["request_id"].as_str().unwrap();
            assert!(failed_ids.contains(id), "event has matching failed usage");
            assert!(
                event_ids.insert(id.to_string()),
                "duplicate transport event"
            );
            assert_eq!(row["event"]["code"], "transport_outcome");
            assert_eq!(row["event"]["client_io"], false);
            assert!(row["event"]["response_started"].is_boolean());
        }
        assert_eq!(event_ids.len(), FAILURES);
    }

    #[test]
    fn remediation_body_limit_and_timeout_real_loopback() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = upstream.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let _ = read_request(&mut s);
            write!(s, "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n").unwrap();
            thread::sleep(Duration::from_millis(200));
        });
        let response = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(80))
            .build()
            .unwrap()
            .get(format!("http://{addr}"))
            .send()
            .unwrap();
        assert_eq!(
            read_success_body(response).unwrap_err(),
            BodyFailure::Timeout
        );
        worker.join().unwrap();
        struct RestoreTimeout(u64);
        impl Drop for RestoreTimeout {
            fn drop(&mut self) {
                TEST_UPSTREAM_TIMEOUT_MS.store(self.0, Ordering::SeqCst);
            }
        }
        // Restore even when an assertion in the real exchange unwinds.
        let timeout = RestoreTimeout(TEST_UPSTREAM_TIMEOUT_MS.swap(80, Ordering::SeqCst));
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            b"TIMEOUT".to_vec(),
            100,
            false,
        );
        drop(timeout);
        assert!(
            result.is_empty(),
            "expired original budget cannot authorize fresh error output: {result}"
        );
        let raw = vec![b' '; RESPONSE_BODY_LIMIT + 1];
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            raw.clone(),
            raw.len(),
            false,
        );
        assert!(result.contains("response_too_large"), "{result}");
        let result = remediation_exchange(
            "openai-chat",
            "openai-chat",
            200,
            b"BAD_CHUNK".to_vec(),
            100,
            false,
        );
        assert!(
            result.starts_with("HTTP/1.1 502") && result.contains("upstream_io"),
            "{result}"
        );
        assert_eq!(
            classify_read_error(&std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "fake secret"
            )),
            BodyFailure::Io
        );
    }
    fn guarded_denials(cases: Vec<(String, u16, &'static str)>) {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        upstream.set_nonblocking(true).unwrap();
        let mut configured = binding("guard-fixture", "openai-chat", "guard-private-token");
        configured.base_url = format!("http://{}", upstream.local_addr().unwrap());
        let resolutions = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&resolutions);
        let mut gateway = InferenceGateway::start(
            Some(0),
            Box::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(vec![configured.clone()])
            }),
            false,
        )
        .unwrap();
        for (request, status, code) in cases {
            let request = request.replace("{port}", &gateway.port().to_string());
            let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            client.write_all(request.as_bytes()).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let mut bytes = Vec::new();
            let read = client.read_to_end(&mut bytes);
            if let Err(error) = read {
                assert!(
                    error.kind() == std::io::ErrorKind::ConnectionReset && !bytes.is_empty(),
                    "{error}"
                );
            }
            let response = String::from_utf8(bytes).unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status} ")),
                "{response}"
            );
            assert!(response.contains(code), "{response}");
            assert!(!response.contains("100 Continue"));
            assert!(!response.contains("guard-private-token"));
            assert!(!response.contains("guard-private-query"));
            let payload: Value =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert!(payload["error"]["request_id"]
                .as_str()
                .unwrap()
                .starts_with("req_himind_"));
            assert_eq!(resolutions.load(Ordering::SeqCst), 0);
            assert_eq!(
                upstream.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
        gateway.stop();
    }

    #[test]
    fn request_guard_browser_and_host_attacks_never_resolve_or_reach_upstream() {
        let mut cases = Vec::new();
        for path in [
            "/v1/models",
            "/v1/responses",
            "/v1/chat/completions",
            "/v1/messages",
        ] {
            let method = if path.ends_with("models") {
                "GET"
            } else {
                "POST"
            };
            for (host, extra, code) in [
                ("evil.test:{port}", "", "himind_gateway_invalid_host"),
                ("localhost.evil:{port}", "", "himind_gateway_invalid_host"),
                ("evil.localhost:{port}", "", "himind_gateway_invalid_host"),
                ("localhost:1", "", "himind_gateway_invalid_host"),
                (
                    "localhost:{port}",
                    "origin: https://foreign.invalid?guard-private-query\r\n",
                    "himind_gateway_origin_forbidden",
                ),
                (
                    "localhost:{port}",
                    "origin: null\r\n",
                    "himind_gateway_origin_forbidden",
                ),
                (
                    "localhost:{port}",
                    "origin: http://localhost:1\r\n",
                    "himind_gateway_origin_forbidden",
                ),
                (
                    "localhost:{port}",
                    "sec-fetch-site: cross-site\r\n",
                    "himind_gateway_origin_forbidden",
                ),
                (
                    "localhost:{port}",
                    "sec-fetch-mode: no-cors\r\n",
                    "himind_gateway_origin_forbidden",
                ),
            ] {
                cases.push((format!("{method} {path} HTTP/1.1\r\nhost: {host}\r\nauthorization: Bearer guard-private-token\r\ncontent-type: application/json\r\ncontent-length: 2\r\n{extra}\r\n{{}}"), 403, code));
            }
        }
        guarded_denials(cases);
    }

    #[test]
    fn request_guard_simple_posts_framing_and_expectations_fail_before_body_or_resolution() {
        let mut cases = Vec::new();
        for media_type in [
            "text/plain",
            "application/x-www-form-urlencoded",
            "multipart/form-data; boundary=x",
        ] {
            cases.push((format!("POST /v1/responses HTTP/1.1\r\nhost: localhost:{{port}}\r\ncontent-type: {media_type}\r\ncontent-length: 2\r\nexpect: 100-continue\r\n\r\n"), 415, "himind_gateway_json_required"));
        }
        let base = "POST /v1/responses HTTP/1.1\r\nhost: localhost:{port}\r\ncontent-type: application/json\r\n";
        for (extra, status, code) in [
            (
                "content-length: 2\r\norigin: null\r\nexpect: 100-continue\r\n\r\n",
                403,
                "himind_gateway_origin_forbidden",
            ),
            ("\r\n", 411, "himind_gateway_content_length_required"),
            (
                "content-length: -1\r\n\r\n",
                400,
                "himind_gateway_invalid_request",
            ),
            (
                "content-length: 9999999999999999999999999999999999999999\r\n\r\n",
                400,
                "himind_gateway_invalid_request",
            ),
            (
                "content-length: 2\r\ncontent-length: 2\r\n\r\n",
                400,
                "himind_gateway_invalid_request",
            ),
            (
                "content-length: 2\r\ntransfer-encoding: chunked\r\n\r\n",
                400,
                "himind_gateway_transfer_encoding_unsupported",
            ),
            (
                "content-length: 2\r\nhost: evil.test\r\n\r\n",
                400,
                "himind_gateway_invalid_request",
            ),
            (
                "content-length: 2\r\nexpect: something-else\r\n\r\n",
                417,
                "himind_gateway_expectation_unsupported",
            ),
            (
                "content-length: 10\r\n\r\n{}",
                400,
                "himind_gateway_invalid_request",
            ),
        ] {
            cases.push((format!("{base}{extra}"), status, code));
        }
        cases.push((
            "GET /v1/responses HTTP/1.1\r\nhost: localhost:{port}\r\n\r\n".into(),
            405,
            "himind_gateway_method_not_allowed",
        ));
        cases.push((
            "OPTIONS /v1/models HTTP/1.1\r\nhost: localhost:{port}\r\n\r\n".into(),
            405,
            "himind_gateway_method_not_allowed",
        ));
        cases.push((
            "GET /v1/models HTTP/1.1\r\n\r\n".into(),
            403,
            "himind_gateway_invalid_host",
        ));
        cases.push((
            "POST http://localhost:{port}/v1/responses HTTP/1.1\r\nhost: localhost:{port}\r\n\r\n"
                .into(),
            400,
            "himind_gateway_invalid_request",
        ));
        guarded_denials(cases);
    }

    #[test]
    fn request_guard_header_terminator_after_limit_is_still_rejected() {
        let raw = format!(
            "GET /v1/models HTTP/1.1\r\nhost: localhost:{{port}}\r\nx-padding: {}\r\n\r\n",
            "a".repeat(HEADER_LIMIT)
        );
        guarded_denials(vec![(raw, 431, "himind_gateway_headers_too_large")]);
    }

    #[test]
    fn request_guard_native_and_exact_same_origin_still_discover_token_scoped_models() {
        let configured = binding("guard-fixture", "openai-chat", "guard-private-token");
        let resolutions = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&resolutions);
        let mut gateway = InferenceGateway::start(
            Some(0),
            Box::new(move || {
                observed.fetch_add(1, Ordering::SeqCst);
                Ok(vec![configured.clone()])
            }),
            false,
        )
        .unwrap();
        for origin in [
            String::new(),
            format!(
                "origin: http://localhost:{}\r\nsec-fetch-site: same-origin\r\n",
                gateway.port()
            ),
        ] {
            let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            write!(client, "GET /v1/models HTTP/1.1\r\nhost: localhost:{}\r\nauthorization: Bearer guard-private-token\r\n{origin}\r\n", gateway.port()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert!(response.contains("deepseek-v4-flash"));
        }
        assert_eq!(resolutions.load(Ordering::SeqCst), 2);
        gateway.stop();
    }
    #[test]
    fn token_validation_rejects_empty_malformed_and_conflicting_authorities() {
        let invalid = [
            vec![("authorization", "")],
            vec![("authorization", "Bearer ")],
            vec![("authorization", "Basic tok-1")],
            vec![("x-api-key", "")],
            vec![("authorization", "Bearer tok 1")],
            vec![("x-api-key", "tok\t1")],
            vec![("authorization", "Basic bad"), ("x-api-key", "tok-1")],
            vec![("authorization", "Bearer tok-1"), ("x-api-key", "tok-2")],
            vec![("authorization", "Bearer tok-1"), ("x-api-key", "")],
        ];
        for values in invalid {
            assert!(
                token_from_headers(&headers(&values)).is_none(),
                "{values:?}"
            );
        }
        assert_eq!(
            token_from_headers(&headers(&[
                ("authorization", "bEaReR tok-1"),
                ("x-api-key", "tok-1")
            ])),
            Some("tok-1".into())
        );
        let long = "x".repeat(513);
        assert!(token_from_headers(&headers(&[("x-api-key", &long)])).is_none());
        assert!(!token_matches("", ""));
        assert!(!token_matches("tok", "toK"));
        assert!(token_matches("tok", "tok"));
    }

    #[test]
    fn legacy_grant_never_accepts_invalid_credentials_or_browser_metadata() {
        let mut route = binding("codex", "openai-chat", "tok-1");
        route.allow_legacy_tokenless = true;
        for values in [
            vec![("authorization", "")],
            vec![("authorization", "Bearer wrong")],
            vec![("authorization", "Basic tok-1")],
            vec![("x-api-key", "")],
            vec![("authorization", "Bearer tok-1"), ("x-api-key", "wrong")],
            vec![("origin", "http://localhost:18150")],
            vec![("sec-fetch-site", "same-origin")],
            vec![("sec-fetch-user", "?1")],
        ] {
            assert_eq!(
                authorize_candidates(
                    &[route.clone()],
                    &headers(&values),
                    br#"{"model":"deepseek-v4-flash"}"#,
                    "openai-chat"
                )
                .unwrap_err(),
                GatewayError::UnknownToken
            );
        }
    }

    #[test]
    fn legacy_grant_only_selects_exact_entry_alias_in_one_client_and_token_scope() {
        let mut route = binding("codex", "openai-chat", "tok-1");
        route.allow_legacy_tokenless = true;
        route.models.push("not-the-exposed-alias".into());
        for body in [br#"{"model":"not-the-exposed-alias"}"#.as_slice(), b"{}"] {
            assert_eq!(
                authorize_candidates(&[route.clone()], &HashMap::new(), body, "openai-chat")
                    .unwrap_err(),
                GatewayError::UnknownToken
            );
        }
        assert_eq!(
            authorize_candidates(
                &[route.clone()],
                &HashMap::new(),
                br#"{"model":"deepseek-v4-flash"}"#,
                "anthropic"
            )
            .unwrap_err(),
            GatewayError::UnknownToken
        );
        let body = br#"{"model":"deepseek-v4-flash"}"#;
        let mut backup = route.clone();
        backup.service = "backup".into();
        assert_eq!(
            authorize_candidates(
                &[route.clone(), backup.clone()],
                &HashMap::new(),
                body,
                "openai-chat"
            )
            .unwrap()
            .len(),
            2
        );
        backup.client = "other-client".into();
        assert_eq!(
            authorize_candidates(
                &[route.clone(), backup.clone()],
                &HashMap::new(),
                body,
                "openai-chat"
            )
            .unwrap_err(),
            GatewayError::AmbiguousModel
        );
        backup.client = route.client.clone();
        backup.token = "other-token".into();
        assert_eq!(
            authorize_candidates(
                &[route.clone(), backup.clone()],
                &HashMap::new(),
                body,
                "openai-chat"
            )
            .unwrap_err(),
            GatewayError::AmbiguousModel
        );
        backup.token = route.token.clone();
        backup.allow_legacy_tokenless = false;
        assert_eq!(
            authorize_candidates(&[route, backup], &HashMap::new(), body, "openai-chat")
                .unwrap_err(),
            GatewayError::UnknownToken
        );
        let mut claude = binding("claude-desktop", "anthropic", "claude-token");
        claude.allow_legacy_tokenless = true;
        let alias = format!(
            r#"{{"model":"{}[1m]"}}"#,
            claude_desktop_model_alias(&claude.exposed_model)
        );
        // Existing Claude Desktop [1m] aliases retain their explicit mapping.
        assert!(
            authorize_candidates(&[claude], &HashMap::new(), alias.as_bytes(), "anthropic").is_ok()
        );
    }

    #[test]
    fn three_protocols_reject_missing_empty_or_bad_tokens_without_upstream_calls() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        upstream.set_nonblocking(true).unwrap();
        let address = upstream.local_addr().unwrap();
        let resolved = Arc::new(AtomicUsize::new(0));
        let resolution_count = Arc::clone(&resolved);
        let mut gateway = InferenceGateway::start(
            Some(0),
            Box::new(move || {
                resolution_count.fetch_add(1, Ordering::SeqCst);
                let mut route = binding("codex", "openai-chat", "tok-1");
                route.base_url = format!("http://{address}");
                Ok(vec![route])
            }),
            false,
        )
        .unwrap();
        let body = r#"{"model":"deepseek-v4-flash","messages":[{"role":"user","content":"private-prompt-sentinel"}]}"#;
        let mut denied = 0;
        for path in ["/v1/chat/completions", "/v1/responses", "/v1/messages"] {
            for auth in [
                "",
                "authorization: Bearer \r\n",
                "authorization: Basic tok-1\r\n",
                "authorization: Bearer invalid-private-token\r\n",
                "x-api-key: \r\n",
                "authorization: Bearer tok-1\r\nx-api-key: invalid-private-token\r\n",
            ] {
                let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                write!(client, "POST {path} HTTP/1.1\r\nhost: localhost:{}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{auth}\r\n{body}", gateway.port(), body.len()).unwrap();
                let mut response = String::new();
                client.read_to_string(&mut response).unwrap();
                assert!(response.starts_with("HTTP/1.1 401"), "{response}");
                for secret in [
                    "invalid-private-token",
                    "private-prompt-sentinel",
                    "real-secret",
                ] {
                    assert!(!response.contains(secret));
                }
                assert!(response.contains("request_id"));
                denied += 1;
            }
        }
        // Directory discovery always requires a credential, even for a grant.
        gateway.stop();
        let mut allowed = binding("codex", "openai-chat", "tok-1");
        allowed.allow_legacy_tokenless = true;
        let mut gateway =
            InferenceGateway::start(Some(0), Box::new(move || Ok(vec![allowed.clone()])), false)
                .unwrap();
        for auth in [
            "",
            "authorization: Bearer \r\n",
            "authorization: Bearer invalid-private-token\r\n",
        ] {
            let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            write!(
                client,
                "GET /v1/models HTTP/1.1\r\nhost: localhost:{}\r\n{auth}\r\n",
                gateway.port()
            )
            .unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 401"), "{response}");
            denied += 1;
        }
        assert_eq!(denied, 21);
        assert_eq!(resolved.load(Ordering::SeqCst), 18);
        assert_eq!(
            upstream.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        gateway.stop();
    }
    #[test]
    fn model_suffix_handles_every_utf8_boundary_without_panicking() {
        for model in ["", "a", "é", "中文", "模型A", "你好世界", "😀中", "中[1x]"] {
            assert_eq!(trim_context_suffix(model), model);
            assert_eq!(trim_context_suffix(&format!(" {model}[1m] ")), model.trim());
            assert_eq!(trim_context_suffix(&format!("{model}[1M]")), model);
            let mut route = binding("codex", "openai-chat", "tok-1");
            route.allow_legacy_tokenless = true;
            let body = json!({"model": model}).to_string();
            assert!(authorize_candidates(
                &[route.clone()],
                &HashMap::new(),
                body.as_bytes(),
                "openai-chat"
            )
            .is_err());
            if !model.is_empty() {
                route.exposed_model = model.into();
                assert!(authorize_candidates(
                    &[route],
                    &HashMap::new(),
                    body.as_bytes(),
                    "openai-chat"
                )
                .is_ok());
            }
        }
    }

    #[test]
    fn unicode_model_denials_return_structured_errors_without_upstream_connections() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        upstream.set_nonblocking(true).unwrap();
        let address = upstream.local_addr().unwrap();
        let mut gateway = InferenceGateway::start(
            Some(0),
            Box::new(move || {
                let mut route = binding("codex", "openai-chat", "tok-1");
                route.allow_legacy_tokenless = true;
                route.base_url = format!("http://{address}");
                Ok(vec![route])
            }),
            false,
        )
        .unwrap();
        let mut denied = 0;
        for path in ["/v1/chat/completions", "/v1/responses", "/v1/messages"] {
            for model in ["中文", "模型A", "你好世界", "é模型", "😀中", "中[1x]"] {
                let body = json!({"model":model}).to_string();
                let mut client = TcpStream::connect(("127.0.0.1", gateway.port())).unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                write!(client,"POST {path} HTTP/1.1\r\nhost: localhost:{}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",gateway.port(),body.len()).unwrap();
                let mut response = String::new();
                client.read_to_string(&mut response).unwrap();
                assert!(response.starts_with("HTTP/1.1 401"), "{response}");
                assert!(response.contains("request_id"));
                assert!(!response.contains(model));
                denied += 1;
            }
        }
        gateway.stop();
        assert_eq!(denied, 18);
        assert_eq!(
            upstream.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
