//! 配置加载：TOML 文件 + `IPRELAY_*` 环境变量覆盖。
//!
//! 优先级：环境变量 > 配置文件 > 内置默认值。

use crate::types::{ProbeMode, Strategy, UpstreamProto};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerCfg,
    pub pool: PoolCfg,
    pub selector: SelectorCfg,
    pub probe: ProbeCfg,
    pub auth: AuthCfg,
    pub compliance: ComplianceCfg,
    pub storage: StorageCfg,
    pub log: LogCfg,
    pub security: SecurityCfg,
    pub subscription: SubscriptionCfg,
    pub bridge: BridgeCfg,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            server: ServerCfg::default(),
            pool: PoolCfg::default(),
            selector: SelectorCfg::default(),
            probe: ProbeCfg::default(),
            auth: AuthCfg::default(),
            compliance: ComplianceCfg::default(),
            storage: StorageCfg::default(),
            log: LogCfg::default(),
            security: SecurityCfg::default(),
            subscription: SubscriptionCfg::default(),
            bridge: BridgeCfg::default(),
        }
    }
}

// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerCfg {
    /// 南向 HTTP 代理监听（爬虫接入的固定地址之一）
    pub http_listen: String,
    /// 南向 SOCKS5 代理监听
    pub socks5_listen: String,
    /// 管理 API + Web UI 监听
    pub admin_listen: String,
    /// 导出订阅链接时使用的公网主机名（为空则回落到请求的 Host 头）
    pub public_host: String,
    /// 单连接空闲超时（秒），0 = 不限
    pub idle_timeout_secs: u64,
    /// 上游建连超时（毫秒）
    pub dial_timeout_ms: u64,
    /// 全局最大并发连接（0 = 不限）
    pub max_connections: u64,
}

impl Default for ServerCfg {
    fn default() -> Self {
        ServerCfg {
            http_listen: "0.0.0.0:8080".into(),
            socks5_listen: "0.0.0.0:1080".into(),
            admin_listen: "0.0.0.0:8000".into(),
            public_host: String::new(),
            idle_timeout_secs: 300,
            dial_timeout_ms: 10_000,
            max_connections: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PoolCfg {
    /// 默认 TTL（秒），24h
    pub default_ttl_secs: i64,
    /// 临期停止分配窗口（秒）
    pub pre_expire_stop_alloc_secs: i64,
    /// 排空宽限期（秒），超时强断
    pub drain_grace_secs: i64,
    /// 路由表快照刷新周期（毫秒）
    pub snapshot_interval_ms: u64,
    /// 生命周期调度器扫描周期（秒）
    pub lifecycle_tick_secs: u64,
    /// 默认上游协议（导入未指定时）
    pub default_proto: UpstreamProto,
    /// DEAD 节点保留时长（秒），超过则清理
    pub dead_retention_secs: i64,
}

impl Default for PoolCfg {
    fn default() -> Self {
        PoolCfg {
            default_ttl_secs: 86_400,
            pre_expire_stop_alloc_secs: 300,
            drain_grace_secs: 60,
            snapshot_interval_ms: 2_000,
            lifecycle_tick_secs: 5,
            default_proto: UpstreamProto::Http,
            dead_retention_secs: 3_600,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectorCfg {
    pub strategy: Strategy,
    /// 熔断：连续失败达到此值则标记 dead
    pub max_fails: u32,
    /// 熔断持续时长（秒）
    pub fail_timeout_secs: i64,
    /// 单次请求最多尝试的上游节点数
    pub max_retry_nodes: u32,
    /// 会话粘性默认 TTL（秒）
    pub sticky_ttl_secs: u64,
    /// 是否允许在无 HEALTHY 时降级使用 DEGRADED
    pub allow_degraded_fallback: bool,
}

impl Default for SelectorCfg {
    fn default() -> Self {
        SelectorCfg {
            strategy: Strategy::Round,
            max_fails: 3,
            fail_timeout_secs: 60,
            max_retry_nodes: 3,
            sticky_ttl_secs: 600,
            allow_degraded_fallback: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeCfg {
    /// 是否启用探测
    pub enabled: bool,
    /// 探测模式：full（按时全量）/ tiered（分级+被动）—— 运行时可切换
    pub mode: ProbeMode,
    /// full 模式：全量探测周期（秒）
    pub full_interval_secs: u64,
    /// full 模式使用的目标 URL（HTTPS 完整请求）
    pub full_targets: Vec<String>,
    /// tiered：L0 TCP+握手 周期（秒）
    pub l0_interval_secs: u64,
    /// tiered：L1 HTTP 204 周期（秒）
    pub l1_interval_secs: u64,
    /// tiered：L2 出口 IP 校验 周期（秒）
    pub l2_interval_secs: u64,
    pub l1_targets: Vec<String>,
    pub l2_targets: Vec<String>,
    /// 多目标法定票数（3 选 2）
    pub quorum: usize,
    /// 全局并发探测上限
    pub concurrency: usize,
    /// 单次探测超时（毫秒）
    pub timeout_ms: u64,
    /// 是否启用被动健康（用真实业务请求结果更新健康度）
    pub passive_enabled: bool,
    /// 自适应：连续成功多少次后降频
    pub adaptive_success_threshold: u32,
    /// DEAD 节点复活探测周期（秒）
    pub dead_recheck_secs: u64,
    /// 首次导入后立即探测
    pub probe_on_import: bool,
}

impl Default for ProbeCfg {
    fn default() -> Self {
        ProbeCfg {
            enabled: true,
            mode: ProbeMode::Tiered,
            full_interval_secs: 60,
            full_targets: vec!["https://www.google.com/generate_204".into()],
            l0_interval_secs: 60,
            l1_interval_secs: 300,
            l2_interval_secs: 1800,
            l1_targets: vec![
                "http://www.gstatic.com/generate_204".into(),
                "http://cp.cloudflare.com/generate_204".into(),
                "http://detectportal.firefox.com/success.txt".into(),
            ],
            l2_targets: vec![
                "https://www.cloudflare.com/cdn-cgi/trace".into(),
                "https://api.ipify.org?format=text".into(),
            ],
            quorum: 2,
            concurrency: 2000,
            timeout_ms: 8_000,
            passive_enabled: true,
            adaptive_success_threshold: 10,
            dead_recheck_secs: 600,
            probe_on_import: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuthCfg {
    /// 南向是否强制代理认证
    pub require_proxy_auth: bool,
    /// 管理 API Token（为空则不校验，仅限内网调试）
    pub admin_token: String,
}

impl Default for AuthCfg {
    fn default() -> Self {
        AuthCfg {
            require_proxy_auth: true,
            admin_token: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ComplianceCfg {
    /// C2：域名白名单是否强制拦截（默认关闭）
    pub domain_whitelist_enforce: bool,
    /// 全局白名单（凭据级白名单为空时使用）
    pub global_allowed_domains: Vec<String>,
    /// 是否记录审计日志（仅元数据，不含 body）
    pub audit_enabled: bool,
    /// 审计留存天数
    pub audit_retention_days: u32,
}

impl Default for ComplianceCfg {
    fn default() -> Self {
        ComplianceCfg {
            domain_whitelist_enforce: false,
            global_allowed_domains: vec![],
            audit_enabled: true,
            audit_retention_days: 180,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageCfg {
    /// 数据目录（节点档案 / 凭据 / 审计）
    pub data_dir: String,
    /// 数据库 DSN。留空 = `sqlite://{data_dir}/iprelay.db?mode=rwc`（零依赖默认）；
    /// 生产可填 `postgres://user:pass@host:5432/iprelay`，业务代码无需改动。
    pub database_url: String,
    /// 落盘周期（秒）
    pub flush_interval_secs: u64,
    /// 探测明细留存（秒），默认 7 天
    pub probe_retention_secs: i64,
}

impl Default for StorageCfg {
    fn default() -> Self {
        StorageCfg {
            data_dir: "./data".into(),
            database_url: String::new(),
            flush_interval_secs: 10,
            probe_retention_secs: 7 * 86400,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LogCfg {
    pub level: String,
    pub dir: String,
    /// 是否输出 JSON 结构化日志
    pub json: bool,
    /// 是否同时输出到 stdout
    pub stdout: bool,
}

impl Default for LogCfg {
    fn default() -> Self {
        LogCfg {
            level: "info".into(),
            dir: "./logs".into(),
            json: false,
            stdout: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityCfg {
    /// 上游密码落盘加密主密钥
    pub master_key: String,
}

impl Default for SecurityCfg {
    fn default() -> Self {
        SecurityCfg {
            master_key: "change-me-in-production".into(),
        }
    }
}

// ---------------------------------------------------------------------------
// 机场订阅
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscriptionCfg {
    /// 是否启用订阅拉取功能
    pub enabled: bool,
    /// 自动刷新周期（秒），0 = 不自动
    pub auto_refresh_secs: u64,
    /// 拉取订阅时使用的 User-Agent（机场常按 UA 下发不同节点）
    pub user_agent: String,
    /// 拉取超时（毫秒）
    pub fetch_timeout_ms: u64,
    /// 单个订阅最大节点数（防超大订阅打爆）
    pub max_nodes_per_sub: usize,
}

impl Default for SubscriptionCfg {
    fn default() -> Self {
        SubscriptionCfg {
            enabled: true,
            auto_refresh_secs: 21_600, // 6h
            user_agent: "clash-verge/v1.6.0".into(),
            fetch_timeout_ms: 30_000,
            max_nodes_per_sub: 500,
        }
    }
}

// ---------------------------------------------------------------------------
// sing-box 桥接（vless/trojan/hysteria2 等非 http/socks5 节点委托外部核心）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeCfg {
    /// 是否启用桥接（默认关闭；无 sing-box 时不依赖外部二进制）
    pub enabled: bool,
    /// sing-box 可执行文件路径（走 PATH 或绝对路径）
    pub binary_path: String,
    /// 桥接本地 socks5 端口基址
    pub listen_base_port: u16,
    /// 最大桥接实例数（端口区间 listen_base_port..listen_base_port+max_instances）
    pub max_instances: u16,
    /// 配置与 pid 目录
    pub config_dir: String,
    /// 进程崩溃后退避重启间隔（毫秒）
    pub restart_backoff_ms: u64,
    /// 绑定出站网卡名（绕过 Clash TUN / 系统 VPN 拦截）。
    /// 留空 = 依赖 sing-box route.auto_detect_interface 自动检测物理网卡；
    /// 手动指定如 "以太网" / "Ethernet" / "WLAN" 可覆盖自动检测。
    pub bind_interface: String,
}

impl Default for BridgeCfg {
    fn default() -> Self {
        BridgeCfg {
            enabled: false,
            binary_path: "sing-box".into(),
            listen_base_port: 39_000,
            max_instances: 200,
            config_dir: "{data_dir}/bridge".into(),
            restart_backoff_ms: 3_000,
            bind_interface: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------

impl Config {
    /// 从文件加载（不存在则使用默认值），随后应用环境变量覆盖
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut cfg = match path {
            Some(p) if p.exists() => {
                let text = std::fs::read_to_string(p)
                    .map_err(|e| Error::Config(format!("读取配置 {} 失败: {e}", p.display())))?;
                toml::from_str::<Config>(&text)
                    .map_err(|e| Error::Config(format!("解析配置 {} 失败: {e}", p.display())))?
            }
            _ => Config::default(),
        };
        cfg.apply_env();
        cfg.validate()?;
        Ok(cfg)
    }

    /// 环境变量覆盖，形如 `IPRELAY_SERVER_HTTP_LISTEN=0.0.0.0:9090`
    pub fn apply_env(&mut self) {
        macro_rules! env_str {
            ($key:expr, $target:expr) => {
                if let Ok(v) = std::env::var($key) {
                    $target = v;
                }
            };
        }
        macro_rules! env_parse {
            ($key:expr, $target:expr) => {
                if let Ok(v) = std::env::var($key) {
                    if let Ok(p) = v.parse() {
                        $target = p;
                    }
                }
            };
        }
        env_str!("IPRELAY_SERVER_HTTP_LISTEN", self.server.http_listen);
        env_str!("IPRELAY_SERVER_SOCKS5_LISTEN", self.server.socks5_listen);
        env_str!("IPRELAY_SERVER_ADMIN_LISTEN", self.server.admin_listen);
        env_parse!("IPRELAY_SERVER_DIAL_TIMEOUT_MS", self.server.dial_timeout_ms);
        env_parse!("IPRELAY_POOL_DEFAULT_TTL_SECS", self.pool.default_ttl_secs);
        env_parse!("IPRELAY_PROBE_ENABLED", self.probe.enabled);
        env_parse!("IPRELAY_PROBE_CONCURRENCY", self.probe.concurrency);
        env_parse!("IPRELAY_AUTH_REQUIRE_PROXY_AUTH", self.auth.require_proxy_auth);
        env_str!("IPRELAY_AUTH_ADMIN_TOKEN", self.auth.admin_token);
        env_str!("IPRELAY_STORAGE_DATA_DIR", self.storage.data_dir);
        env_str!("IPRELAY_LOG_LEVEL", self.log.level);
        env_str!("IPRELAY_LOG_DIR", self.log.dir);
        env_str!("IPRELAY_SECURITY_MASTER_KEY", self.security.master_key);
        if let Ok(v) = std::env::var("IPRELAY_PROBE_MODE") {
            if let Ok(m) = v.parse::<ProbeMode>() {
                self.probe.mode = m;
            }
        }
        if let Ok(v) = std::env::var("IPRELAY_SELECTOR_STRATEGY") {
            if let Ok(s) = v.parse::<Strategy>() {
                self.selector.strategy = s;
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.probe.quorum == 0 {
            return Err(Error::Config("probe.quorum 必须 >= 1".into()));
        }
        if self.probe.concurrency == 0 {
            return Err(Error::Config("probe.concurrency 必须 >= 1".into()));
        }
        if self.pool.default_ttl_secs <= 0 {
            return Err(Error::Config("pool.default_ttl_secs 必须 > 0".into()));
        }
        if self.pool.pre_expire_stop_alloc_secs >= self.pool.default_ttl_secs {
            return Err(Error::Config(
                "pool.pre_expire_stop_alloc_secs 必须小于 default_ttl_secs".into(),
            ));
        }
        Ok(())
    }

    /// 生成带注释的默认配置文件内容
    pub fn sample_toml() -> String {
        toml::to_string_pretty(&Config::default()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let c = Config::default();
        c.validate().unwrap();
        assert_eq!(c.pool.default_ttl_secs, 86_400);
        assert_eq!(c.probe.mode, ProbeMode::Tiered);
        assert!(!c.compliance.domain_whitelist_enforce, "C2: 白名单默认关闭");
    }

    #[test]
    fn toml_roundtrip() {
        let s = Config::sample_toml();
        let c: Config = toml::from_str(&s).unwrap();
        c.validate().unwrap();
    }

    #[test]
    fn reject_bad_ttl_window() {
        let mut c = Config::default();
        c.pool.pre_expire_stop_alloc_secs = 999_999;
        assert!(c.validate().is_err());
    }
}
