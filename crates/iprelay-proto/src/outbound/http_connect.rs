//! 北向 HTTP CONNECT 连接器（自研，~120 行）。
//!
//! 发送：
//! ```text
//! CONNECT github.com:443 HTTP/1.1
//! Host: github.com:443
//! Proxy-Authorization: Basic <base64(user:pass)>
//! Proxy-Connection: Keep-Alive
//! User-Agent: iprelay/0.1
//!
//! ```
//! 期望 2xx 响应。目标为域名时**原样发送域名**（不本地解析）。

use super::{dial_upstream, wrap_if_needed, Conn, Upstream};
use crate::Target;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use iprelay_core::{Error, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

const MAX_HEAD: usize = 16 * 1024;

pub async fn connect(up: &Upstream, target: &Target) -> Result<Conn> {
    let tcp = dial_upstream(up).await?;
    let mut stream = wrap_if_needed(up, tcp).await?;
    let req = build_request(up, target);
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| Error::upstream(format!("发送 CONNECT 失败: {e}")))?;
    stream
        .flush()
        .await
        .map_err(|e| Error::upstream(format!("flush 失败: {e}")))?;

    let status = read_response_status(&mut stream).await?;
    if !(200..300).contains(&status) {
        return Err(Error::upstream(format!(
            "上游 {} 拒绝 CONNECT {target}，状态码 {status}",
            up.endpoint()
        )));
    }
    Ok(stream)
}

pub(crate) fn build_request(up: &Upstream, target: &Target) -> String {
    let host_port = target.to_string();
    let mut s = String::with_capacity(256);
    s.push_str(&format!("CONNECT {host_port} HTTP/1.1\r\n"));
    s.push_str(&format!("Host: {host_port}\r\n"));
    if let Some(u) = &up.username {
        let raw = format!("{}:{}", u, up.password.as_deref().unwrap_or(""));
        s.push_str(&format!(
            "Proxy-Authorization: Basic {}\r\n",
            B64.encode(raw.as_bytes())
        ));
    }
    s.push_str("Proxy-Connection: Keep-Alive\r\n");
    s.push_str("User-Agent: iprelay/0.1\r\n");
    s.push_str("\r\n");
    s
}

/// 读取响应头直到 `\r\n\r\n`，返回状态码。
async fn read_response_status<S>(stream: &mut S) -> Result<u16>
where
    S: AsyncRead + Unpin,
{
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| Error::upstream(format!("读取 CONNECT 响应失败: {e}")))?;
        if n == 0 {
            return Err(Error::upstream("上游在 CONNECT 响应前关闭了连接"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if find_head_end(&buf).is_some() {
            break;
        }
        if buf.len() > MAX_HEAD {
            return Err(Error::upstream("CONNECT 响应头过大"));
        }
    }
    parse_status_line(&buf)
}

pub(crate) fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

pub(crate) fn parse_status_line(buf: &[u8]) -> Result<u16> {
    let line_end = buf
        .windows(2)
        .position(|w| w == b"\r\n")
        .ok_or_else(|| Error::upstream("响应缺少状态行"))?;
    let line = std::str::from_utf8(&buf[..line_end])
        .map_err(|_| Error::upstream("状态行非 UTF-8"))?;
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(Error::upstream(format!("非法状态行: {line}")));
    }
    let code = parts
        .next()
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| Error::upstream(format!("无法解析状态码: {line}")))?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::UpstreamProto;

    fn up(auth: bool) -> Upstream {
        Upstream {
            host: "10.0.0.1".into(),
            port: 8080,
            username: if auth { Some("u".into()) } else { None },
            password: if auth { Some("p".into()) } else { None },
            proto: UpstreamProto::Http,
            tls: false,
            skip_cert_verify: false,
        }
    }

    #[test]
    fn request_uses_domain_not_ip() {
        let t = Target::Domain("github.com".into(), 443);
        let r = build_request(&up(false), &t);
        assert!(r.starts_with("CONNECT github.com:443 HTTP/1.1\r\n"));
        assert!(r.contains("Host: github.com:443\r\n"));
        assert!(!r.contains("Proxy-Authorization"));
        assert!(r.ends_with("\r\n\r\n"));
    }

    #[test]
    fn basic_auth_header() {
        let t = Target::Domain("a.com".into(), 443);
        let r = build_request(&up(true), &t);
        // base64("u:p") = dTpw
        assert!(r.contains("Proxy-Authorization: Basic dTpw\r\n"));
    }

    #[test]
    fn status_parsing() {
        assert_eq!(
            parse_status_line(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap(),
            200
        );
        assert_eq!(parse_status_line(b"HTTP/1.0 407 Proxy Auth\r\n\r\n").unwrap(), 407);
        assert!(parse_status_line(b"GARBAGE\r\n\r\n").is_err());
    }

    #[test]
    fn head_end_detection() {
        assert_eq!(find_head_end(b"abc\r\n\r\nrest"), Some(7));
        assert_eq!(find_head_end(b"abc\r\n"), None);
    }
}
