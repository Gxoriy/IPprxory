//! 转发目标。
//!
//! **关键设计**：域名目标保持为 [`Target::Domain`]，绝不在本地做 DNS 解析。
//! 只有客户端本来就给了 IP 时才是 [`Target::Addr`]。
//! 这样 SOCKS5 上游收到 ATYP=0x03（域名），HTTP 上游收到 `CONNECT host:port`，
//! 由出口代理自己解析，保证 DNS 出口与流量出口一致。

use iprelay_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, SocketAddr};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    /// 域名 + 端口（**不解析**，透传上游）
    Domain(String, u16),
    /// 明确的 IP + 端口
    Addr(SocketAddr),
}

impl Target {
    pub fn port(&self) -> u16 {
        match self {
            Target::Domain(_, p) => *p,
            Target::Addr(a) => a.port(),
        }
    }

    /// 主机部分的字符串表示（域名或 IP 字面量）
    pub fn host(&self) -> String {
        match self {
            Target::Domain(h, _) => h.clone(),
            Target::Addr(a) => a.ip().to_string(),
        }
    }

    /// 用于白名单匹配 / 审计的域名；IP 目标返回 IP 字符串
    pub fn host_for_policy(&self) -> String {
        self.host()
    }

    pub fn is_domain(&self) -> bool {
        matches!(self, Target::Domain(..))
    }

    /// 从 `host:port` 解析。若 host 是 IP 字面量则得到 Addr，否则得到 Domain。
    /// 支持 `[::1]:443` 形式。
    pub fn parse_host_port(s: &str, default_port: Option<u16>) -> Result<Target> {
        let s = s.trim();
        if s.is_empty() {
            return Err(Error::protocol("目标为空"));
        }
        // IPv6 字面量
        if s.starts_with('[') {
            let close = s.find(']').ok_or_else(|| Error::protocol("IPv6 缺少 ]"))?;
            let host = &s[1..close];
            let rest = s[close + 1..].trim_start_matches(':');
            let port = if rest.is_empty() {
                default_port.ok_or_else(|| Error::protocol("缺少端口"))?
            } else {
                rest.parse().map_err(|_| Error::protocol("端口非法"))?
            };
            let ip: IpAddr = host.parse().map_err(|_| Error::protocol("IPv6 非法"))?;
            return Ok(Target::Addr(SocketAddr::new(ip, port)));
        }

        let (host, port) = match s.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (
                h,
                p.parse::<u16>().map_err(|_| Error::protocol("端口非法"))?,
            ),
            _ => (
                s,
                default_port.ok_or_else(|| Error::protocol(format!("缺少端口: {s}")))?,
            ),
        };

        if host.is_empty() {
            return Err(Error::protocol("主机为空"));
        }
        match host.parse::<IpAddr>() {
            Ok(ip) => Ok(Target::Addr(SocketAddr::new(ip, port))),
            // 关键：域名不解析
            Err(_) => Ok(Target::Domain(host.to_string(), port)),
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Target::Domain(h, p) => write!(f, "{h}:{p}"),
            Target::Addr(a) => write!(f, "{a}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_is_not_resolved() {
        let t = Target::parse_host_port("github.com:443", None).unwrap();
        assert_eq!(t, Target::Domain("github.com".into(), 443));
        assert!(t.is_domain());
    }

    #[test]
    fn ipv4_becomes_addr() {
        let t = Target::parse_host_port("1.2.3.4:80", None).unwrap();
        assert!(matches!(t, Target::Addr(_)));
        assert_eq!(t.port(), 80);
    }

    #[test]
    fn ipv6_bracketed() {
        let t = Target::parse_host_port("[2001:db8::1]:8443", None).unwrap();
        assert!(matches!(t, Target::Addr(_)));
        assert_eq!(t.port(), 8443);
    }

    #[test]
    fn default_port_applied() {
        let t = Target::parse_host_port("github.com", Some(80)).unwrap();
        assert_eq!(t.port(), 80);
        assert!(Target::parse_host_port("github.com", None).is_err());
    }

    #[test]
    fn display_roundtrip() {
        assert_eq!(
            Target::Domain("a.com".into(), 443).to_string(),
            "a.com:443"
        );
    }
}
