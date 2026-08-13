//! 机场订阅解析：Clash YAML / SS·V2Ray URI 文本。
//!
//! 设计要点：
//! - 解析结果 `SubParseResult` 同时含可用节点与跳过明细，便于 UI 展示「N 个因未启用桥接被跳过」。
//! - 节点 ID 用 `iprelay_core::types::make_node_id_v2`（含 proto + discriminator），避免同 host:port 碰撞。
//! - 空用户名/口令归一化为 `None`，discriminator 取 `sha256(name)` 前 8 位，保证 3 个空认证 http 节点 ID 不同。

pub mod clash;
pub mod export;
pub mod fetch;
pub mod geo;
pub mod name;
pub mod sync;
pub mod uri;

// 同步编排对外直出，便于 API / CLI / 调度器直接调用
pub use sync::{sync_subscription, sync_subscription_text, SyncReport};

use iprelay_core::types::{make_node_id_v2, Node, NodeState, UpstreamProto, Health};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use base64::Engine;
use std::net::Ipv4Addr;

/// 订阅格式枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubFormat {
    Clash,
    Uri,
    Base64,
    RawHttp,
    Auto,
}

/// 解析结果：可用节点 + 跳过明细
#[derive(Debug, Clone, Default)]
pub struct SubParseResult {
    pub nodes: Vec<ParsedNode>,
    /// 原始总数（含跳过的）
    pub total: usize,
    /// (节点名, 原因) —— 跳过/失败的节点
    pub skipped: Vec<(String, String)>,
}

/// 单个解析出的节点（尚未落成 Node）
#[derive(Debug, Clone)]
pub struct ParsedNode {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// 原始协议名："http" / "socks5" / "vless" / "trojan" / "hysteria2" / "mieru" 等
    pub kind: String,
    /// 到上游代理这一跳是否 TLS（HTTPS 代理）
    pub tls: bool,
    pub sni: Option<String>,
    pub skip_cert_verify: bool,
    pub country: Option<String>,
    pub tags: Vec<String>,
    /// 协议专属参数原文（→ Node.raw_config）
    pub raw: serde_json::Value,
}

/// 节点落库位置决策
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// 直接转发（http/socks5），无需桥接
    Direct,
    /// 需 sing-box 桥接（vless/trojan/hysteria2/mieru...）
    Bridged,
    /// 无法支持（如 mieru 不被 sing-box 支持）
    Unsupported,
}

impl ParsedNode {
    /// 决定该节点如何落成 Node
    pub fn placement(&self) -> Placement {
        match self.kind.as_str() {
            "http" | "socks5" => Placement::Direct,
            "vless" | "trojan" | "hysteria" | "hysteria2" | "shadowsocks" | "ss" => {
                Placement::Bridged
            }
            // mieru 等 sing-box 不保证支持 → 标记不支持，UI 明示
            _ => Placement::Unsupported,
        }
    }

    /// 落成 Node。
    /// - Direct 节点：`host/port/username/password` 直取，`proto` 按 kind 映射。
    /// - Bridged 节点：`host` 改为 127.0.0.1、`port` 改为 `bridge_port`，`proto=Socks5`，原始地址在 `raw_config.server`。
    /// - 若 `bridge_port` 为 None（桥接未启用），Bridged 节点仍落库但保持原始 host/port 且 `proto=Http`（占位，待桥接启用后改写）。
    pub fn into_node(
        self,
        sub_id: Option<&str>,
        ttl: i64,
        bridge_port: Option<u16>,
    ) -> Node {
        let now = chrono::Utc::now().timestamp();
        let placement = self.placement();

        let (host, port, proto) = match placement {
            Placement::Direct => (
                self.host.clone(),
                self.port,
                if self.kind == "socks5" {
                    UpstreamProto::Socks5
                } else {
                    UpstreamProto::Http
                },
            ),
            Placement::Bridged => match bridge_port {
                Some(p) => ("127.0.0.1".into(), p, UpstreamProto::Socks5),
                None => (self.host.clone(), self.port, UpstreamProto::Http),
            },
            Placement::Unsupported => (self.host.clone(), self.port, UpstreamProto::Http),
        };

        // 判别式：尽量唯一，避免同 host:port 不同协议 / 不同名称节点 ID 碰撞。
        // - 有密码或用户名 → 用它们（跨订阅去重友好，同一上游不同名字会视为同一节点）；
        // - 两者皆空（样例中大量空凭证 http 节点同 host:port）→ 回退到 name 的 sha256 前 8 位，
        //   保证每个命名节点 ID 唯一，避免互相覆盖（实测 4 组碰撞）。
        let name_hash = {
            let mut h = Sha256::new();
            h.update(self.name.as_bytes());
            hex::encode(&h.finalize())[..8].to_string()
        };
        let discriminator: Option<String> = match self.kind.as_str() {
            "http" | "socks5" => self
                .password
                .clone()
                .or_else(|| self.username.clone())
                .or(Some(name_hash)),
            _ => {
                // 非直连协议：name 即稳定唯一标识
                Some(name_hash)
            }
        };

        let id = make_node_id_v2(
            &host,
            port,
            self.username.as_deref(),
            proto,
            discriminator.as_deref(),
        );

        // raw_config 补充 type 字段，便于桥接与展示
        let mut raw = self.raw.clone();
        if let serde_json::Value::Object(ref mut m) = raw {
            if !m.contains_key("type") {
                m.insert("type".into(), serde_json::Value::String(self.kind.clone()));
            }
            if !m.contains_key("name") {
                m.insert("name".into(), serde_json::Value::String(self.name.clone()));
            }
        }

        Node {
            id,
            host,
            port,
            username: self.username.clone(),
            password: self.password.clone(),
            proto,
            country: self.country.clone(),
            vendor: None,
            tags: self.tags.clone(),
            weight: 100,
            state: NodeState::Pending,
            created_at: now,
            updated_at: now,
            expire_at: now + ttl,
            draining_since: None,
            disabled: false,
            raw_config: Some(raw),
            subscription_id: sub_id.map(String::from),
            bridge_port,
            // 桥接节点（vless/trojan/hysteria2）上游是 127.0.0.1 的 SOCKS5，不带 TLS；
            // 真正的 tls 已存进 raw_config 供 sing-box 使用。仅直连/不支持节点沿用 self.tls。
            tls: matches!(placement, Placement::Direct | Placement::Unsupported) && self.tls,
            skip_cert_verify: matches!(placement, Placement::Direct | Placement::Unsupported)
                && self.skip_cert_verify,
            geo: None,
            health: Health::default(),
        }
    }
}

/// 自动识别格式
pub fn detect_format(text: &str) -> SubFormat {
    let t = text.trim();
    if t.is_empty() {
        return SubFormat::Auto;
    }
    // Clash YAML：含 "proxies:" 或无 scheme 的 YAML 列表
    if t.contains("proxies:") || t.contains("proxy-groups:") {
        return SubFormat::Clash;
    }
    // 整体 base64（机场常返回整体编码）
    if is_likely_base64(t) {
        return SubFormat::Base64;
    }
    // 原始 HTTP 代理列表（每行 `user:pass@host:port` 或 `host:port`，无方案前缀）
    if is_likely_raw_http_list(t) {
        return SubFormat::RawHttp;
    }
    // URI 列表：含 ss:// / vmess:// / vless:// / trojan:// 等
    if t.lines().any(|l| {
        let l = l.trim();
        l.starts_with("ss://")
            || l.starts_with("vmess://")
            || l.starts_with("vless://")
            || l.starts_with("trojan://")
            || l.starts_with("hysteria")
            || l.starts_with("socks5://")
            || l.starts_with("http://")
            || l.starts_with("https://")
    }) {
        return SubFormat::Uri;
    }
    SubFormat::Auto
}

/// 解析任意订阅文本（自动识别格式）
pub fn parse_any(text: &str) -> anyhow::Result<SubParseResult> {
    match detect_format(text) {
        SubFormat::Clash => clash::parse_clash(text),
        SubFormat::Uri => Ok(uri::parse_uri_list(text)),
        SubFormat::RawHttp => Ok(uri::parse_raw_http_list(text)),
        SubFormat::Base64 => {
            // 整体 base64 解码后再探测
            let decoded = decode_base64_whole(text)?;
            match detect_format(&decoded) {
                SubFormat::Clash => clash::parse_clash(&decoded),
                _ => Ok(uri::parse_uri_list(&decoded)),
            }
        }
        SubFormat::Auto => {
            // 先试 URI，失败再试 Clash
            let uri_res = uri::parse_uri_list(text);
            if !uri_res.nodes.is_empty() {
                return Ok(uri_res);
            }
            clash::parse_clash(text)
        }
    }
}

/// 是否看起来像整体 base64（机场常整体编码）
fn is_likely_base64(s: &str) -> bool {
    let s = s.trim();
    if s.len() < 16 {
        return false;
    }
    // 不含空白、不含 YAML 特殊字符、几乎全为 base64 字符集
    let has_ws = s.chars().any(|c| c.is_whitespace());
    if has_ws {
        return false;
    }
    let allowed = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '=');
    if !allowed {
        return false;
    }
    // 包含 YAML 关键字符则不是 base64
    !s.contains(':') && !s.contains('-') && s.len() % 4 == 0
}

/// 是否看起来像「原始 HTTP 代理列表」：每行 `user:pass@host:port` 或 `host:port`，
/// 全程无 `://` 方案前缀。常见于代理供应商导出的纯文本代理表。
fn is_likely_raw_http_list(s: &str) -> bool {
    let mut any = false;
    for line in s.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        // 含方案前缀 → 不是原始列表
        if line.contains("://") {
            return false;
        }
        let looks = if let Some((userinfo, rest)) = line.rsplit_once('@') {
            // user:pass@host:port
            let user_ok = !userinfo.is_empty() && userinfo.split(':').count() >= 1;
            let (host, port) = match rest.rsplit_once(':') {
                Some((h, p)) => (h, p),
                None => return false,
            };
            user_ok && looks_like_host(host) && port.parse::<u16>().is_ok()
        } else {
            // host:port
            match line.rsplit_once(':') {
                Some((h, p)) => looks_like_host(h) && p.parse::<u16>().is_ok(),
                None => false,
            }
        };
        if looks {
            any = true;
        }
    }
    any
}

/// host 段是否像合法主机名 / IP（不含空白；IPv4 直接校验，域名要求含 '.'）
fn looks_like_host(h: &str) -> bool {
    if h.is_empty() || h.contains(char::is_whitespace) {
        return false;
    }
    if h.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    h.contains('.') && !h.starts_with('.') && !h.ends_with('.')
}

/// 整体 base64 解码（自动补齐 padding，尝试 STANDARD / URL_SAFE）
pub fn decode_base64_whole(s: &str) -> anyhow::Result<String> {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD, URL_SAFE};
    let s = s.trim();
    let try_decode = |eng: &base64::engine::GeneralPurpose| -> Option<Vec<u8>> {
        let padded = pad(s);
        eng.decode(padded).ok()
    };
    if let Some(b) = try_decode(&STANDARD) {
        return String::from_utf8(b).map_err(|_| anyhow::anyhow!("base64 解码后非 UTF-8"));
    }
    if let Some(b) = try_decode(&URL_SAFE) {
        return String::from_utf8(b).map_err(|_| anyhow::anyhow!("base64 解码后非 UTF-8"));
    }
    if let Some(b) = try_decode(&URL_SAFE_NO_PAD) {
        return String::from_utf8(b).map_err(|_| anyhow::anyhow!("base64 解码后非 UTF-8"));
    }
    Err(anyhow::anyhow!("base64 解码失败"))
}

fn pad(s: &str) -> String {
    let n = s.len() % 4;
    if n == 0 {
        s.to_string()
    } else {
        format!("{}{}", s, "=".repeat(4 - n))
    }
}
