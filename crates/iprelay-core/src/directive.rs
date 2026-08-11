//! 认证用户名指令解析（借鉴 sk5 / PolyProxy 范式）。
//!
//! 爬虫只需连接**一个固定地址**，通过代理认证用户名携带指令来"手动选择"出口：
//!
//! ```text
//! crawler                               → 全池自动轮换（默认策略）
//! crawler-node_a1b2c3d4e5f6a7b8         → 精确指定节点 ID
//! crawler-ip_1.2.3.4                    → 精确指定出口 IP
//! crawler-sess_abc123                   → 会话粘性，同 session 固定同一出口
//! crawler-sess_abc123-ttl_600           → 粘性 600 秒后换出口
//! crawler-country_US                    → 只用美国节点
//! crawler-vendor_abc                    → 只用某供应商节点
//! crawler-pool_hot                      → 只用带 hot 标签的节点
//! crawler-strategy_lowlat               → 本次连接改用最低延迟策略
//! crawler-retry_3                       → 上游失败最多重试 3 个节点
//! ```
//!
//! 分隔符为 `-`，键值以 `_` 相连。基础用户名中若本身含 `-`，只要不匹配已知指令前缀就不会被误解析。

use crate::types::Strategy;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Directives {
    /// 精确指定节点 ID
    pub node: Option<String>,
    /// 精确指定出口 IP（host）
    pub ip: Option<String>,
    /// 会话粘性标识
    pub session: Option<String>,
    /// 粘性有效期（秒）
    pub ttl: Option<u64>,
    /// 子池（tag）过滤
    pub pool: Option<String>,
    /// 国家过滤
    pub country: Option<String>,
    /// 供应商过滤
    pub vendor: Option<String>,
    /// 本次连接使用的策略
    pub strategy: Option<Strategy>,
    /// 上游失败重试节点数
    pub retry: Option<u32>,
}

impl Directives {
    pub fn is_empty(&self) -> bool {
        *self == Directives::default()
    }
    /// 是否存在任何过滤条件（影响候选集）
    pub fn has_filter(&self) -> bool {
        self.node.is_some()
            || self.ip.is_some()
            || self.pool.is_some()
            || self.country.is_some()
            || self.vendor.is_some()
    }
}

/// 解析结果：基础用户名 + 指令
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedUsername {
    pub base: String,
    pub directives: Directives,
}

const KNOWN_KEYS: &[&str] = &[
    "node", "ip", "sess", "session", "ttl", "pool", "country", "cc", "vendor", "strategy", "retry",
];

pub fn parse_username(raw: &str) -> ParsedUsername {
    let mut d = Directives::default();
    let segments: Vec<&str> = raw.split('-').collect();

    let mut base_parts: Vec<&str> = Vec::new();
    let mut consuming_base = true;

    for seg in segments {
        let matched = match seg.split_once('_') {
            Some((k, v)) if KNOWN_KEYS.contains(&k.to_ascii_lowercase().as_str()) && !v.is_empty() => {
                apply(&mut d, &k.to_ascii_lowercase(), v);
                true
            }
            _ => false,
        };
        if matched {
            consuming_base = false;
        } else if consuming_base {
            base_parts.push(seg);
        } else {
            // 指令之后出现的未知段：保守地并入前一指令的值（避免密码含 '-' 时截断）
            base_parts.push(seg);
        }
    }

    ParsedUsername {
        base: base_parts.join("-"),
        directives: d,
    }
}

fn apply(d: &mut Directives, key: &str, val: &str) {
    match key {
        "node" => d.node = Some(val.to_string()),
        "ip" => d.ip = Some(val.to_string()),
        "sess" | "session" => d.session = Some(val.to_string()),
        "ttl" => d.ttl = val.parse().ok(),
        "pool" => d.pool = Some(val.to_string()),
        "country" | "cc" => d.country = Some(val.to_ascii_uppercase()),
        "vendor" => d.vendor = Some(val.to_string()),
        "strategy" => d.strategy = val.parse().ok(),
        "retry" => d.retry = val.parse().ok(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_username() {
        let r = parse_username("crawler");
        assert_eq!(r.base, "crawler");
        assert!(r.directives.is_empty());
    }

    #[test]
    fn username_with_dash_not_directive() {
        let r = parse_username("team-crawler-01");
        assert_eq!(r.base, "team-crawler-01");
        assert!(r.directives.is_empty());
    }

    #[test]
    fn node_directive() {
        let r = parse_username("crawler-node_a1b2c3d4");
        assert_eq!(r.base, "crawler");
        assert_eq!(r.directives.node.as_deref(), Some("a1b2c3d4"));
    }

    #[test]
    fn session_and_ttl() {
        let r = parse_username("crawler-sess_abc123-ttl_600");
        assert_eq!(r.base, "crawler");
        assert_eq!(r.directives.session.as_deref(), Some("abc123"));
        assert_eq!(r.directives.ttl, Some(600));
    }

    #[test]
    fn full_combo() {
        let r = parse_username("acct-country_us-vendor_abc-pool_hot-strategy_lowlat-retry_3");
        assert_eq!(r.base, "acct");
        assert_eq!(r.directives.country.as_deref(), Some("US"));
        assert_eq!(r.directives.vendor.as_deref(), Some("abc"));
        assert_eq!(r.directives.pool.as_deref(), Some("hot"));
        assert_eq!(r.directives.strategy, Some(Strategy::Lowlat));
        assert_eq!(r.directives.retry, Some(3));
        assert!(r.directives.has_filter());
    }

    #[test]
    fn ip_directive() {
        let r = parse_username("crawler-ip_1.2.3.4");
        assert_eq!(r.directives.ip.as_deref(), Some("1.2.3.4"));
    }
}
