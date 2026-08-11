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
