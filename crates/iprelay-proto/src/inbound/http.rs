//! 南向 HTTP 代理服务端。
//!
//! 支持两种形态：
//! - **CONNECT 隧道**：`CONNECT github.com:443 HTTP/1.1` → 回 200 后裸转发（HTTPS 走这条）
//! - **普通转发**：`GET http://example.com/path HTTP/1.1`（absolute-URI）
//!
//! 普通转发时严格剥离 hop-by-hop 头（RFC 7230 §6.1），并按上游类型重建请求：
//! - 上游是 HTTP 代理 → 保留 absolute-URI，附加我们自己的 `Proxy-Authorization`
//! - 上游是 SOCKS5/direct → 改写为 origin-form（`GET /path`）

use crate::Target;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use iprelay_core::{Error, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 96;

/// hop-by-hop 头，禁止透传（RFC 7230 §6.1）
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

#[derive(Debug, Clone, PartialEq)]
pub struct RequestHead {
    pub method: String,
    pub uri: String,
    /// HTTP/1.x 的次版本号
    pub minor_version: u8,
    pub headers: Vec<(String, String)>,
}

impl RequestHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// 解析 `Proxy-Authorization: Basic xxx`
    pub fn proxy_auth(&self) -> Option<(String, String)> {
        let v = self.header("proxy-authorization")?;
        parse_basic_auth(v)
    }

    pub fn is_connect(&self) -> bool {
        self.method.eq_ignore_ascii_case("CONNECT")
    }
}

pub fn parse_basic_auth(value: &str) -> Option<(String, String)> {
    let b64 = value.trim().strip_prefix("Basic ").or_else(|| {
        value
            .trim()
            .strip_prefix("basic ")
            .or_else(|| value.trim().strip_prefix("BASIC "))
    })?;
    let raw = B64.decode(b64.trim()).ok()?;
    let s = String::from_utf8(raw).ok()?;
    // 用户名不含 ':'，密码可含 ':'
    let (u, p) = s.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

/// 读取请求头，返回 (head, 已读到但属于 body 的剩余字节)
pub async fn read_head<S>(s: &mut S) -> Result<(RequestHead, Vec<u8>)>
where
    S: AsyncRead + Unpin,
{
    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    loop {
        let n = s
            .read(&mut chunk)
            .await
            .map_err(|e| Error::protocol(format!("读取 HTTP 请求失败: {e}")))?;
        if n == 0 {
            if buf.is_empty() {
                return Err(Error::protocol("客户端未发送任何数据即关闭"));
            }
            return Err(Error::protocol("HTTP 请求头不完整"));
        }
        buf.extend_from_slice(&chunk[..n]);

        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut req = httparse::Request::new(&mut headers);
        match req.parse(&buf) {
            Ok(httparse::Status::Complete(head_len)) => {
                let head = RequestHead {
                    method: req.method.unwrap_or("GET").to_string(),
                    uri: req.path.unwrap_or("/").to_string(),
                    minor_version: req.version.unwrap_or(1),
                    headers: req
                        .headers
                        .iter()
                        .filter(|h| !h.name.is_empty())
                        .map(|h| {
                            (
                                h.name.to_string(),
                                String::from_utf8_lossy(h.value).trim().to_string(),
                            )
                        })
                        .collect(),
                };
                let leftover = buf[head_len..].to_vec();
                return Ok((head, leftover));
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() > MAX_HEAD {
                    return Err(Error::protocol("HTTP 请求头过大"));
                }
            }
            Err(e) => return Err(Error::protocol(format!("HTTP 请求解析失败: {e}"))),
        }
    }
}

/// 从请求头推导转发目标。
/// - CONNECT：`authority-form`（`host:port`）
/// - 普通：`absolute-URI`，退化时用 Host 头
pub fn resolve_target(head: &RequestHead) -> Result<Target> {
    if head.is_connect() {
        return Target::parse_host_port(&head.uri, Some(443));
    }
    if let Some(rest) = strip_scheme(&head.uri) {
        let (authority, _path) = split_authority(rest);
        let default_port = if head.uri.starts_with("https://") { 443 } else { 80 };
        return Target::parse_host_port(authority, Some(default_port));
    }
    // origin-form：只能靠 Host 头（说明客户端未按代理方式配置，但我们尽量兼容）
    match head.header("host") {
        Some(h) => Target::parse_host_port(h, Some(80)),
        None => Err(Error::protocol(
            "非 CONNECT 请求且 URI 非 absolute-form、又无 Host 头，无法确定目标",
        )),
    }
}

fn strip_scheme(uri: &str) -> Option<&str> {
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("http://") {
        Some(&uri[7..])
    } else if lower.starts_with("https://") {
        Some(&uri[8..])
    } else {
        None
    }
}

fn split_authority(rest: &str) -> (&str, &str) {
    match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    }
}

/// 取 absolute-URI 的 path?query 部分（origin-form）
pub fn origin_form(uri: &str) -> String {
    match strip_scheme(uri) {
        Some(rest) => split_authority(rest).1.to_string(),
        None => uri.to_string(),
    }
}

/// 上游类型（决定请求重建方式）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamForm {
    /// 上游是 HTTP 代理：保留 absolute-URI
    HttpProxy,
    /// 上游是 SOCKS5/direct：改写为 origin-form
    Origin,
}

/// 重建要发往上游的请求头字节。
///
/// * 剥离所有 hop-by-hop 头及 `Connection` 中列举的头
/// * 强制 `Connection: close`（P0 简化：一连接一请求，避免同连接跨 host 复用导致误路由）
/// * `HttpProxy` 形态下附加我们与上游之间的 `Proxy-Authorization`
pub fn build_upstream_request(
    head: &RequestHead,
    form: UpstreamForm,
    upstream_auth: Option<(&str, &str)>,
) -> Vec<u8> {
    let target_uri = match form {
        UpstreamForm::HttpProxy => head.uri.clone(),
        UpstreamForm::Origin => origin_form(&head.uri),
    };

    // Connection 头里列举的字段也属于 hop-by-hop
    let mut conn_tokens: Vec<String> = Vec::new();
    if let Some(v) = head.header("connection") {
        conn_tokens = v
            .split(',')
            .map(|x| x.trim().to_ascii_lowercase())
            .filter(|x| !x.is_empty())
            .collect();
    }

    let mut out = String::with_capacity(512);
    out.push_str(&format!(
        "{} {} HTTP/1.{}\r\n",
        head.method.to_uppercase(),
        target_uri,
        head.minor_version
    ));

    for (k, v) in &head.headers {
        let lk = k.to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lk.as_str()) || conn_tokens.contains(&lk) {
            continue;
        }
        out.push_str(&format!("{k}: {v}\r\n"));
    }

    if let Some((u, p)) = upstream_auth {
        if form == UpstreamForm::HttpProxy {
            let raw = format!("{u}:{p}");
            out.push_str(&format!(
                "Proxy-Authorization: Basic {}\r\n",
                B64.encode(raw.as_bytes())
            ));
        }
    }
    out.push_str("Connection: close\r\n");
    out.push_str("\r\n");
    out.into_bytes()
}

// --------------------------- 响应工具 ---------------------------

pub async fn send_connect_established<S>(s: &mut S) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    s.write_all(b"HTTP/1.1 200 Connection Established\r\nProxy-Agent: iprelay/0.1\r\n\r\n")
        .await
        .map_err(|e| Error::protocol(format!("发送 200 失败: {e}")))?;
    s.flush().await.ok();
    Ok(())
}

pub async fn send_error<S>(s: &mut S, status: u16, reason: &str, body: &str) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let extra = if status == 407 {
        "Proxy-Authenticate: Basic realm=\"iprelay\"\r\n"
    } else {
        ""
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         {extra}\
         Proxy-Agent: iprelay/0.1\r\n\
         Connection: close\r\n\r\n{body}",
        body.as_bytes().len()
    );
    s.write_all(resp.as_bytes())
        .await
        .map_err(|e| Error::protocol(format!("发送错误响应失败: {e}")))?;
    s.flush().await.ok();
    Ok(())
}

/// 把内部错误映射到 HTTP 状态码
pub fn error_to_status(e: &Error) -> (u16, &'static str) {
    match e {
        Error::Auth(_) => (407, "Proxy Authentication Required"),
        Error::Compliance(_) => (403, "Forbidden"),
        Error::NoNode(_) => (503, "Service Unavailable"),
        Error::Timeout => (504, "Gateway Timeout"),
        Error::Upstream(_) => (502, "Bad Gateway"),
        Error::Protocol(_) | Error::Parse(_) => (400, "Bad Request"),
        _ => (500, "Internal Server Error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    async fn head_of(raw: &str) -> (RequestHead, Vec<u8>) {
        let (mut a, mut b) = duplex(8192);
        let data = raw.as_bytes().to_vec();
        tokio::spawn(async move {
            b.write_all(&data).await.unwrap();
        });
        read_head(&mut a).await.unwrap()
    }

    #[tokio::test]
    async fn parse_connect() {
        let (h, left) = head_of("CONNECT github.com:443 HTTP/1.1\r\nHost: github.com:443\r\n\r\n").await;
        assert!(h.is_connect());
        assert_eq!(h.uri, "github.com:443");
        assert!(left.is_empty());
        assert_eq!(
            resolve_target(&h).unwrap(),
            Target::Domain("github.com".into(), 443)
        );
    }

    #[tokio::test]
    async fn parse_absolute_uri_and_leftover_body() {
        let (h, left) = head_of(
            "POST http://example.com/api?x=1 HTTP/1.1\r\nHost: example.com\r\nContent-Length: 5\r\n\r\nhello",
        )
        .await;
        assert_eq!(h.method, "POST");
        assert_eq!(h.uri, "http://example.com/api?x=1");
        assert_eq!(left, b"hello");
        assert_eq!(
            resolve_target(&h).unwrap(),
            Target::Domain("example.com".into(), 80)
        );
    }

    #[tokio::test]
    async fn proxy_auth_extraction() {
        // base64("crawler-sess_a:pw") 
        let b64 = B64.encode(b"crawler-sess_a:pw");
        let raw = format!("CONNECT a.com:443 HTTP/1.1\r\nProxy-Authorization: Basic {b64}\r\n\r\n");
        let (h, _) = head_of(&raw).await;
        let (u, p) = h.proxy_auth().unwrap();
        assert_eq!(u, "crawler-sess_a");
        assert_eq!(p, "pw");
    }

    #[test]
    fn origin_form_conversion() {
        assert_eq!(origin_form("http://a.com/p?q=1"), "/p?q=1");
        assert_eq!(origin_form("http://a.com"), "/");
        assert_eq!(origin_form("/already"), "/already");
    }

    #[test]
    fn hop_by_hop_stripped() {
        let head = RequestHead {
            method: "GET".into(),
            uri: "http://a.com/x".into(),
            minor_version: 1,
            headers: vec![
                ("Host".into(), "a.com".into()),
                ("Proxy-Connection".into(), "keep-alive".into()),
                ("Proxy-Authorization".into(), "Basic zzz".into()),
                ("Connection".into(), "keep-alive, X-Custom".into()),
                ("X-Custom".into(), "should-be-dropped".into()),
                ("User-Agent".into(), "curl".into()),
            ],
        };
        let out = String::from_utf8(build_upstream_request(&head, UpstreamForm::Origin, None)).unwrap();
        assert!(out.starts_with("GET /x HTTP/1.1\r\n"));
        assert!(out.contains("Host: a.com\r\n"));
        assert!(out.contains("User-Agent: curl\r\n"));
        assert!(!out.contains("Proxy-Connection"));
        assert!(!out.to_lowercase().contains("proxy-authorization"));
        assert!(!out.contains("X-Custom"), "Connection 列举的头也必须剥离");
        assert!(out.contains("Connection: close\r\n"));
    }

    #[test]
    fn http_proxy_form_keeps_absolute_uri_and_adds_auth() {
        let head = RequestHead {
            method: "GET".into(),
            uri: "http://a.com/x".into(),
            minor_version: 1,
            headers: vec![("Host".into(), "a.com".into())],
        };
        let out = String::from_utf8(build_upstream_request(
            &head,
            UpstreamForm::HttpProxy,
            Some(("u", "p")),
        ))
        .unwrap();
        assert!(out.starts_with("GET http://a.com/x HTTP/1.1\r\n"));
        assert!(out.contains("Proxy-Authorization: Basic dTpw\r\n"));
    }

    #[test]
    fn status_mapping() {
        assert_eq!(error_to_status(&Error::Auth("x".into())).0, 407);
        assert_eq!(error_to_status(&Error::Compliance("x".into())).0, 403);
        assert_eq!(error_to_status(&Error::NoNode("x".into())).0, 503);
        assert_eq!(error_to_status(&Error::Upstream("x".into())).0, 502);
    }

    #[test]
    fn basic_auth_with_colon_in_password() {
        let b64 = B64.encode(b"user:pa:ss");
        let (u, p) = parse_basic_auth(&format!("Basic {b64}")).unwrap();
        assert_eq!(u, "user");
        assert_eq!(p, "pa:ss");
    }
}
