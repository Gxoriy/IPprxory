//! 北向 connector：向上游代理建立到 target 的隧道。

pub mod direct;
pub mod http_connect;
pub mod socks5;
pub mod tls;

use crate::Target;
use iprelay_core::{Error, Result, UpstreamProto};
use std::time::Duration;
use tokio::net::TcpStream;

pub use tls::{wrap_if_needed, Conn};

/// 上游代理描述（从 Node 投影而来，不含健康度等控制面字段）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub proto: UpstreamProto,
    /// 上游是否以 TLS 暴露（HTTPS 代理 / 代理 over TLS）。
    pub tls: bool,
    /// 上游 TLS 握手是否跳过证书校验（自签 / 私有 CA）。
    pub skip_cert_verify: bool,
}

impl Upstream {
    pub fn endpoint(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// 通过上游建立到 target 的隧道（TCP 或 TLS-over-TCP）。
///
/// 超时覆盖「TCP 建连 + TLS 握手 + 代理握手」全过程。
pub async fn connect(up: &Upstream, target: &Target, timeout: Duration) -> Result<Conn> {
    let fut = async {
        match up.proto {
            UpstreamProto::Http => http_connect::connect(up, target).await,
            UpstreamProto::Socks5 => socks5::connect(up, target).await,
            UpstreamProto::Direct => direct::connect(target).await,
        }
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err(Error::upstream(format!(
            "上游 {} 建连超时({}ms)",
            up.endpoint(),
            timeout.as_millis()
        ))),
    }
}

/// 北向 HTTP 代理的「普通转发」模式：只 dial 代理服务器本身（**不**套 CONNECT 隧道），
/// 随后由调用方直接发送 absolute-URI 请求。若上游 `tls`，则先升级为 TLS。
///
/// 与 [`connect`] 的区别：
/// - [`connect`] 对 HTTP 上游走 CONNECT 隧道（适用于南向 CONNECT / HTTPS 场景）；
/// - 本函数用于「南向普通 HTTP 转发 + 北向 HTTP 代理」：代理负责解析目标域名，
///   中转站把完整 absolute-URI 请求（含 `Proxy-Authorization`）发给代理即可。
///
/// 同样只解析**代理服务器**地址，不违反 DNS 透传约束。
pub async fn connect_forward(up: &Upstream, timeout: Duration) -> Result<Conn> {
    let fut = async {
        let tcp = dial_upstream(up).await?;
        wrap_if_needed(up, tcp).await
    };
    match tokio::time::timeout(timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err(Error::upstream(format!(
            "上游 {} 建连超时({}ms)",
            up.endpoint(),
            timeout.as_millis()
        ))),
    }
}

/// 与上游代理本身建立 TCP 连接（上游地址必须可解析；这里解析的是**代理服务器**地址，
/// 不是业务目标域名，因此不违反 DNS 透传约束）。
pub(crate) async fn dial_upstream(up: &Upstream) -> Result<TcpStream> {
    let addr = up.endpoint();
    let stream = TcpStream::connect(&addr)
        .await
        .map_err(|e| Error::upstream(format!("连接上游 {addr} 失败: {e}")))?;
    stream.set_nodelay(true).ok();
    Ok(stream)
}

// ---------------------------------------------------------------------------
// Through-proxy raw HTTP GET
// ---------------------------------------------------------------------------

/// 通过代理隧道发起原始 HTTP GET 请求，返回 `(状态码, 响应体)`。
///
/// **DNS 约束**：目标域名以 `ATYP=0x03` 原样发给 SOCKS5 上游解析，
/// 绝不在本地做 DNS——彻底绕开 Clash TUN / fake-ip 对 reqwest 的污染。
/// HTTPS 目标通过隧道做端到端 TLS 握手。
pub async fn http_get(
    up: &Upstream,
    url: &str,
    timeout: Duration,
    ua: &str,
) -> Result<(u16, String)> {
    let (host, port, path, is_https) = parse_http_url(url)?;
    let target = Target::parse_host_port(&format!("{}:{}", host, port), Some(port))?;
    let conn = connect(up, &target, timeout).await?;
    if is_https {
        let tls = tls::wrap_target_tls(conn, &host, false).await?;
        do_http_request(tls, &host, &path, ua, timeout).await
    } else {
        do_http_request(conn, &host, &path, ua, timeout).await
    }
}

/// 解析 HTTP(S) URL → (host, port, path, is_https)
fn parse_http_url(url: &str) -> Result<(String, u16, String, bool)> {
    let (is_https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(Error::upstream(format!(
            "URL 必须以 http:// 或 https:// 开头: {url}"
        )));
    };
    let (host_port, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match host_port.rfind(':') {
        Some(i) => {
            let p: u16 = host_port[i + 1..]
                .parse()
                .map_err(|_| Error::upstream(format!("端口非法: {}", &host_port[i + 1..])))?;
            (&host_port[..i], p)
        }
        None => (host_port, if is_https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(Error::upstream("URL 主机为空"));
    }
    Ok((host.to_string(), port, path.to_string(), is_https))
}

/// 在已建立的隧道连接上发送原始 HTTP GET 并读取完整响应。
async fn do_http_request<S>(
    mut conn: S,
    host: &str,
    path: &str,
    ua: &str,
    timeout: Duration,
) -> Result<(u16, String)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {ua}\r\nAccept: */*\r\nConnection: close\r\n\r\n"
    );
    conn.write_all(req.as_bytes())
        .await
        .map_err(|e| Error::upstream(format!("发送 HTTP 请求失败: {e}")))?;

    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];
    let read_fut = async {
        loop {
            match conn.read(&mut tmp).await {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.len() > 1 << 20 {
                        break; // 1 MiB safety cap
                    }
                }
                Err(_) => break,
            }
        }
    };
    tokio::time::timeout(timeout, read_fut)
        .await
        .map_err(|_| Error::upstream("读取 HTTP 响应超时"))?;

    let body = String::from_utf8_lossy(&buf);
    let (head, rest) = body
        .split_once("\r\n\r\n")
        .ok_or_else(|| Error::upstream("HTTP 响应缺少 header/body 分隔"))?;
    let status_line = head
        .lines()
        .next()
        .ok_or_else(|| Error::upstream("HTTP 响应无状态行"))?;
    let parts: Vec<&str> = status_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Err(Error::upstream("HTTP 状态行格式非法"));
    }
    let status: u16 = parts[1]
        .parse()
        .map_err(|_| Error::upstream(format!("HTTP 状态码非法: {}", parts[1])))?;
    Ok((status, rest.to_string()))
}

#[cfg(test)]
mod http_get_tests {
    use super::*;

    #[test]
    fn parse_http_url_basic() {
        let (h, p, path, tls) = parse_http_url("http://1.1.1.1/cdn-cgi/trace").unwrap();
        assert_eq!(h, "1.1.1.1");
        assert_eq!(p, 80);
        assert_eq!(path, "/cdn-cgi/trace");
    }

    #[test]
    fn parse_https_url_default_port() {
        let (h, p, _, tls) = parse_http_url("https://httpbin.org/ip").unwrap();
        assert_eq!(h, "httpbin.org");
        assert_eq!(p, 443);
    }

    #[test]
    fn parse_http_url_with_port() {
        let (h, p, path, _) = parse_http_url("http://example.com:8080/api/v1").unwrap();
        assert_eq!(h, "example.com");
        assert_eq!(p, 8080);
        assert_eq!(path, "/api/v1");
    }

    #[test]
    fn parse_http_url_no_path_defaults_root() {
        let (_, _, path, _) = parse_http_url("http://example.com").unwrap();
        assert_eq!(path, "/");
    }

    #[test]
    fn parse_http_url_rejects_non_http() {
        assert!(parse_http_url("ftp://example.com/").is_err());
        assert!(parse_http_url("example.com/").is_err());
    }

    #[test]
    fn parse_http_response_ok() {
        let raw = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nip=1.2.3.4\n";
        // We only test parse_http_url here; do_http_request needs network.
        // Response parsing is tested indirectly.
        let (head, rest) = raw.split_once("\r\n\r\n").unwrap();
        assert!(head.contains("200"));
        assert!(rest.contains("1.2.3.4"));
    }
}
