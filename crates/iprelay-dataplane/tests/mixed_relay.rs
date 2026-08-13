//! 混转矩阵端到端验收测试。
//!
//! 全程只用回环地址，不依赖公网：
//! ```text
//!   客户端 ──南向──▶ iprelay ──北向──▶ 上游代理（本测试自己起的真代理） ──▶ 源站
//! ```
//!
//! 覆盖 3×3 = 9 格：
//! ```text
//!            北向 →   HTTP 代理    SOCKS5 代理    direct
//! 南向 ↓
//!   HTTP CONNECT        ✅            ✅            ✅
//!   HTTP 普通请求        ✅            ✅            ✅
//!   SOCKS5              ✅            ✅            ✅
//! ```
//! 上游代理会**校验凭据**，因此顺带验证了中转站把节点账密正确带给了上游。

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use iprelay_core::config::Config;
use iprelay_core::types::{Node, NodeState, UpstreamProto};
use iprelay_dataplane::DataPlane;
use iprelay_pool::Pool;
use iprelay_proto::inbound::{http as in_http, socks5 as in_socks5};
use iprelay_proto::relay;
use iprelay_store::Store;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

// 并发测试时保证每个用例的临时目录绝对唯一（pid + 纳秒在 Windows 上会碰撞）
static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

// ===========================================================================
// 测试替身：源站 / 上游 HTTP 代理 / 上游 SOCKS5 代理
// ===========================================================================

/// 极简源站：任何请求都回 `ORIGIN-OK <请求行>`
async fn spawn_origin() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let Some(head) = read_head_raw(&mut s).await else {
                    return;
                };
                let first = head.lines().next().unwrap_or("").trim().to_string();
                let body = format!("ORIGIN-OK|{first}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(resp.as_bytes()).await;
                let _ = s.flush().await;
            });
        }
    });
    addr
}

async fn read_head_raw(s: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            return Some(String::from_utf8_lossy(&buf).to_string());
        }
        if buf.len() > 32 * 1024 {
            return None;
        }
    }
}

/// 上游 HTTP 代理：要求 Basic 认证，支持 CONNECT 与 absolute-URI 转发
async fn spawn_http_upstream(user: &'static str, pass: &'static str, hits: Arc<AtomicUsize>) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else {
                return;
            };
            let hits = hits.clone();
            tokio::spawn(async move {
                let Ok((head, rest)) = in_http::read_head(&mut c).await else {
                    return;
                };
                match head.proxy_auth() {
                    Some((u, p)) if u == user && p == pass => {}
                    _ => {
                        let _ = in_http::send_error(&mut c, 407, "Proxy Authentication Required", "up-auth")
                            .await;
                        return;
                    }
                }
                let Ok(t) = in_http::resolve_target(&head) else {
                    return;
                };
                let Ok(mut up) = TcpStream::connect(t.to_string()).await else {
                    let _ = in_http::send_error(&mut c, 502, "Bad Gateway", "dial fail").await;
                    return;
                };
                hits.fetch_add(1, Ordering::Relaxed);
                if head.is_connect() {
                    let _ = in_http::send_connect_established(&mut c).await;
                } else {
                    // 上游代理 → 源站：改写为 origin-form
                    let bytes = in_http::build_upstream_request(&head, in_http::UpstreamForm::Origin, None);
                    let _ = up.write_all(&bytes).await;
                    if !rest.is_empty() {
                        let _ = up.write_all(&rest).await;
                    }
                    let _ = up.flush().await;
                }
                let _ = relay::bidirectional(&mut c, &mut up, Some(Duration::from_secs(10))).await;
            });
        }
    });
    addr
}

/// 上游 SOCKS5 代理：RFC1928 + RFC1929，强制认证
async fn spawn_socks5_upstream(user: &'static str, pass: &'static str, hits: Arc<AtomicUsize>) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else {
                return;
            };
            let hits = hits.clone();
            tokio::spawn(async move {
                let req = match in_socks5::accept(&mut c, true, |u, p| u == user && p == pass).await {
                    Ok(r) => r,
                    Err(_) => return,
                };
                let Ok(mut up) = TcpStream::connect(req.target.to_string()).await else {
                    let _ = in_socks5::send_reply(&mut c, in_socks5::rep::HOST_UNREACHABLE).await;
                    return;
                };
                hits.fetch_add(1, Ordering::Relaxed);
                let _ = in_socks5::send_reply(&mut c, in_socks5::rep::SUCCEEDED).await;
                let _ = relay::bidirectional(&mut c, &mut up, Some(Duration::from_secs(10))).await;
            });
        }
    });
    addr
}

// ===========================================================================
// 装配 iprelay
// ===========================================================================

struct Fixture {
    http_in: SocketAddr,
    socks_in: SocketAddr,
    origin: SocketAddr,
    node_http: String,
    node_socks: String,
    node_direct: String,
    http_hits: Arc<AtomicUsize>,
    socks_hits: Arc<AtomicUsize>,
    pool: Arc<Pool>,
}

fn mknode(id_host: &str, port: u16, proto: UpstreamProto, user: Option<&str>, pass: Option<&str>) -> Node {
    let now = chrono::Utc::now().timestamp();
    Node {
        id: iprelay_core::types::make_node_id(id_host, port, user),
        host: id_host.into(),
        port,
        username: user.map(|s| s.to_string()),
        password: pass.map(|s| s.to_string()),
        proto,
        country: None,
        vendor: None,
        tags: vec![],
        weight: 100,
        state: NodeState::Pending,
        created_at: now,
        updated_at: now,
        expire_at: now + 86_400,
        draining_since: None,
        disabled: false,
        raw_config: None,
        subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Default::default(),
        }
}

async fn setup() -> Fixture {
    let origin = spawn_origin().await;
    let http_hits = Arc::new(AtomicUsize::new(0));
    let socks_hits = Arc::new(AtomicUsize::new(0));
    let up_http = spawn_http_upstream("upuser", "uppass", http_hits.clone()).await;
    let up_socks = spawn_socks5_upstream("s5user", "s5pass", socks_hits.clone()).await;

    let dir = std::env::temp_dir().join(format!(
        "iprelay-it-{}-{}-{}",
        std::process::id(),
        DIR_SEQ.fetch_add(1, Ordering::SeqCst),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let mut cfg = Config::default();
    cfg.storage.data_dir = dir.to_string_lossy().to_string();
    cfg.auth.require_proxy_auth = false; // 矩阵测试聚焦转发，南向认证单独测
    cfg.probe.enabled = false;
    cfg.server.dial_timeout_ms = 5_000;
    cfg.server.idle_timeout_secs = 10;

    let store = Store::connect("", &cfg.storage.data_dir, "it-key").await.unwrap();
    let pool = Pool::new(cfg.clone(), store).await;

    let n_http = mknode(&up_http.ip().to_string(), up_http.port(), UpstreamProto::Http, Some("upuser"), Some("uppass"));
    let n_socks = mknode(&up_socks.ip().to_string(), up_socks.port(), UpstreamProto::Socks5, Some("s5user"), Some("s5pass"));
    // direct 节点：不经任何代理，中转站自己连目标（host/port 仅作占位标识）
    let n_direct = mknode("127.0.0.1", 1, UpstreamProto::Direct, None, None);

    let (id_http, id_socks, id_direct) = (n_http.id.clone(), n_socks.id.clone(), n_direct.id.clone());
    pool.import(vec![n_http, n_socks, n_direct]).await.unwrap();
    // 手动置为 HEALTHY（本测试关掉了探测）
    for id in [&id_http, &id_socks, &id_direct] {
        pool.passive_report(id, true, 3, None);
    }
    pool.rebuild_snapshot();
    assert_eq!(pool.snapshot().nodes.len(), 3, "三个节点都应可分配");

    let dp = DataPlane::new(pool.clone()).await;

    let hl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_in = hl.local_addr().unwrap();
    drop(hl);
    let sl = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socks_in = sl.local_addr().unwrap();
    drop(sl);

    {
        let d = dp.clone();
        let a = http_in.to_string();
        tokio::spawn(async move {
            let _ = iprelay_dataplane::serve_http(d, &a).await;
        });
    }
    {
        let d = dp.clone();
        let a = socks_in.to_string();
        tokio::spawn(async move {
            let _ = iprelay_dataplane::serve_socks5(d, &a).await;
        });
    }
    // 等监听就绪
    for _ in 0..50 {
        if TcpStream::connect(http_in).await.is_ok() && TcpStream::connect(socks_in).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    Fixture {
        http_in,
        socks_in,
        origin,
        node_http: id_http,
        node_socks: id_socks,
        node_direct: id_direct,
        http_hits,
        socks_hits,
        pool,
    }
}

// ===========================================================================
// 三种南向客户端
// ===========================================================================

/// 南向 HTTP CONNECT：建隧道后在隧道里发 origin-form 请求
async fn via_http_connect(inbound: SocketAddr, origin: SocketAddr, user: &str) -> String {
    let mut c = TcpStream::connect(inbound).await.unwrap();
    let auth = B64.encode(format!("{user}:pw").as_bytes());
    let req = format!(
        "CONNECT {origin} HTTP/1.1\r\nHost: {origin}\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
    );
    c.write_all(req.as_bytes()).await.unwrap();
    let head = read_until_headers(&mut c).await;
    assert!(head.starts_with("HTTP/1.1 200"), "CONNECT 未建立: {head}");

    c.write_all(format!("GET /tunnel HTTP/1.1\r\nHost: {origin}\r\nConnection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    read_all(&mut c).await
}

/// 南向 HTTP 普通转发：absolute-URI
async fn via_http_forward(inbound: SocketAddr, origin: SocketAddr, user: &str) -> String {
    let mut c = TcpStream::connect(inbound).await.unwrap();
    let auth = B64.encode(format!("{user}:pw").as_bytes());
    let req = format!(
        "GET http://{origin}/plain HTTP/1.1\r\nHost: {origin}\r\nProxy-Authorization: Basic {auth}\r\nConnection: close\r\n\r\n"
    );
    c.write_all(req.as_bytes()).await.unwrap();
    read_all(&mut c).await
}

/// 南向 SOCKS5：用户名携带选路指令
async fn via_socks5(inbound: SocketAddr, origin: SocketAddr, user: &str) -> String {
    let mut c = TcpStream::connect(inbound).await.unwrap();
    // 方法协商：提供 no-auth + userpass
    c.write_all(&[0x05, 0x02, 0x00, 0x02]).await.unwrap();
    let mut sel = [0u8; 2];
    c.read_exact(&mut sel).await.unwrap();
    assert_eq!(sel[0], 0x05);
    if sel[1] == 0x02 {
        let mut b = vec![0x01, user.len() as u8];
        b.extend_from_slice(user.as_bytes());
        b.push(2);
        b.extend_from_slice(b"pw");
        c.write_all(&b).await.unwrap();
        let mut ar = [0u8; 2];
        c.read_exact(&mut ar).await.unwrap();
        assert_eq!(ar[1], 0x00, "SOCKS5 认证被拒");
    }
    // CONNECT 到 origin（IPv4 字面量）
    let ip = match origin.ip() {
        std::net::IpAddr::V4(v) => v.octets(),
        _ => panic!("测试仅用 IPv4"),
    };
    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&ip);
    req.extend_from_slice(&origin.port().to_be_bytes());
    c.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    c.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0x00, "SOCKS5 CONNECT 失败 rep={}", rep[1]);

    c.write_all(format!("GET /socks HTTP/1.1\r\nHost: {origin}\r\nConnection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    read_all(&mut c).await
}

async fn read_until_headers(c: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut ch = [0u8; 512];
    loop {
        let n = c.read(&mut ch).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&ch[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

async fn read_all(c: &mut TcpStream) -> String {
    let mut s = String::new();
    let mut ch = [0u8; 4096];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, c.read(&mut ch)).await {
            Ok(Ok(0)) | Err(_) => break,
            Ok(Ok(n)) => s.push_str(&String::from_utf8_lossy(&ch[..n])),
            Ok(Err(_)) => break,
        }
        if s.contains("ORIGIN-OK") {
            break;
        }
    }
    s
}

// ===========================================================================
// 用例
// ===========================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_matrix_3x3_all_pass() {
    let f = setup().await;

    let cases: [(&str, &str); 3] = [
        ("HTTP 上游", &f.node_http),
        ("SOCKS5 上游", &f.node_socks),
        ("direct 上游", &f.node_direct),
    ];

    for (label, node_id) in cases {
        // 用户名指令 `-node_<id>` 精确钉住北向节点，逐格验证
        let user = format!("crawler-node_{node_id}");

        let a = via_http_connect(f.http_in, f.origin, &user).await;
        assert!(a.contains("ORIGIN-OK"), "[南向 HTTP CONNECT × {label}] 失败: {a}");

        let b = via_http_forward(f.http_in, f.origin, &user).await;
        assert!(b.contains("ORIGIN-OK"), "[南向 HTTP 普通 × {label}] 失败: {b}");

        let c = via_socks5(f.socks_in, f.origin, &user).await;
        assert!(c.contains("ORIGIN-OK"), "[南向 SOCKS5 × {label}] 失败: {c}");
    }

    // 上游代理确实被打到了（每个上游 3 次 = 三种南向各一次）
    assert_eq!(f.http_hits.load(Ordering::Relaxed), 3, "HTTP 上游应被命中 3 次");
    assert_eq!(f.socks_hits.load(Ordering::Relaxed), 3, "SOCKS5 上游应被命中 3 次");

    // 流量计数应有增长
    let st = f.pool.stats();
    assert!(st.bytes_up > 0 && st.bytes_down > 0, "流量统计应非零: {st:?}");
}

/// 普通 HTTP 转发到 HTTP 上游时，必须保留 absolute-URI 并带上上游 Proxy-Authorization。
/// 上游代理会校验凭据，能拿到 ORIGIN-OK 就说明这条链路是对的。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_forward_carries_upstream_credentials() {
    let f = setup().await;
    let user = format!("crawler-node_{}", f.node_http);
    let body = via_http_forward(f.http_in, f.origin, &user).await;
    assert!(body.contains("ORIGIN-OK"), "上游凭据未正确携带: {body}");
    // 源站看到的应该是 origin-form（被上游代理改写过）
    assert!(body.contains("GET /plain"), "源站应收到 origin-form: {body}");
}

/// 节点全部不可用时，南向要返回明确错误而不是挂死。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_available_node_returns_error() {
    let f = setup().await;
    // 指定一个不存在的节点 ID
    let user = "crawler-node_ffffffffffffffff";

    let mut c = TcpStream::connect(f.http_in).await.unwrap();
    let auth = B64.encode(format!("{user}:pw").as_bytes());
    let req = format!(
        "CONNECT {0} HTTP/1.1\r\nHost: {0}\r\nProxy-Authorization: Basic {auth}\r\n\r\n",
        f.origin
    );
    c.write_all(req.as_bytes()).await.unwrap();
    let head = read_until_headers(&mut c).await;
    assert!(
        head.starts_with("HTTP/1.1 502") || head.starts_with("HTTP/1.1 503"),
        "应返回网关错误，实际: {head}"
    );

    // SOCKS5 侧应回非 0 的 rep
    let mut s = TcpStream::connect(f.socks_in).await.unwrap();
    s.write_all(&[0x05, 0x02, 0x00, 0x02]).await.unwrap();
    let mut sel = [0u8; 2];
    s.read_exact(&mut sel).await.unwrap();
    if sel[1] == 0x02 {
        let mut b = vec![0x01, user.len() as u8];
        b.extend_from_slice(user.as_bytes());
        b.push(2);
        b.extend_from_slice(b"pw");
        s.write_all(&b).await.unwrap();
        let mut ar = [0u8; 2];
        s.read_exact(&mut ar).await.unwrap();
    }
    let ip = match f.origin.ip() {
        std::net::IpAddr::V4(v) => v.octets(),
        _ => unreachable!(),
    };
    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&ip);
    req.extend_from_slice(&f.origin.port().to_be_bytes());
    s.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    assert_ne!(rep[1], 0x00, "无可用节点时 SOCKS5 不应回成功");
}

/// 会话粘性：同一 `sess_` 标识多次请求应固定同一出口节点。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sticky_session_pins_same_exit() {
    let f = setup().await;
    // 只留 HTTP 与 SOCKS5 两个真代理参与轮换，direct 禁用，便于观察分布
    f.pool.set_disabled(&f.node_direct, true);
    f.pool.rebuild_snapshot();

    let user = "crawler-sess_pin1";
    for _ in 0..6 {
        let r = via_http_connect(f.http_in, f.origin, user).await;
        assert!(r.contains("ORIGIN-OK"));
    }
    let h = f.http_hits.load(Ordering::Relaxed);
    let s = f.socks_hits.load(Ordering::Relaxed);
    assert_eq!(h + s, 6, "总请求数应为 6");
    assert!(
        h == 0 || s == 0,
        "粘性会话应固定同一出口，实际 http={h} socks={s}"
    );
}
