//! iprelay-dataplane —— 数据面：南向监听 + 混转矩阵 + 重试 + 被动健康。
//!
//! ## 混转矩阵（P0-4 验收）
//! ```text
//!            北向 →   HTTP CONNECT   SOCKS5      direct
//! 南向 ↓
//!   HTTP CONNECT        ✅            ✅          ✅
//!   HTTP 普通请求        ✅            ✅          ✅
//!   SOCKS5              ✅            ✅          ✅
//! ```
//! 南向解析出统一的 [`Target`]，北向由 `iprelay-proto::outbound` 按节点协议派发，
//! 两层完全解耦（借鉴 gost）。
//!
//! ## DNS 透传（硬约束）
//! 南向拿到域名后**绝不本地解析**，原样交给上游：
//! - 北向 HTTP：`CONNECT example.com:443`
//! - 北向 SOCKS5：ATYP=0x03 域名类型
//! 只有 `direct` 出站才会发生本地 DNS 解析。

use iprelay_core::config::Config;
use iprelay_core::directive::{self, Directives};
use iprelay_core::metrics::{self, names};
use iprelay_core::types::{Credential, Node, Strategy, UpstreamProto};
use iprelay_core::Error;
use iprelay_pool::Pool;
use iprelay_proto::inbound::{http as in_http, socks5 as in_socks5, InboundKind};
use iprelay_proto::outbound::{self, Upstream};
use iprelay_proto::{relay, Target};
use iprelay_selector::{SelectCtx, SelectError, Selector};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

// ---------------------------------------------------------------------------
// 监听器类型
// ---------------------------------------------------------------------------

/// 监听端口的协议类型。
///
/// 注意与 [`InboundKind`] 的区别：`InboundKind` 区分 `http_connect` / `http_forward`，
/// 那要等 HTTP 请求行解析完才知道；而端口在 bind 时就固定了，所以这里单独建模。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenKind {
    Http,
    Socks5,
}

impl ListenKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ListenKind::Http => "http",
            ListenKind::Socks5 => "socks5",
        }
    }
}

// ---------------------------------------------------------------------------
// 运行时上下文
// ---------------------------------------------------------------------------

pub struct DataPlane {
    pub pool: Arc<Pool>,
    pub selector: Selector,
    /// 南向凭据表：username(base) -> Credential
    creds: RwLock<HashMap<String, Credential>>,
    /// 粘性会话：sess key -> (node_id, 到期时间)
    sticky: dashmap::DashMap<String, (String, i64)>,
}

impl DataPlane {
    pub async fn new(pool: Arc<Pool>) -> Arc<Self> {
        let dp = Arc::new(DataPlane {
            pool,
            selector: Selector::new(),
            creds: RwLock::new(HashMap::new()),
            sticky: dashmap::DashMap::new(),
        });
        dp.reload_credentials().await;
        dp
    }

    pub async fn reload_credentials(&self) {
        match self.pool.store().load_credentials().await {
            Ok(list) => {
                let mut m = HashMap::new();
                for c in list {
                    m.insert(c.username.clone(), c);
                }
                tracing::info!(count = m.len(), "载入南向凭据");
                *self.creds.write() = m;
            }
            Err(e) => tracing::error!(error = %e, "载入凭据失败"),
        }
    }

    fn verify(&self, user: &str, pass: &str) -> Option<Credential> {
        let base = directive::parse_username(user).base;
        let c = self.creds.read().get(&base).cloned()?;
        if c.enabled && c.password == pass {
            Some(c)
        } else {
            None
        }
    }

    fn creds_empty(&self) -> bool {
        self.creds.read().is_empty()
    }
}

// ---------------------------------------------------------------------------
// 监听器
// ---------------------------------------------------------------------------

/// 启动 HTTP（CONNECT + 普通请求）监听
pub async fn serve_http(dp: Arc<DataPlane>, addr: &str) -> anyhow::Result<()> {
    let l = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "南向 HTTP 代理已监听（CONNECT + 普通请求）");
    accept_loop(dp, l, ListenKind::Http).await
}

/// 启动 SOCKS5 监听
pub async fn serve_socks5(dp: Arc<DataPlane>, addr: &str) -> anyhow::Result<()> {
    let l = TcpListener::bind(addr).await?;
    tracing::info!(%addr, "南向 SOCKS5 代理已监听");
    accept_loop(dp, l, ListenKind::Socks5).await
}

async fn accept_loop(dp: Arc<DataPlane>, l: TcpListener, kind: ListenKind) -> anyhow::Result<()> {
    loop {
        let (sock, peer) = match l.accept().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "accept 失败");
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
        };
        let max = dp.pool.config().server.max_connections;
        if max > 0 && dp.pool.conns.total_active() as u64 >= max {
            tracing::warn!(%peer, max, "达到最大连接数，拒绝");
            drop(sock);
            continue;
        }
        sock.set_nodelay(true).ok();
        let dp2 = dp.clone();
        tokio::spawn(async move {
            let _g = metrics::ActiveConnGuard::new(kind.as_str());
            metrics::counter(names::CONN_TOTAL, &[("inbound", kind.as_str())]).inc();
            dp2.pool
                .total_conns
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Err(e) = handle(dp2, sock, kind).await {
                tracing::debug!(%peer, error = %e, "连接处理结束");
            }
        });
    }
}

// ---------------------------------------------------------------------------
// 连接处理
// ---------------------------------------------------------------------------

/// 南向握手结果（两种入站协议归一）
struct Session {
    target: Target,
    /// 原始用户名（含指令）
    raw_user: Option<String>,
    cred: Option<Credential>,
    /// 普通 HTTP 请求需要重放的请求头 + 已读到的 body 前缀
    http: Option<(in_http::RequestHead, Vec<u8>)>,
}

async fn handle(dp: Arc<DataPlane>, mut sock: TcpStream, kind: ListenKind) -> anyhow::Result<()> {
    let cfg = dp.pool.config();
    let require_auth = cfg.auth.require_proxy_auth && !dp.creds_empty();

    // ---- 1. 南向握手 ----
    let sess = match kind {
        ListenKind::Socks5 => {
            let dp2 = dp.clone();
            let req = in_socks5::accept(&mut sock, require_auth, move |u, p| {
                if !require_auth {
                    return true;
                }
                dp2.verify(u, p).is_some()
            })
            .await;
            match req {
                Ok(r) => {
                    let cred = r.username.as_deref().and_then(|u| {
                        let base = directive::parse_username(u).base;
                        dp.creds.read().get(&base).cloned()
                    });
                    Session {
                        target: r.target,
                        raw_user: r.username,
                        cred,
                        http: None,
                    }
                }
                Err(e) => {
                    let _ = in_socks5::send_reply(&mut sock, in_socks5::error_to_rep(&e)).await;
                    return Err(e.into());
                }
            }
        }
        ListenKind::Http => {
            let (head, rest) = in_http::read_head(&mut sock).await?;
            let auth = head.proxy_auth();
            if require_auth {
                let ok = auth
                    .as_ref()
                    .map(|(u, p)| dp.verify(u, p).is_some())
                    .unwrap_or(false);
                if !ok {
                    let _ = in_http::send_error(
                        &mut sock,
                        407,
                        "Proxy Authentication Required",
                        "需要代理认证",
                    )
                    .await;
                    return Ok(());
                }
            }
            let target = match in_http::resolve_target(&head) {
                Ok(t) => t,
                Err(e) => {
                    let (s, r) = in_http::error_to_status(&e);
                    let _ = in_http::send_error(&mut sock, s, r, &e.to_string()).await;
                    return Err(e.into());
                }
            };
            let cred = auth.as_ref().and_then(|(u, _)| {
                let base = directive::parse_username(u).base;
                dp.creds.read().get(&base).cloned()
            });
            let is_connect = head.is_connect();
            Session {
                target,
                raw_user: auth.map(|(u, _)| u),
                cred,
                http: if is_connect { None } else { Some((head, rest)) },
            }
        }
    };

    // 精确的入站类型（用于指标 / 日志；HTTP 要等请求行解析完才知道是 CONNECT 还是普通转发）
    let inbound = match kind {
        ListenKind::Socks5 => InboundKind::Socks5,
        ListenKind::Http if sess.http.is_some() => InboundKind::HttpForward,
        ListenKind::Http => InboundKind::HttpConnect,
    };

    // ---- 2. 指令解析 ----
    let parsed = sess
        .raw_user
        .as_deref()
        .map(directive::parse_username)
        .unwrap_or_default();
    let d: Directives = parsed.directives;

    // ---- 3. 合规：域名白名单（C2，默认关闭） ----
    if let Err(msg) = compliance_check(&cfg, sess.cred.as_ref(), &sess.target) {
        metrics::counter(names::COMPLIANCE_BLOCK, &[]).inc();
        tracing::warn!(target = %sess.target.host_for_policy(), "%{msg}");
        deny(&mut sock, kind, 403, "Forbidden", &msg).await;
        return Ok(());
    }

    // ---- 4. 选节点 + 建上游 + 失败重试 ----
    let started = Instant::now();
    let max_retry = d
        .retry
        .unwrap_or(cfg.selector.max_retry_nodes)
        .min(cfg.selector.max_retry_nodes.max(1)) as usize;

    let sticky_key = d.session.clone();
    let mut excluded: Vec<String> = Vec::new();
    let mut upstream_stream: Option<(outbound::Conn, Arc<Node>)> = None;
    let mut last_err: Option<String> = None;

    for attempt in 0..=max_retry {
        let snap = dp.pool.snapshot();
        let ctx = SelectCtx {
            strategy: d.strategy.unwrap_or(cfg.selector.strategy),
            directives: d.clone(),
            hash_key: sticky_key
                .clone()
                .or_else(|| Some(sess.target.host_for_policy())),
            exclude: excluded.clone(),
            allow_backup: cfg.selector.allow_degraded_fallback,
        };

        // 粘性会话优先：同一 sess 尽量固定同一出口 IP
        let pinned = sticky_key.as_ref().and_then(|k| {
            dp.sticky.get(k).and_then(|v| {
                let (id, exp) = v.value().clone();
                if chrono::Utc::now().timestamp() < exp && !excluded.contains(&id) {
                    snap.nodes.iter().find(|n| n.id == id).cloned()
                } else {
                    None
                }
            })
        });

        let node = match pinned {
            Some(n) => n,
            None => match dp.selector.select(&snap, &ctx, dp.pool.conns.as_ref()) {
                Ok(n) => n,
                Err(e) => {
                    metrics::counter(names::SELECT_FAIL, &[("reason", select_reason(&e))]).inc();
                    last_err = Some(e.to_string());
                    break;
                }
            },
        };

        let up = if let Some(bp) = node.bridge_port {
            // 桥接节点走本地 sing-box SOCKS5
            Upstream {
                host: "127.0.0.1".into(),
                port: bp,
                username: None,
                password: None,
                proto: UpstreamProto::Socks5,
                tls: false,
                skip_cert_verify: false,
            }
        } else {
            Upstream {
                host: node.host.clone(),
                port: node.port,
                username: node.username.clone(),
                password: node.password.clone(),
                proto: node.proto,
                tls: node.tls,
                skip_cert_verify: node.skip_cert_verify,
            }
        };
        let dial_start = Instant::now();
        // 普通 HTTP 转发 + 北向 HTTP 代理：走 forward 模式（直连代理、发 absolute-URI），
        // 不再套 CONNECT 隧道——否则 absolute-URI 会被原样转发给源站，源站收到的是
        // `GET http://host/path` 而非 `GET /path`，且上游凭据也会被迫进隧道。
        // 其它情形（南向 CONNECT、北向 SOCKS5/direct）维持既有建连方式。
        // 桥接节点走 SOCKS5 出站，不走 HTTP forward 模式
        let use_forward_mode = sess.http.is_some()
            && node.proto == UpstreamProto::Http
            && node.bridge_port.is_none();
        let r = if use_forward_mode {
            outbound::connect_forward(&up, Duration::from_millis(cfg.server.dial_timeout_ms)).await
        } else {
            outbound::connect(
                &up,
                &sess.target,
                Duration::from_millis(cfg.server.dial_timeout_ms),
            )
            .await
        };

        match r {
            Ok(s) => {
                metrics::counter(names::UPSTREAM_DIAL, &[("result", "ok")]).inc();
                dp.pool.passive_report(
                    &node.id,
                    true,
                    dial_start.elapsed().as_millis() as u64,
                    None,
                );
                if let Some(k) = &sticky_key {
                    let exp = chrono::Utc::now().timestamp() + cfg.selector.sticky_ttl_secs as i64;
                    dp.sticky.insert(k.clone(), (node.id.clone(), exp));
                }
                upstream_stream = Some((s, node));
                break;
            }
            Err(e) => {
                metrics::counter(names::UPSTREAM_DIAL, &[("result", "fail")]).inc();
                dp.pool
                    .passive_report(&node.id, false, 0, Some(e.to_string()));
                tracing::debug!(
                    attempt,
                    node = %node.endpoint(),
                    target = %sess.target.host_for_policy(),
                    error = %e,
                    "上游建连失败，换节点重试"
                );
                excluded.push(node.id.clone());
                last_err = Some(e.to_string());
            }
        }
    }

    let (mut upstream, node) = match upstream_stream {
        Some(v) => v,
        None => {
            let msg = last_err.unwrap_or_else(|| "无可用节点".into());
            deny(&mut sock, kind, 502, "Bad Gateway", &msg).await;
            return Ok(());
        }
    };

    // ---- 5. 通知南向握手成功 ----
    match kind {
        ListenKind::Socks5 => {
            in_socks5::send_reply(&mut sock, in_socks5::rep::SUCCEEDED).await?;
        }
        ListenKind::Http => {
            if let Some((head, rest)) = &sess.http {
                // 普通 HTTP：重建请求发往上游
                // 桥接节点走 SOCKS5 隧道，使用 Origin 形式且无代理认证
                let form = if node.bridge_port.is_none()
                    && node.proto == iprelay_core::types::UpstreamProto::Http
                {
                    in_http::UpstreamForm::HttpProxy
                } else {
                    in_http::UpstreamForm::Origin
                };
                let auth = if node.bridge_port.is_some() {
                    None
                } else {
                    match (&node.username, &node.password) {
                        (Some(u), Some(p)) => Some((u.as_str(), p.as_str())),
                        _ => None,
                    }
                };
                let bytes = in_http::build_upstream_request(head, form, auth);
                upstream.write_all(&bytes).await?;
                if !rest.is_empty() {
                    upstream.write_all(rest).await?;
                }
                upstream.flush().await?;
            } else {
                in_http::send_connect_established(&mut sock).await?;
            }
        }
    }

    // ---- 6. 双向转发 ----
    let _conn = dp.pool.conns.acquire(&node.id);
    let idle = if cfg.server.idle_timeout_secs > 0 {
        Some(Duration::from_secs(cfg.server.idle_timeout_secs))
    } else {
        None
    };
    let stats = relay::bidirectional(&mut sock, &mut upstream, idle).await;
    dp.pool.add_traffic(stats.bytes_up, stats.bytes_down);

    tracing::info!(
        inbound = inbound.as_str(),
        node = %node.endpoint(),
        upstream_proto = %node.proto,
        target = %sess.target.host_for_policy(),
        up = stats.bytes_up,
        down = stats.bytes_down,
        ms = started.elapsed().as_millis() as u64,
        timed_out = stats.timed_out,
        "转发完成"
    );

    // 被动健康：转发过程中一个字节都没回来，多半是上游有问题
    if stats.bytes_down == 0 && stats.bytes_up > 0 {
        dp.pool
            .passive_report(&node.id, false, 0, Some("上游无响应数据".into()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 合规检查（C2：默认关闭）
// ---------------------------------------------------------------------------

/// 返回 `Err(原因)` 表示应拦截。
pub fn compliance_check(cfg: &Config, cred: Option<&Credential>, target: &Target) -> Result<(), String> {
    if !cfg.compliance.domain_whitelist_enforce {
        return Ok(());
    }
    let host = target.host_for_policy().to_lowercase();
    // 凭据级白名单优先，为空则用全局白名单
    let list: &[String] = match cred {
        Some(c) if !c.allowed_domains.is_empty() => &c.allowed_domains,
        _ => &cfg.compliance.global_allowed_domains,
    };
    if list.is_empty() {
        return Ok(());
    }
    let hit = list.iter().any(|d| {
        let d = d.trim().trim_start_matches('.').to_lowercase();
        !d.is_empty() && (host == d || host.ends_with(&format!(".{d}")))
    });
    if hit {
        Ok(())
    } else {
        Err(format!("目标 {host} 不在授权域名白名单内，已拦截"))
    }
}

fn select_reason(e: &SelectError) -> &'static str {
    match e {
        SelectError::EmptyPool => "empty_pool",
        SelectError::AllExcluded => "all_excluded",
        SelectError::NoMatch(_) => "no_match",
    }
}

async fn deny(sock: &mut TcpStream, kind: ListenKind, status: u16, reason: &str, msg: &str) {
    match kind {
        ListenKind::Http => {
            let _ = in_http::send_error(sock, status, reason, msg).await;
        }
        ListenKind::Socks5 => {
            let code = if status == 403 {
                in_socks5::rep::NOT_ALLOWED
            } else {
                in_socks5::rep::GENERAL_FAILURE
            };
            let _ = in_socks5::send_reply(sock, code).await;
        }
    }
    tracing::warn!(status, msg, "拒绝请求");
}

/// 兜底：把 `Error` 转成人类可读串（供上层日志）
pub fn err_text(e: &Error) -> String {
    e.to_string()
}

/// 供调用方构造默认策略上下文（测试/工具使用）
pub fn default_ctx(strategy: Strategy) -> SelectCtx {
    SelectCtx {
        strategy,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::config::Config;

    fn cred(domains: &[&str]) -> Credential {
        Credential {
            id: "c".into(),
            username: "u".into(),
            password: "p".into(),
            enabled: true,
            remark: String::new(),
            authorization_no: "AUTH-1".into(),
            allowed_domains: domains.iter().map(|s| s.to_string()).collect(),
            max_conns: 0,
            pool_tags: vec![],
            created_at: 0,
        }
    }

    #[test]
    fn whitelist_disabled_allows_everything() {
        let cfg = Config::default(); // domain_whitelist_enforce = false
        let t = Target::parse_host_port("evil.example.com:443", None).unwrap();
        assert!(compliance_check(&cfg, Some(&cred(&["github.com"])), &t).is_ok());
    }

    #[test]
    fn whitelist_enforced_blocks_unlisted() {
        let mut cfg = Config::default();
        cfg.compliance.domain_whitelist_enforce = true;
        let c = cred(&["github.com"]);

        let ok = Target::parse_host_port("github.com:443", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &ok).is_ok());

        // 子域名放行
        let sub = Target::parse_host_port("api.github.com:443", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &sub).is_ok());

        // 后缀伪造不放行
        let fake = Target::parse_host_port("notgithub.com:443", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &fake).is_err());

        let bad = Target::parse_host_port("evil.com:443", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &bad).is_err());
    }

    #[test]
    fn whitelist_falls_back_to_global_when_cred_empty() {
        let mut cfg = Config::default();
        cfg.compliance.domain_whitelist_enforce = true;
        cfg.compliance.global_allowed_domains = vec!["example.org".into()];
        let c = cred(&[]);

        let ok = Target::parse_host_port("example.org:80", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &ok).is_ok());
        let bad = Target::parse_host_port("example.net:80", None).unwrap();
        assert!(compliance_check(&cfg, Some(&c), &bad).is_err());
    }

    #[test]
    fn empty_whitelist_means_unrestricted() {
        let mut cfg = Config::default();
        cfg.compliance.domain_whitelist_enforce = true;
        // 凭据与全局都为空 → 不限制
        let t = Target::parse_host_port("anything.com:80", None).unwrap();
        assert!(compliance_check(&cfg, Some(&cred(&[])), &t).is_ok());
    }
}
