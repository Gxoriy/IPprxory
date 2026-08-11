//! 南向 listener：接受爬虫连接、完成协议握手、解析出目标与凭据。
//!
//! 这一层**只做协议**，不做选路。选路交给上层（dataplane）用 selector 完成，
//! 从而保持 inbound × outbound 的自由组合。

pub mod http;
pub mod socks5;

/// 南向协议类型（用于指标打标）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboundKind {
    HttpConnect,
    HttpForward,
    Socks5,
}

impl InboundKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            InboundKind::HttpConnect => "http_connect",
            InboundKind::HttpForward => "http_forward",
            InboundKind::Socks5 => "socks5",
        }
    }
}
