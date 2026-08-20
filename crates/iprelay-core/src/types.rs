use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// 节点稳定 ID：host:port:username 的 sha256 前 16 hex。
/// 保证同一代理重复导入时 ID 一致，从而"更新而非新增"。
pub type NodeId = String;

pub fn make_node_id(host: &str, port: u16, username: Option<&str>) -> NodeId {
    // 保留原实现（存量兼容）：仅 host:port:username，不含协议/判别式。
    let mut h = Sha256::new();
    h.update(host.as_bytes());
    h.update(b":");
    h.update(port.to_string().as_bytes());
    h.update(b":");
    h.update(username.unwrap_or("").as_bytes());
    hex::encode(&h.finalize()[..8])
}

/// 带判别式的节点 ID（机场订阅路径使用）。
/// 额外纳入 proto 与 discriminator（vless uuid / trojan password / ss method+pw 等），
/// 避免同一 host:port 的不同协议/不同认证节点互相覆盖（样例中实测 5 组碰撞）。
pub fn make_node_id_v2(
    host: &str,
    port: u16,
    username: Option<&str>,
    proto: UpstreamProto,
    discriminator: Option<&str>,
) -> NodeId {
    let mut h = Sha256::new();
    h.update(host.as_bytes());
    h.update(b":");
    h.update(port.to_string().as_bytes());
    h.update(b":");
    h.update(username.unwrap_or("").as_bytes());
    h.update(b":");
    h.update(proto.to_string().as_bytes());
    h.update(b":");
    h.update(discriminator.unwrap_or("").as_bytes());
    hex::encode(&h.finalize()[..8])
}

// ---------------------------------------------------------------------------
// 上游协议
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpstreamProto {
    /// HTTP 代理（CONNECT 隧道 + 普通 absolute-URI 转发）
    Http,
    /// SOCKS5 代理（RFC1928 / RFC1929）
    Socks5,
    /// 直连（不经上游），主要用于对照与压测
    Direct,
}

impl Default for UpstreamProto {
    fn default() -> Self {
        UpstreamProto::Http
    }
}

impl fmt::Display for UpstreamProto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpstreamProto::Http => write!(f, "http"),
            UpstreamProto::Socks5 => write!(f, "socks5"),
            UpstreamProto::Direct => write!(f, "direct"),
        }
    }
}

impl std::str::FromStr for UpstreamProto {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "http" | "https" | "http-connect" | "connect" => Ok(UpstreamProto::Http),
            "socks5" | "socks" | "socks5h" => Ok(UpstreamProto::Socks5),
            "direct" | "none" => Ok(UpstreamProto::Direct),
            other => Err(crate::Error::parse(format!("未知上游协议: {other}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// 节点状态机
// ---------------------------------------------------------------------------

/// 节点生命周期状态机：
/// ```text
///  PENDING ──探测成功──> HEALTHY ──连续失败/评分跌落──> DEGRADED ──继续失败──> DEAD
///     │                    ↑                              │                  │
///     └──探测失败──────────┼──────探测恢复─────────────────┘                  │
///                          │                                                  │
///                    临期(<5min)                                        超过保留期
///                          ↓                                                  ↓
///                      DRAINING ──排空完成/grace超时──> REMOVED <──────────────┘
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum NodeState {
    /// 刚导入，尚未完成首次探测
    Pending,
    /// 健康，可参与分配
    Healthy,
    /// 降级：仍可用但评分低/延迟高，仅在无健康节点时兜底
    Degraded,
    /// 死亡：熔断中，不参与分配，仍被低频复活探测
    Dead,
    /// 排空中：不再分配新连接，等待存量连接结束
    Draining,
    /// 已移除（逻辑删除，等待清理）
    Removed,
}

impl NodeState {
    /// 是否可被选择器分配新连接
    pub fn assignable(&self) -> bool {
        matches!(self, NodeState::Healthy | NodeState::Degraded)
    }
    /// 是否为兜底（仅在无 Healthy 时使用）
    pub fn is_backup(&self) -> bool {
        matches!(self, NodeState::Degraded)
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            NodeState::Pending => "PENDING",
            NodeState::Healthy => "HEALTHY",
            NodeState::Degraded => "DEGRADED",
            NodeState::Dead => "DEAD",
            NodeState::Draining => "DRAINING",
            NodeState::Removed => "REMOVED",
        }
    }
}

impl fmt::Display for NodeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

// ---------------------------------------------------------------------------
// 健康度 / 评分
// ---------------------------------------------------------------------------

/// 评分模型（借鉴 moproxy，改为 EWMA + 错误惩罚，而非 proxy_pool 的简单加减计数）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Health {
    /// 指数加权移动平均延迟（毫秒）。None 表示尚未有成功样本。
    pub ewma_latency_ms: Option<f64>,
    /// 综合评分 0..100，越高越优先
    pub score: f64,
    /// 连续失败次数（用于熔断 max_fails）
    pub consecutive_fails: u32,
    /// 连续成功次数（用于自适应降频）
    pub consecutive_success: u32,
    pub total_success: u64,
    pub total_fail: u64,
    pub last_probe_at: Option<i64>,
    pub last_ok_at: Option<i64>,
    pub last_error: Option<String>,
    /// L2 探测回填的真实出口 IP
    pub exit_ip: Option<String>,
    /// 出口 IP 与节点声明 IP 不一致（透明代理 / IP 造假）
    pub ip_mismatch: bool,
    /// 熔断到期时间戳；Some(t) 且 now < t 时不参与分配
    pub dead_until: Option<i64>,
}

impl Default for Health {
    fn default() -> Self {
        Health {
            ewma_latency_ms: None,
            score: 50.0, // 初始 50 分（对齐 Xproxypool 模型）
            consecutive_fails: 0,
            consecutive_success: 0,
            total_success: 0,
            total_fail: 0,
            last_probe_at: None,
            last_ok_at: None,
            last_error: None,
            exit_ip: None,
            ip_mismatch: false,
            dead_until: None,
        }
    }
}

/// EWMA 平滑系数：新样本权重
pub const EWMA_ALPHA: f64 = 0.3;

impl Health {
    /// 记录一次成功探测/请求
    pub fn on_success(&mut self, latency_ms: f64, now: i64) {
        self.ewma_latency_ms = Some(match self.ewma_latency_ms {
            Some(prev) => EWMA_ALPHA * latency_ms + (1.0 - EWMA_ALPHA) * prev,
            None => latency_ms,
        });
        self.consecutive_fails = 0;
        self.consecutive_success = self.consecutive_success.saturating_add(1);
        self.total_success += 1;
        self.last_ok_at = Some(now);
        self.last_probe_at = Some(now);
        self.last_error = None;
        self.dead_until = None;
        self.recompute_score();
    }

    /// 记录一次失败探测/请求
    pub fn on_failure(&mut self, err: impl Into<String>, now: i64) {
        self.consecutive_fails = self.consecutive_fails.saturating_add(1);
        self.consecutive_success = 0;
        self.total_fail += 1;
        self.last_probe_at = Some(now);
        self.last_error = Some(err.into());
        self.recompute_score();
    }

    /// 综合评分：延迟分(0-60) + 成功率分(0-40) − 连续失败惩罚。
    fn recompute_score(&mut self) {
        let latency_score = match self.ewma_latency_ms {
            // 100ms → 60 分；1000ms → ~24 分；3000ms → ~10 分
            Some(ms) if ms > 0.0 => 60.0 * (1.0 / (1.0 + ms / 400.0)).min(1.0),
            Some(_) => 60.0,
            None => 20.0,
        };
        let total = self.total_success + self.total_fail;
        let success_score = if total == 0 {
            20.0
        } else {
            40.0 * (self.total_success as f64 / total as f64)
        };
        let penalty = (self.consecutive_fails as f64) * 15.0;
        self.score = (latency_score + success_score - penalty).clamp(0.0, 100.0);
    }
}

// ---------------------------------------------------------------------------
// 节点
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    /// 内存中为明文；落盘时由 store 层做 AES-GCM 加密
    pub password: Option<String>,
    pub proto: UpstreamProto,

    pub country: Option<String>,
    pub vendor: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 加权策略用；默认 100
    pub weight: u32,

    pub state: NodeState,
    pub created_at: i64,
    pub updated_at: i64,
    /// 24h TTL 到期时间戳
    pub expire_at: i64,
    /// 进入 DRAINING 的时间（用于 grace 超时强断）
    pub draining_since: Option<i64>,
    /// 是否被人工禁用（人工禁用优先级高于自动状态机）
    #[serde(default)]
    pub disabled: bool,

    /// 协议专属参数原文（vless 的 uuid/flow/reality-opts、trojan 的 sni、
    /// hysteria2 的 obfs/up/down）。仅用于生成 sing-box 配置与 UI 展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_config: Option<serde_json::Value>,

    /// 来源订阅 ID；None = 手工导入。订阅刷新时按此字段做差量清理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_id: Option<String>,

    /// sing-box 桥接分配的本地 socks5 端口。Some(p) 表示
    /// host/port 已被改写为 127.0.0.1:p，原始地址在 raw_config.server 里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_port: Option<u16>,

    /// 上游是否以 TLS 暴露（HTTPS 代理 / 代理 over TLS）。
    /// true 时先与上游建立 TLS 隧道（SNI=host），再在其中发 CONNECT。
    #[serde(default)]
    pub tls: bool,
    /// 上游 TLS 握手时是否跳过证书校验（自签/私有 CA 场景）。
    #[serde(default)]
    pub skip_cert_verify: bool,

    /// 地理定位信息（导入/订阅同步时由 Melissa IP 定位回填）。
    /// 含 city/province/postal/country/isp/lat/lon/domain/conn_speed/conn_type/utc_offset。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geo: Option<serde_json::Value>,

    pub health: Health,
}

impl Node {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// 供 reqwest 使用的代理 URL（含认证），用于探测。
    pub fn proxy_url(&self) -> String {
        // 桥接节点（vless/hysteria2/trojan/ss）走本地 sing-box SOCKS5，无需认证
        if let Some(bp) = self.bridge_port {
            return format!("socks5h://127.0.0.1:{bp}");
        }
        let scheme = match self.proto {
            UpstreamProto::Http => "http",
            // socks5h = 域名交由代理解析，符合 DNS 透传约束
            UpstreamProto::Socks5 => "socks5h",
            UpstreamProto::Direct => "direct",
        };
        match (&self.username, &self.password) {
            (Some(u), Some(p)) => {
                let u = percent_encoding::utf8_percent_encode(u, percent_encoding::NON_ALPHANUMERIC);
                let p = percent_encoding::utf8_percent_encode(p, percent_encoding::NON_ALPHANUMERIC);
                format!("{scheme}://{u}:{p}@{}:{}", self.host, self.port)
            }
            (Some(u), None) => format!("{scheme}://{u}@{}:{}", self.host, self.port),
            _ => format!("{scheme}://{}:{}", self.host, self.port),
        }
    }

    /// 是否已过 TTL
    pub fn is_expired(&self, now: i64) -> bool {
        now >= self.expire_at
    }

    /// 是否临近过期（进入停止分配窗口）
    pub fn is_pre_expire(&self, now: i64, window_secs: i64) -> bool {
        now + window_secs >= self.expire_at
    }

    /// 当前是否可被分配（综合人工禁用 / 状态 / 熔断 / TTL）
    pub fn assignable(&self, now: i64, pre_expire_window: i64) -> bool {
        if self.disabled || !self.state.assignable() {
            return false;
        }
        if self.is_pre_expire(now, pre_expire_window) {
            return false;
        }
        if let Some(t) = self.health.dead_until {
            if now < t {
                return false;
            }
        }
        true
    }

    /// 原始协议名（"vless"/"trojan"/...）；非桥接节点返回 proto 字符串。
    pub fn origin_proto(&self) -> String {
        self.raw_config
            .as_ref()
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| self.proto.to_string())
    }

    /// 是否被 sing-box 桥接（host/port 改写为本地 socks5 端口）。
    pub fn is_bridged(&self) -> bool {
        self.bridge_port.is_some()
    }

    /// 是否需要桥接（协议本身非 http/socks5，需委托 sing-box 出网）。
    /// 与 `is_bridged` 的区别：needs_bridge 看协议，is_bridged 看是否已分配本地端口。
    pub fn needs_bridge(&self) -> bool {
        matches!(
            self.raw_config
                .as_ref()
                .and_then(|r| r.get("type"))
                .and_then(|t| t.as_str()),
            Some("vless")
                | Some("trojan")
                | Some("hysteria")
                | Some("hysteria2")
                | Some("shadowsocks")
                | Some("ss")
        )
    }

    /// 展示用真实出口地址（桥接节点显示机场服务器而非 127.0.0.1）。
    pub fn display_endpoint(&self) -> String {
        match (&self.raw_config, self.bridge_port) {
            (Some(rc), Some(_)) => format!(
                "{}:{}",
                rc.get("server")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.host),
                rc.get("port")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(self.port as u64)
            ),
            _ => self.endpoint(),
        }
    }
}

// ---------------------------------------------------------------------------
// 凭据（南向接入用）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    /// 基础用户名（不含指令后缀）
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub enabled: bool,
    /// 备注 / 使用方
    #[serde(default)]
    pub remark: String,
    /// 合规：授权编号（"已获取许可"的技术证据）
    #[serde(default)]
    pub authorization_no: String,
    /// 合规：该凭据允许访问的域名白名单（为空 = 不限制）
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    /// 并发上限（0 = 不限）
    #[serde(default)]
    pub max_conns: u32,
    /// 限定只能使用带这些 tag 的节点（为空 = 全池）
    #[serde(default)]
    pub pool_tags: Vec<String>,
    pub created_at: i64,
}

// ---------------------------------------------------------------------------
// 机场订阅源
// ---------------------------------------------------------------------------

/// 订阅格式标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubFormat {
    /// Clash YAML（proxies: 列表）
    Clash,
    /// 纯 URI 列表（ss:// / vmess:// / vless:// / trojan:// / hysteria2://）
    Uri,
    /// 单段 base64（整份订阅经 base64 编码，常见于 SS 订阅）
    Base64,
    /// 原始 HTTP 代理列表（每行 `user:pass@host:port` 或 `host:port`）
    RawHttp,
    /// 自动探测（先试 Clash，再试 base64，再试 URI 列表）
    Auto,
}

impl Default for SubFormat {
    fn default() -> Self {
        SubFormat::Auto
    }
}

impl SubFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            SubFormat::Clash => "clash",
            SubFormat::Uri => "uri",
            SubFormat::Base64 => "base64",
            SubFormat::RawHttp => "rawhttp",
            SubFormat::Auto => "auto",
        }
    }
}

impl fmt::Display for SubFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl std::str::FromStr for SubFormat {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clash" | "yaml" | "yml" => Ok(SubFormat::Clash),
            "uri" | "ss" | "vmess" | "vless" | "trojan" => Ok(SubFormat::Uri),
            "base64" | "b64" => Ok(SubFormat::Base64),
            "rawhttp" | "raw" | "http" | "httplist" => Ok(SubFormat::RawHttp),
            "auto" | "" => Ok(SubFormat::Auto),
            other => Err(crate::Error::parse(format!("未知订阅格式: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscription {
    pub id: String,
    pub name: String,
    /// 订阅链接（可能含 token 查询参数）
    pub url: String,
    /// 格式标识
    pub format: SubFormat,
    /// 拉取时使用的 User-Agent（空 = 用全局默认）
    #[serde(default)]
    pub user_agent: String,
    /// 自动刷新周期（秒），0 = 不自动
    pub interval_secs: i64,
    pub enabled: bool,
    /// 加密存储的 token（如有）；仅用于展示掩码，不回传明文
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_mask: Option<String>,
    pub last_sync_at: Option<i64>,
    /// "ok" | "error" | "never"
    #[serde(default)]
    pub last_status: String,
    pub last_error: Option<String>,
    pub node_count: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

// ---------------------------------------------------------------------------
// 导出订阅 token（供其它应用订阅中转站统一入口代理）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportMode {
    /// 导出中转站南向入口：外部 App 经 iprelay 统一出网（用 cred_id 作为认证）
    Entry,
    /// 直接重发上游机场节点（按 sub_id / 标签筛选），外部 App 直连机场
    Upstream,
}

impl Default for ExportMode {
    fn default() -> Self {
        ExportMode::Entry
    }
}

impl fmt::Display for ExportMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExportMode::Entry => write!(f, "entry"),
            ExportMode::Upstream => write!(f, "upstream"),
        }
    }
}

impl std::str::FromStr for ExportMode {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "entry" => Ok(ExportMode::Entry),
            "upstream" => Ok(ExportMode::Upstream),
            other => Err(crate::Error::parse(format!("未知导出模式: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportToken {
    pub token: String,
    pub cred_id: String,
    /// 导出模式：entry（中转站入口）/ upstream（重发机场节点）
    #[serde(default)]
    pub mode: ExportMode,
    /// upstream 模式下筛选的订阅（None = 全部上游节点）
    #[serde(default)]
    pub sub_id: Option<String>,
    /// 默认导出格式：clash / ss / v2ray
    #[serde(default = "default_export_format")]
    pub format: String,
    #[serde(default)]
    pub remark: String,
    pub enabled: bool,
    pub hits: i64,
    pub last_hit_at: Option<i64>,
    pub created_at: i64,
}

fn default_export_format() -> String {
    "clash".to_string()
}

// ---------------------------------------------------------------------------
// 探测策略（C1：前端可切换）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeMode {
    /// 按时全量：每 N 秒对所有节点做一次完整 HTTPS 探测（原始需求）
    Full,
    /// 分级探测：L0 握手 / L1 204 / L2 trace，不同频率 + 被动健康（省流量）
    Tiered,
}

impl Default for ProbeMode {
    fn default() -> Self {
        ProbeMode::Tiered
    }
}

impl fmt::Display for ProbeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeMode::Full => write!(f, "full"),
            ProbeMode::Tiered => write!(f, "tiered"),
        }
    }
}

impl std::str::FromStr for ProbeMode {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "full" | "all" => Ok(ProbeMode::Full),
            "tiered" | "level" | "graded" => Ok(ProbeMode::Tiered),
            other => Err(crate::Error::parse(format!("未知探测模式: {other}"))),
        }
    }
}

/// 探测层级
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeLevel {
    /// L0：仅 TCP + 代理握手，不产生业务流量（~几百字节）
    L0,
    /// L1：HTTP 204 空响应（~1KB）
    L1,
    /// L2：HTTPS trace，回填真实出口 IP（~3KB）
    L2,
    /// L3：按需业务面探测（用户指定 URL，完整访问）
    L3,
}

/// 单次探测结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeOutcome {
    pub node_id: NodeId,
    pub endpoint: String,
    pub level: ProbeLevel,
    pub ok: bool,
    pub latency_ms: Option<u64>,
    pub http_status: Option<u16>,
    pub exit_ip: Option<String>,
    pub error: Option<String>,
    pub at: i64,
}

// ---------------------------------------------------------------------------
// 选择策略
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    /// 轮询
    Round,
    /// 随机
    Rand,
    /// 加权随机（Alias Method O(1)）
    Weighted,
    /// 最低延迟优先（EWMA）
    Lowlat,
    /// 最高评分优先
    Best,
    /// 最少连接
    Leastconn,
    /// 一致性哈希（按 session / 目标域名）
    Hash,
}

impl Default for Strategy {
    fn default() -> Self {
        Strategy::Round
    }
}

impl std::str::FromStr for Strategy {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "round" | "rr" | "roundrobin" => Ok(Strategy::Round),
            "rand" | "random" => Ok(Strategy::Rand),
            "weighted" | "weight" => Ok(Strategy::Weighted),
            "lowlat" | "latency" | "fastest" => Ok(Strategy::Lowlat),
            "best" | "score" => Ok(Strategy::Best),
            "leastconn" | "lc" => Ok(Strategy::Leastconn),
            "hash" | "sticky" => Ok(Strategy::Hash),
            other => Err(crate::Error::parse(format!("未知选择策略: {other}"))),
        }
    }
}

// ---------------------------------------------------------------------------
// 池统计
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PoolStats {
    pub total: usize,
    pub pending: usize,
    pub healthy: usize,
    pub degraded: usize,
    pub dead: usize,
    pub draining: usize,
    pub disabled: usize,
    pub assignable: usize,
    pub avg_latency_ms: Option<f64>,
    pub active_conns: u64,
    pub total_conns: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_stable() {
        let a = make_node_id("1.2.3.4", 8080, Some("u"));
        let b = make_node_id("1.2.3.4", 8080, Some("u"));
        let c = make_node_id("1.2.3.4", 8081, Some("u"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn proxy_url_encodes_credentials() {
        let n = Node {
            id: "x".into(),
            host: "1.2.3.4".into(),
            port: 8080,
            username: Some("us er".into()),
            password: Some("p@ss".into()),
            proto: UpstreamProto::Socks5,
            country: None,
            vendor: None,
            tags: vec![],
            weight: 100,
            state: NodeState::Pending,
            created_at: 0,
            updated_at: 0,
            expire_at: 0,
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Health::default(),
        };
        let u = n.proxy_url();
        assert!(u.starts_with("socks5h://"));
        assert!(u.contains("us%20er"));
        assert!(u.contains("p%40ss"));
    }

    #[test]
    fn health_ewma_and_score() {
        let mut h = Health::default();
        h.on_success(100.0, 1);
        let s1 = h.score;
        assert!(h.ewma_latency_ms.unwrap() == 100.0);
        h.on_success(200.0, 2);
        // EWMA = 0.3*200 + 0.7*100 = 130
        assert!((h.ewma_latency_ms.unwrap() - 130.0).abs() < 1e-6);
        h.on_failure("boom", 3);
        assert!(h.score < s1);
        assert_eq!(h.consecutive_fails, 1);
    }
}
