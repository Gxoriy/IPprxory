//! iprelay-proto —— 协议层，采用 gost 的「双层解耦」思想：
//!
//! ```text
//!   南向 inbound (listener)          北向 outbound (connector)
//!   ├── http    (CONNECT / 普通)     ├── http_connect
//!   └── socks5  (RFC1928/1929)       ├── socks5  (RFC1928/1929)
//!                                    └── direct
//! ```
//!
//! 任意 inbound × 任意 outbound 自由组合 = 多协议混转（3×3 矩阵）。
//! 隧道建立后进入 [`relay`] 做裸字节双向转发。
//!
//! **DNS 约束（硬性）**：SOCKS5/HTTP 收到的域名目标一律以域名形式透传给上游代理解析，
//! 中转站**绝不本地解析**，否则出口 IP 与 DNS 出口不一致会打乱 CDN 调度。
//! 见 [`target::Target`]。

pub mod inbound;
pub mod outbound;
pub mod relay;
pub mod target;

pub use target::Target;

/// 协议层统一 Result
pub type Result<T> = iprelay_core::Result<T>;
