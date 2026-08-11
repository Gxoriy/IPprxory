//! 直连出口（不经上游代理）。
//!
//! 用途：对照组压测、内网目标、以及"池为空时是否允许直连"的降级开关。
//! 注意：direct 模式下域名**必须**在本地解析（没有上游可代劳），
//! 这是唯一允许本地 DNS 的路径，且仅在显式配置 direct 节点时生效。

use super::Conn;
use crate::Target;
use iprelay_core::{Error, Result};
use tokio::net::TcpStream;

pub async fn connect(target: &Target) -> Result<Conn> {
    let addr = target.to_string();
    let s = TcpStream::connect(&addr)
        .await
        .map_err(|e| Error::upstream(format!("直连 {addr} 失败: {e}")))?;
    s.set_nodelay(true).ok();
    Ok(Conn::Tcp(s))
}
