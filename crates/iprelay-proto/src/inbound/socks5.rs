//! 南向 SOCKS5 服务端（RFC1928 + RFC1929，自研）。
//!
//! 为什么不用 `fast-socks5`：我们需要三件它默认不做的事——
//! 1) **绝不本地解析域名**（`set_dns_resolve(false)` 虽可关，但仍需接管 reply）；
//! 2) 认证用户名要携带**选路指令**（`-node_/-sess_/...`），需要在握手期拿到原始用户名；
//! 3) 上游建连失败时要按 SOCKS5 语义回不同的 rep 码。
//! 综合下来接管完整握手更可控，且协议本身只有约 150 行。

use crate::outbound::socks5::{
    ATYP_DOMAIN, ATYP_V4, ATYP_V6, CMD_CONNECT, METHOD_NONE_ACCEPTABLE, METHOD_NO_AUTH,
    METHOD_USERPASS, VER,
};
use crate::Target;
use iprelay_core::{Error, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// 握手完成后的结果
#[derive(Debug, Clone, PartialEq)]
pub struct Socks5Request {
    /// 客户端提供的原始用户名（可能携带选路指令）
    pub username: Option<String>,
    pub target: Target,
}

/// SOCKS5 回复码
pub mod rep {
    pub const SUCCEEDED: u8 = 0x00;
    pub const GENERAL_FAILURE: u8 = 0x01;
    pub const NOT_ALLOWED: u8 = 0x02;
    pub const NETWORK_UNREACHABLE: u8 = 0x03;
    pub const HOST_UNREACHABLE: u8 = 0x04;
    pub const CONNECTION_REFUSED: u8 = 0x05;
    pub const TTL_EXPIRED: u8 = 0x06;
    pub const CMD_NOT_SUPPORTED: u8 = 0x07;
    pub const ATYP_NOT_SUPPORTED: u8 = 0x08;
}

/// 执行服务端握手。`verify` 用于校验用户名/密码。
///
/// 注意：本函数**不发送** CONNECT 回复，需由调用方在上游建连成功/失败后
/// 调用 [`send_reply`]，以便把真实失败原因映射到 rep 码。
pub async fn accept<S, F>(s: &mut S, require_auth: bool, verify: F) -> Result<Socks5Request>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnOnce(&str, &str) -> bool,
{
    // --- 1. 方法协商 ---
    let mut hdr = [0u8; 2];
    s.read_exact(&mut hdr)
        .await
        .map_err(|e| Error::protocol(format!("SOCKS5 读取握手头失败: {e}")))?;
    if hdr[0] != VER {
        return Err(Error::protocol(format!("非 SOCKS5 版本: {}", hdr[0])));
    }
    let n = hdr[1] as usize;
    if n == 0 {
        return Err(Error::protocol("SOCKS5 methods 为空"));
    }
    let mut methods = vec![0u8; n];
    s.read_exact(&mut methods)
        .await
        .map_err(|e| Error::protocol(format!("SOCKS5 读取 methods 失败: {e}")))?;

    let chosen = if require_auth {
        if methods.contains(&METHOD_USERPASS) {
            METHOD_USERPASS
        } else {
            let _ = s.write_all(&[VER, METHOD_NONE_ACCEPTABLE]).await;
            return Err(Error::Auth("客户端不支持用户名/密码认证，但服务端要求认证".into()));
        }
    } else if methods.contains(&METHOD_USERPASS) {
        // 不强制认证时仍优先 USERPASS：用户名可携带选路指令（-node_/-sess_/...），
        // 只有 USERPASS 子协商里才有用户名。仅支持 NO_AUTH 的普通客户端仍可走 NO_AUTH。
        METHOD_USERPASS
    } else if methods.contains(&METHOD_NO_AUTH) {
        METHOD_NO_AUTH
    } else {
        let _ = s.write_all(&[VER, METHOD_NONE_ACCEPTABLE]).await;
        return Err(Error::Auth("无可接受的认证方法".into()));
    };

    s.write_all(&[VER, chosen])
        .await
        .map_err(|e| Error::protocol(format!("SOCKS5 发送方法选择失败: {e}")))?;

    // --- 2. RFC1929 用户名/密码认证 ---
    let mut username = None;
    if chosen == METHOD_USERPASS {
        let (u, p) = read_userpass(s).await?;
        let ok = verify(&u, &p);
        s.write_all(&[0x01, if ok { 0x00 } else { 0x01 }])
            .await
            .map_err(|e| Error::protocol(format!("SOCKS5 发送认证结果失败: {e}")))?;
        if !ok {
            return Err(Error::Auth(format!("SOCKS5 凭据校验失败: user={u}")));
        }
        username = Some(u);
    }

    // --- 3. 请求 ---
    let mut head = [0u8; 4];
    s.read_exact(&mut head)
        .await
        .map_err(|e| Error::protocol(format!("SOCKS5 读取请求头失败: {e}")))?;
    if head[0] != VER {
        return Err(Error::protocol("SOCKS5 请求版本非法"));
    }
    if head[1] != CMD_CONNECT {
        send_reply(s, rep::CMD_NOT_SUPPORTED).await.ok();
        return Err(Error::protocol(format!(
            "仅支持 CONNECT，收到 cmd=0x{:02x}（BIND/UDP ASSOCIATE 见 P2-3）",
            head[1]
        )));
    }

    let target = read_target(s, head[3]).await?;
    Ok(Socks5Request { username, target })
}

async fn read_userpass<S>(s: &mut S) -> Result<(String, String)>
where
    S: AsyncRead + Unpin,
{
    let mut v = [0u8; 1];
    s.read_exact(&mut v)
        .await
        .map_err(|e| Error::protocol(format!("读取认证版本失败: {e}")))?;
    if v[0] != 0x01 {
        return Err(Error::protocol(format!("RFC1929 版本非法: {}", v[0])));
    }
    let u = read_lp_string(s).await?;
    let p = read_lp_string(s).await?;
    Ok((u, p))
}

async fn read_lp_string<S>(s: &mut S) -> Result<String>
where
    S: AsyncRead + Unpin,
{
    let mut l = [0u8; 1];
    s.read_exact(&mut l)
        .await
        .map_err(|e| Error::protocol(format!("读取长度失败: {e}")))?;
    let mut buf = vec![0u8; l[0] as usize];
    if !buf.is_empty() {
        s.read_exact(&mut buf)
            .await
            .map_err(|e| Error::protocol(format!("读取字符串失败: {e}")))?;
    }
    String::from_utf8(buf).map_err(|_| Error::protocol("认证字段非 UTF-8"))
}

/// 读取目标地址。**域名保持为域名**，绝不 resolve。
async fn read_target<S>(s: &mut S, atyp: u8) -> Result<Target>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match atyp {
        ATYP_V4 => {
            let mut b = [0u8; 6];
            s.read_exact(&mut b)
                .await
                .map_err(|e| Error::protocol(format!("读取 IPv4 目标失败: {e}")))?;
            let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
            let port = u16::from_be_bytes([b[4], b[5]]);
            Ok(Target::Addr(SocketAddr::new(IpAddr::V4(ip), port)))
        }
        ATYP_V6 => {
            let mut b = [0u8; 18];
            s.read_exact(&mut b)
                .await
                .map_err(|e| Error::protocol(format!("读取 IPv6 目标失败: {e}")))?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&b[..16]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([b[16], b[17]]);
            Ok(Target::Addr(SocketAddr::new(IpAddr::V6(ip), port)))
        }
        ATYP_DOMAIN => {
            let host = read_lp_string(s).await?;
            let mut pb = [0u8; 2];
            s.read_exact(&mut pb)
                .await
                .map_err(|e| Error::protocol(format!("读取端口失败: {e}")))?;
            let port = u16::from_be_bytes(pb);
            if host.is_empty() {
                return Err(Error::protocol("目标域名为空"));
            }
            // 客户端给的可能本就是 IP 字面量（socks5h 场景），此时归一为 Addr
            match host.parse::<IpAddr>() {
                Ok(ip) => Ok(Target::Addr(SocketAddr::new(ip, port))),
                Err(_) => Ok(Target::Domain(host, port)),
            }
        }
        other => {
            send_reply(s, rep::ATYP_NOT_SUPPORTED).await.ok();
            Err(Error::protocol(format!("不支持的 ATYP: 0x{other:02x}")))
        }
    }
}

/// 发送 CONNECT 回复（BND 固定 0.0.0.0:0，绝大多数客户端不关心）
pub async fn send_reply<S>(s: &mut S, code: u8) -> Result<()>
where
    S: AsyncWrite + Unpin,
{
    let buf = [VER, code, 0x00, ATYP_V4, 0, 0, 0, 0, 0, 0];
    s.write_all(&buf)
        .await
        .map_err(|e| Error::protocol(format!("SOCKS5 发送回复失败: {e}")))?;
    s.flush().await.ok();
    Ok(())
}

/// 把内部错误映射到 SOCKS5 rep 码
pub fn error_to_rep(e: &Error) -> u8 {
    match e {
        Error::Compliance(_) => rep::NOT_ALLOWED,
        Error::NoNode(_) => rep::GENERAL_FAILURE,
        Error::Timeout => rep::TTL_EXPIRED,
        Error::Upstream(msg) => {
            if msg.contains("拒绝") || msg.contains("refused") {
                rep::CONNECTION_REFUSED
            } else if msg.contains("超时") || msg.contains("timeout") {
                rep::TTL_EXPIRED
            } else {
                rep::HOST_UNREACHABLE
            }
        }
        _ => rep::GENERAL_FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tokio::io::duplex;

    /// 构造一个模拟客户端字节流：无认证 + CONNECT github.com:443
    fn client_bytes_no_auth() -> Vec<u8> {
        let mut v = vec![VER, 1, METHOD_NO_AUTH];
        v.extend_from_slice(&[VER, CMD_CONNECT, 0x00, ATYP_DOMAIN]);
        v.push(10);
        v.extend_from_slice(b"github.com");
        v.extend_from_slice(&443u16.to_be_bytes());
        v
    }

    fn client_bytes_with_auth(user: &str, pass: &str) -> Vec<u8> {
        let mut v = vec![VER, 2, METHOD_NO_AUTH, METHOD_USERPASS];
        v.push(0x01);
        v.push(user.len() as u8);
        v.extend_from_slice(user.as_bytes());
        v.push(pass.len() as u8);
        v.extend_from_slice(pass.as_bytes());
        v.extend_from_slice(&[VER, CMD_CONNECT, 0x00, ATYP_V4, 1, 2, 3, 4]);
        v.extend_from_slice(&80u16.to_be_bytes());
        v
    }

    #[tokio::test]
    async fn no_auth_domain_passthrough() {
        let (mut a, mut b) = duplex(4096);
        let data = client_bytes_no_auth();
        tokio::spawn(async move {
            b.write_all(&data).await.unwrap();
            let mut sink = vec![0u8; 64];
            let _ = b.read(&mut sink).await;
        });
        let r = accept(&mut a, false, |_, _| true).await.unwrap();
        assert_eq!(r.target, Target::Domain("github.com".into(), 443));
        assert!(r.username.is_none());
    }

    #[tokio::test]
    async fn userpass_auth_and_ipv4() {
        let (mut a, mut b) = duplex(4096);
        let data = client_bytes_with_auth("crawler-sess_x1", "pw");
        tokio::spawn(async move {
            b.write_all(&data).await.unwrap();
            let mut sink = vec![0u8; 64];
            let _ = b.read(&mut sink).await;
        });
        let r = accept(&mut a, true, |u, p| u.starts_with("crawler") && p == "pw")
            .await
            .unwrap();
        assert_eq!(r.username.as_deref(), Some("crawler-sess_x1"));
        assert_eq!(r.target, Target::Addr("1.2.3.4:80".parse().unwrap()));
    }

    #[tokio::test]
    async fn auth_required_but_client_offers_none() {
        let (mut a, mut b) = duplex(4096);
        tokio::spawn(async move {
            b.write_all(&[VER, 1, METHOD_NO_AUTH]).await.unwrap();
            let mut sink = vec![0u8; 8];
            let _ = b.read(&mut sink).await;
        });
        let e = accept(&mut a, true, |_, _| true).await.unwrap_err();
        assert!(matches!(e, Error::Auth(_)));
    }

    #[tokio::test]
    async fn bad_credentials_rejected() {
        let (mut a, mut b) = duplex(4096);
        let data = client_bytes_with_auth("u", "wrong");
        tokio::spawn(async move {
            b.write_all(&data).await.unwrap();
            let mut sink = vec![0u8; 8];
            let _ = b.read(&mut sink).await;
        });
        let e = accept(&mut a, true, |_, p| p == "right").await.unwrap_err();
        assert!(matches!(e, Error::Auth(_)));
    }

    #[tokio::test]
    async fn reply_bytes_shape() {
        let mut out = Cursor::new(Vec::new());
        send_reply(&mut out, rep::SUCCEEDED).await.unwrap();
        assert_eq!(out.into_inner(), vec![5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn error_mapping() {
        assert_eq!(
            error_to_rep(&Error::Compliance("x".into())),
            rep::NOT_ALLOWED
        );
        assert_eq!(error_to_rep(&Error::Timeout), rep::TTL_EXPIRED);
        assert_eq!(
            error_to_rep(&Error::Upstream("连接被拒绝".into())),
            rep::CONNECTION_REFUSED
        );
    }
}
