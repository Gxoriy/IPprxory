//! iprelay-probe —— 节点探活。
//!
//! 两种模式（运行时可切换，对应 C1 决策）：
//!
//! | 模式 | 行为 | 流量成本 |
//! |---|---|---|
//! | `Full`   | 每 `full_interval_secs` 对**全部**节点做一次完整 HTTPS 请求 | 高，直观 |
//! | `Tiered` | L0 握手 / L1 204 / L2 trace 三级异频 + 被动健康 | 低，约为 Full 的 3~5% |
//!
//! 另有 **L3 按需 URL 探测**：用户给一个业务 URL（如 `https://github.com`），
//! 对指定节点集合发起真实访问，返回逐节点可用性 —— 这就是验收标准第一条的实现。
//!
//! ## 关键实现约束
//! - L0 走 `iprelay-proto` 的**真实出站代码路径**（HTTP CONNECT / SOCKS5 自研实现），
//!   而不是另写一套：探测通过 = 中继一定能通。
//! - L1/L2/L3 走 reqwest + `socks5h://` / `http://` 代理，**域名交由上游解析**，
//!   与数据面 DNS 透传语义一致。

use iprelay_core::types::{Node, ProbeLevel, ProbeOutcome, UpstreamProto};
use iprelay_proto::outbound::{self, Upstream};
use iprelay_proto::Target;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

pub mod scheduler;
pub use scheduler::{ProbeScheduler, ProbeTarget, SchedulerHandle};

// ---------------------------------------------------------------------------
// 探测器
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct Prober {
    sem: Arc<Semaphore>,
    timeout: Duration,
}

/// 一次探测的完整记录（含目标，便于落库与前端展示）
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProbeRecord {
    #[serde(flatten)]
    pub outcome: ProbeOutcome,
    pub target: String,
}

impl Prober {
    pub fn new(concurrency: usize, timeout_ms: u64) -> Self {
        Prober {
            sem: Arc::new(Semaphore::new(concurrency.max(1))),
            timeout: Duration::from_millis(timeout_ms.max(500)),
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    fn upstream(n: &Node) -> Upstream {
        // 桥接节点（vless/hysteria2/trojan/ss）走本地 sing-box SOCKS5，不走原始协议服务器
        if let Some(bp) = n.bridge_port {
            return Upstream {
                host: "127.0.0.1".into(),
                port: bp,
                username: None,
                password: None,
                proto: UpstreamProto::Socks5,
                tls: false,
                skip_cert_verify: false,
            };
        }
        Upstream {
            host: n.host.clone(),
            port: n.port,
            username: n.username.clone(),
            password: n.password.clone(),
            proto: n.proto,
            tls: n.tls,
            skip_cert_verify: n.skip_cert_verify,
        }
    }

    // -----------------------------------------------------------------------
    // L0：TCP + 代理握手（复用数据面出站实现）
    // -----------------------------------------------------------------------

    /// L0 探测：只完成到 `target` 的隧道握手就断开，不发业务字节。
    /// 默认 target 用 `www.gstatic.com:80`（域名形式，同时验证上游是否支持域名透传）。
    pub async fn probe_l0(&self, node: &Node, target: &str) -> ProbeRecord {
        let _p = self.sem.acquire().await;
        let t = match Target::parse_host_port(target, Some(80)) {
            Ok(t) => t,
            Err(e) => return rec(node, ProbeLevel::L0, target, Err(e.to_string()), None, None, None),
        };
        let up = Self::upstream(node);
        let start = Instant::now();
        match outbound::connect(&up, &t, self.timeout).await {
            Ok(s) => {
                drop(s);
                let ms = start.elapsed().as_millis() as u64;
                rec(node, ProbeLevel::L0, target, Ok(()), Some(ms), None, None)
            }
            Err(e) => rec(node, ProbeLevel::L0, target, Err(e.to_string()), None, None, None),
        }
    }

    // -----------------------------------------------------------------------
    // L1/L2/L3：HTTP(S) 真实请求
    // -----------------------------------------------------------------------

    /// 通用 HTTP 探测。`want_body` = 是否读取正文（L2 需要解析出口 IP）。
    pub async fn probe_http(
        &self,
        node: &Node,
        url: &str,
        level: ProbeLevel,
        want_body: bool,
    ) -> ProbeRecord {
        let _p = self.sem.acquire().await;
        self.probe_http_inner(node, url, level, want_body).await
    }

    async fn probe_http_inner(
        &self,
        node: &Node,
        url: &str,
        level: ProbeLevel,
        want_body: bool,
    ) -> ProbeRecord {
        // 桥接节点（vless/hysteria2/trojan via sing-box SOCKS5）走裸隧道：
        // 自研 SOCKS5 握手 ATYP=0x03 域名透传，DNS 由 sing-box 远程解析，
        // 绕开 reqwest socks5h 的本地 DNS 污染（Clash TUN fake-ip）。
        if node.bridge_port.is_some() {
            return self.probe_http_raw(node, url, level, want_body).await;
        }
        let client = match build_client(node, self.timeout) {
            Ok(c) => c,
            Err(e) => return rec(node, level, url, Err(e), None, None, None),
        };
        let start = Instant::now();
        let resp = client
            .get(url)
            .header("User-Agent", UA)
            .header("Accept", "*/*")
            .send()
            .await;

        match resp {
            Ok(r) => {
                let status = r.status().as_u16();
                let ms = start.elapsed().as_millis() as u64;
                let mut exit_ip = None;
                if want_body {
                    if let Ok(body) = r.text().await {
                        exit_ip = extract_exit_ip(&body);
                    }
                }
                // 2xx/3xx 视为通；401/403/407 说明代理拒绝或目标风控 → 判失败
                let ok = (200..400).contains(&status);
                if ok {
                    rec(node, level, url, Ok(()), Some(ms), Some(status), exit_ip)
                } else {
                    rec(
                        node,
                        level,
                        url,
                        Err(format!("HTTP {status}")),
                        Some(ms),
                        Some(status),
                        exit_ip,
                    )
                }
            }
            Err(e) => rec(node, level, url, Err(friendly_err(&e)), None, None, None),
        }
    }

    /// 多目标法定票数探测：`quorum` 个成功即判通，避免单一目标被墙造成误杀。
    /// 返回最优（延迟最低）的那次成功记录；全失败则返回第一条失败记录。
    pub async fn probe_quorum(
        &self,
        node: &Node,
        targets: &[String],
        quorum: usize,
        level: ProbeLevel,
        want_body: bool,
    ) -> ProbeRecord {
        if targets.is_empty() {
            return rec(node, level, "-", Err("未配置探测目标".into()), None, None, None);
        }
        let _p = self.sem.acquire().await;

        let mut oks: Vec<ProbeRecord> = Vec::new();
        let mut fails: Vec<ProbeRecord> = Vec::new();
        let need = quorum.clamp(1, targets.len());

        for t in targets {
            let r = self.probe_http_inner(node, t, level, want_body).await;
            if r.outcome.ok {
                oks.push(r);
                if oks.len() >= need {
                    break;
                }
            } else {
                fails.push(r);
                // 剩余目标已不足以凑够票数 → 提前失败
                if fails.len() > targets.len() - need {
                    break;
                }
            }
        }

        if oks.len() >= need {
            oks.sort_by_key(|r| r.outcome.latency_ms.unwrap_or(u64::MAX));
            // 出口 IP 取第一条拿到的
            let ip = oks.iter().find_map(|r| r.outcome.exit_ip.clone());
            let mut best = oks.remove(0);
            best.outcome.exit_ip = ip.or(best.outcome.exit_ip);
            best
        } else {
            fails.into_iter().next().unwrap_or_else(|| {
                rec(node, level, &targets[0], Err("探测未执行".into()), None, None, None)
            })
        }
    }

    /// **L3 按需 URL 探测**（验收标准第一条）：对单个节点访问用户指定 URL。
    ///
    /// 桥接节点自动走 `probe_http_raw`（裸 SOCKS5 隧道 + 远程 DNS），
    /// 非桥接节点走 reqwest。路由逻辑在 `probe_http_inner`。
    pub async fn probe_url(&self, node: &Node, url: &str) -> ProbeRecord {
        let _p = self.sem.acquire().await;
        let mut r = self.probe_http_inner(node, url, ProbeLevel::L3, true).await;
        // 顺带回填出口 IP（若目标本身不返回 IP，则不做二次请求，保持"一次真实访问"语义）
        if r.outcome.ok && r.outcome.exit_ip.is_none() {
            r.outcome.exit_ip = None;
        }
        r
    }

    /// 裸 HTTP 探测：通过 `outbound::http_get` 经 SOCKS5 隧道发送 HTTP(S) 请求。
    /// DNS 由 SOCKS5 上游（sing-box）远程解析，不经过本地系统 DNS。
    async fn probe_http_raw(
        &self,
        node: &Node,
        url: &str,
        level: ProbeLevel,
        want_body: bool,
    ) -> ProbeRecord {
        let up = Self::upstream(node);
        let start = Instant::now();
        match outbound::http_get(&up, url, self.timeout, UA).await {
            Ok((status, body)) => {
                let ms = start.elapsed().as_millis() as u64;
                let ok = (200..400).contains(&status);
                let exit_ip = if want_body { extract_exit_ip(&body) } else { None };
                if ok {
                    rec(node, level, url, Ok(()), Some(ms), Some(status), exit_ip)
                } else {
                    rec(
                        node,
                        level,
                        url,
                        Err(format!("HTTP {status}")),
                        Some(ms),
                        Some(status),
                        exit_ip,
                    )
                }
            }
            Err(e) => rec(node, level, url, Err(e.to_string()), None, None, None),
        }
    }

    /// 批量按需探测：对一批节点并发访问同一个 URL，返回逐节点结果。
    pub async fn probe_url_batch(&self, nodes: &[Node], url: &str) -> Vec<ProbeRecord> {
        let futs = nodes.iter().map(|n| {
            let me = self.clone();
            let n = n.clone();
            let url = url.to_string();
            async move { me.probe_url(&n, &url).await }
        });
        futures::future::join_all(futs).await
    }

    /// 按层级派发（调度器使用）
    pub async fn probe_level(
        &self,
        node: &Node,
        level: ProbeLevel,
        cfg: &iprelay_core::config::ProbeCfg,
    ) -> ProbeRecord {
        match level {
            ProbeLevel::L0 => self.probe_l0(node, "www.gstatic.com:80").await,
            ProbeLevel::L1 => {
                self.probe_quorum(node, &cfg.l1_targets, cfg.quorum, ProbeLevel::L1, false).await
            }
            ProbeLevel::L2 => {
                self.probe_quorum(node, &cfg.l2_targets, cfg.quorum, ProbeLevel::L2, true).await
            }
            ProbeLevel::L3 => {
                let t = cfg
                    .full_targets
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "https://www.gstatic.com/generate_204".into());
                self.probe_http(node, &t, ProbeLevel::L3, false).await
            }
        }
    }

    /// Full 模式：一次完整 HTTPS 请求（多目标 quorum）
    pub async fn probe_full(
        &self,
        node: &Node,
        cfg: &iprelay_core::config::ProbeCfg,
    ) -> ProbeRecord {
        self.probe_quorum(node, &cfg.full_targets, 1, ProbeLevel::L2, true).await
    }
}

const UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

fn build_client(node: &Node, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .danger_accept_invalid_certs(false)
        // 探测不复用连接：避免旧连接掩盖节点已失效
        .pool_max_idle_per_host(0)
        .redirect(reqwest::redirect::Policy::limited(3));

    if node.proto != UpstreamProto::Direct {
        let proxy = reqwest::Proxy::all(node.proxy_url())
            .map_err(|e| format!("代理 URL 非法({}): {e}", node.proxy_url()))?;
        b = b.proxy(proxy);
    } else {
        b = b.no_proxy();
    }
    b.build().map_err(|e| format!("构建探测客户端失败: {e}"))
}

/// 从 cloudflare trace / ipify / httpbin 等常见响应中提取出口 IP
pub fn extract_exit_ip(body: &str) -> Option<String> {
    // 1) cloudflare /cdn-cgi/trace : 形如 "ip=1.2.3.4"
    for line in body.lines() {
        if let Some(v) = line.strip_prefix("ip=") {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    // 2) 纯文本 IP（ipify / ifconfig.me）
    let t = body.trim();
    if t.len() <= 45 && !t.is_empty() && t.chars().all(|c| c.is_ascii_hexdigit() || c == '.' || c == ':')
    {
        return Some(t.to_string());
    }
    // 3) JSON: {"origin":"1.2.3.4"} / {"ip":"1.2.3.4"}
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
        for k in ["origin", "ip", "query", "YourFuckingIPAddress"] {
            if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                return Some(s.split(',').next().unwrap_or(s).trim().to_string());
            }
        }
    }
    None
}

/// reqwest 错误转人话（前端直接展示）
fn friendly_err(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "超时".into();
    }
    if e.is_connect() {
        // 逐层找 source，取最底层原因
        let mut src: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(e);
        let mut last = e.to_string();
        while let Some(s) = src {
            last = s.to_string();
            src = s.source();
        }
        return format!("连接失败: {last}");
    }
    if e.is_request() {
        return format!("请求错误: {e}");
    }
    if e.is_body() || e.is_decode() {
        return format!("响应解析失败: {e}");
    }
    e.to_string()
}

#[allow(clippy::too_many_arguments)]
fn rec(
    node: &Node,
    level: ProbeLevel,
    target: &str,
    r: Result<(), String>,
    latency_ms: Option<u64>,
    http_status: Option<u16>,
    exit_ip: Option<String>,
) -> ProbeRecord {
    ProbeRecord {
        outcome: ProbeOutcome {
            node_id: node.id.clone(),
            endpoint: node.endpoint(),
            level,
            ok: r.is_ok(),
            latency_ms,
            http_status,
            exit_ip,
            error: r.err(),
            at: chrono::Utc::now().timestamp(),
        },
        target: target.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::types::{Health, NodeState};

    fn node(proto: UpstreamProto) -> Node {
        Node {
            id: "n1".into(),
            host: "127.0.0.1".into(),
            port: 1,
            username: Some("u".into()),
            password: Some("p".into()),
            proto,
            country: None,
            vendor: None,
            tags: vec![],
            weight: 100,
            state: NodeState::Pending,
            created_at: 0,
            updated_at: 0,
            expire_at: i64::MAX,
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Health::default(),
        }
    }

    #[test]
    fn exit_ip_from_cloudflare_trace() {
        let body = "fl=123abc\nh=www.cloudflare.com\nip=203.0.113.7\nts=1.0\n";
        assert_eq!(extract_exit_ip(body).as_deref(), Some("203.0.113.7"));
    }

    #[test]
    fn exit_ip_from_plain_text() {
        assert_eq!(extract_exit_ip("198.51.100.42\n").as_deref(), Some("198.51.100.42"));
    }

    #[test]
    fn exit_ip_from_json() {
        assert_eq!(
            extract_exit_ip(r#"{"origin":"198.51.100.9"}"#).as_deref(),
            Some("198.51.100.9")
        );
        assert_eq!(extract_exit_ip(r#"{"ip":"2001:db8::1"}"#).as_deref(), Some("2001:db8::1"));
    }

    #[test]
    fn exit_ip_none_for_html() {
        assert!(extract_exit_ip("<html><body>hello</body></html>").is_none());
    }

    #[test]
    fn build_client_uses_socks5h_for_socks_node() {
        let n = node(UpstreamProto::Socks5);
        assert!(n.proxy_url().starts_with("socks5h://"));
        assert!(build_client(&n, Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn build_client_ok_for_http_node() {
        let n = node(UpstreamProto::Http);
        assert!(build_client(&n, Duration::from_secs(1)).is_ok());
    }

    #[tokio::test]
    async fn probe_dead_endpoint_fails_fast() {
        // 127.0.0.1:1 必然连不上 → 应返回失败而不是 panic/挂死
        let p = Prober::new(4, 1200);
        let r = p.probe_l0(&node(UpstreamProto::Http), "example.com:80").await;
        assert!(!r.outcome.ok);
        assert!(r.outcome.error.is_some());
        assert_eq!(r.outcome.level as u8, ProbeLevel::L0 as u8);
    }

    #[tokio::test]
    async fn probe_url_on_dead_node_reports_error() {
        let p = Prober::new(4, 1200);
        let r = p.probe_url(&node(UpstreamProto::Http), "http://example.com/").await;
        assert!(!r.outcome.ok);
        assert!(r.outcome.error.is_some());
        assert_eq!(r.target, "http://example.com/");
    }

    #[tokio::test]
    async fn probe_quorum_all_fail_returns_failure() {
        let p = Prober::new(4, 800);
        let targets = vec!["http://a.invalid/".to_string(), "http://b.invalid/".to_string()];
        let r = p
            .probe_quorum(&node(UpstreamProto::Http), &targets, 2, ProbeLevel::L1, false)
            .await;
        assert!(!r.outcome.ok);
    }
}
