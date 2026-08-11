//! 北向 SOCKS5 连接器（RFC1928 + RFC1929，自研）。
//!
//! **DNS 透传**：目标为域名时使用 ATYP=0x03 原样发送域名，由上游代理解析，
//! 等价于 curl 的 `socks5h://`（而非 `socks5://` 的本地解析）。

use super::{dial_upstream, wrap_if_needed, Conn, Upstream};
use crate::Target;
use iprelay_core::{Error, Result};
use std::net::IpAddr;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VER: u8 = 0x05;
pub const METHOD_NO_AUTH: u8 = 0x00;
pub const METHOD_USERPASS: u8 = 0x02;
pub const METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
pub const CMD_CONNECT: u8 = 0x01;
pub const ATYP_V4: u8 = 0x01;
pub const ATYP_DOMAIN: u8 = 0x03;
pub const ATYP_V6: u8 = 0x04;

pub async fn connect(up: &Upstream, target: &Target) -> Result<Conn> {
    let tcp = dial_upstream(up).await?;
    let mut s = wrap_if_needed(up, tcp).await?;
    handshake(&mut s, up, target).await?;
    Ok(s)
}

pub(crate) async fn handshake<S>(s: &mut S, up: &Upstream, target: &Target) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let has_auth = up.username.is_some();

    // --- 1. 方法协商 ---
    let greeting: Vec<u8> = if has_auth {
        vec![VER, 2, METHOD_NO_AUTH, METHOD_USERPASS]
    } else {
        vec![VER, 1, METHOD_NO_AUTH]
    };
    s.write_all(&greeting)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 发送握手失败: {e}")))?;

    let mut resp = [0u8; 2];
    s.read_exact(&mut resp)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 读取握手响应失败: {e}")))?;
    if resp[0] != VER {
        return Err(Error::upstream(format!("SOCKS5 版本不匹配: {}", resp[0])));
    }
    match resp[1] {
        METHOD_NO_AUTH => {}
        METHOD_USERPASS => {
            let u = up
                .username
                .as_deref()
                .ok_or_else(|| Error::upstream("上游要求认证但未配置用户名"))?;
            let p = up.password.as_deref().unwrap_or("");
            auth_userpass(s, u, p).await?;
        }
        METHOD_NONE_ACCEPTABLE => {
            return Err(Error::upstream("SOCKS5 上游拒绝所有认证方法(0xFF)"))
        }
        other => {
            return Err(Error::upstream(format!(
                "SOCKS5 上游选择了不支持的方法: 0x{other:02x}"
            )))
        }
    }

    // --- 2. CONNECT 请求 ---
    let req = build_connect_request(target)?;
    s.write_all(&req)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 发送 CONNECT 失败: {e}")))?;

    // --- 3. 回复 ---
    let mut head = [0u8; 4];
    s.read_exact(&mut head)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 读取 CONNECT 回复失败: {e}")))?;
    if head[0] != VER {
        return Err(Error::upstream(format!("SOCKS5 回复版本非法: {}", head[0])));
    }
    if head[1] != 0x00 {
        return Err(Error::upstream(format!(
            "SOCKS5 上游拒绝: {} (rep=0x{:02x})",
            rep_reason(head[1]),
            head[1]
        )));
    }
    // 消费 BND.ADDR + BND.PORT
    consume_bound_addr(s, head[3]).await?;
    Ok(())
}

async fn auth_userpass<S>(s: &mut S, user: &str, pass: &str) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let ub = user.as_bytes();
    let pb = pass.as_bytes();
    if ub.len() > 255 || pb.len() > 255 {
        return Err(Error::upstream("SOCKS5 用户名/密码超过 255 字节"));
    }
    let mut buf = Vec::with_capacity(3 + ub.len() + pb.len());
    buf.push(0x01); // RFC1929 子协商版本
    buf.push(ub.len() as u8);
    buf.extend_from_slice(ub);
    buf.push(pb.len() as u8);
    buf.extend_from_slice(pb);
    s.write_all(&buf)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 发送认证失败: {e}")))?;

    let mut r = [0u8; 2];
    s.read_exact(&mut r)
        .await
        .map_err(|e| Error::upstream(format!("SOCKS5 读取认证响应失败: {e}")))?;
    if r[1] != 0x00 {
        return Err(Error::Auth(format!(
            "SOCKS5 上游认证失败 (status=0x{:02x})",
            r[1]
        )));
    }
    Ok(())
}

pub(crate) fn build_connect_request(target: &Target) -> Result<Vec<u8>> {
    let mut b = Vec::with_capacity(262);
    b.push(VER);
    b.push(CMD_CONNECT);
    b.push(0x00); // RSV
    match target {
        Target::Domain(host, port) => {
            let hb = host.as_bytes();
            if hb.len() > 255 {
                return Err(Error::protocol("域名超过 255 字节"));
            }
            b.push(ATYP_DOMAIN);
            b.push(hb.len() as u8);
            b.extend_from_slice(hb);
            b.extend_from_slice(&port.to_be_bytes());
        }
        Target::Addr(sa) => match sa.ip() {
            IpAddr::V4(v4) => {
                b.push(ATYP_V4);
                b.extend_from_slice(&v4.octets());
                b.extend_from_slice(&sa.port().to_be_bytes());
            }
            IpAddr::V6(v6) => {
                b.push(ATYP_V6);
                b.extend_from_slice(&v6.octets());
                b.extend_from_slice(&sa.port().to_be_bytes());
            }
        },
    }
    Ok(b)
}

async fn consume_bound_addr<S>(s: &mut S, atyp: u8) -> Result<()>
where
    S: AsyncRead + Unpin,
{
    let n = match atyp {
        ATYP_V4 => 4,
        ATYP_V6 => 16,
        ATYP_DOMAIN => {
            let mut l = [0u8; 1];
            s.read_exact(&mut l)
                .await
                .map_err(|e| Error::upstream(format!("读取 BND 域名长度失败: {e}")))?;
            l[0] as usize
        }
        other => return Err(Error::upstream(format!("非法 ATYP: 0x{other:02x}"))),
    };
    let mut buf = vec![0u8; n + 2]; // addr + port
    s.read_exact(&mut buf)
        .await
        .map_err(|e| Error::upstream(format!("读取 BND 地址失败: {e}")))?;
    Ok(())
}

pub fn rep_reason(code: u8) -> &'static str {
    match code {
        0x00 => "成功",
        0x01 => "服务器故障",
        0x02 => "规则不允许",
        0x03 => "网络不可达",
        0x04 => "主机不可达",
        0x05 => "连接被拒绝",
        0x06 => "TTL 超时",
        0x07 => "命令不支持",
        0x08 => "地址类型不支持",
        _ => "未知错误",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    #[test]
    fn connect_request_domain_passthrough() {
        let t = Target::Domain("github.com".into(), 443);
        let b = build_connect_request(&t).unwrap();
        assert_eq!(b[0], VER);
        assert_eq!(b[1], CMD_CONNECT);
        assert_eq!(b[3], ATYP_DOMAIN, "域名必须用 ATYP=0x03 透传");
        assert_eq!(b[4] as usize, "github.com".len());
        assert_eq!(&b[5..5 + 10], b"github.com");
        assert_eq!(&b[15..17], &443u16.to_be_bytes());
    }

    #[test]
    fn connect_request_ipv4() {
        let sa: SocketAddr = "1.2.3.4:80".parse().unwrap();
        let b = build_connect_request(&Target::Addr(sa)).unwrap();
        assert_eq!(b[3], ATYP_V4);
        assert_eq!(&b[4..8], &[1, 2, 3, 4]);
        assert_eq!(&b[8..10], &80u16.to_be_bytes());
    }

    #[test]
    fn connect_request_ipv6() {
        let sa: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let b = build_connect_request(&Target::Addr(sa)).unwrap();
        assert_eq!(b[3], ATYP_V6);
        assert_eq!(b.len(), 4 + 16 + 2);
    }

    #[test]
    fn long_domain_rejected() {
        let host = "a".repeat(256);
        assert!(build_connect_request(&Target::Domain(host, 80)).is_err());
    }

    #[test]
    fn rep_reasons() {
        assert_eq!(rep_reason(0x05), "连接被拒绝");
        assert_eq!(rep_reason(0xEE), "未知错误");
    }
}
