//! 导出订阅链接内容生成（P3）。
//!
//! 把一组节点渲染成外部 App（Clash / v2Ray / SS 客户端）可直接订阅的格式：
//! - `entry` 模式：把中转站南向入口（public_host + 凭据）作为节点，外部 App 经 iprelay 统一出网；
//! - `upstream` 模式：把上游机场节点原样重发（Clash 直接复用 raw_config；SS 生成 ss://；v2Ray 尽力转换）。
//!
//! 对外只依赖 `iprelay_core::types::{Node, Credential, UpstreamProto}`。

use base64::Engine;
use iprelay_core::types::{Credential, Node, UpstreamProto};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};

/// 导出格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Clash,
    Ss,
    V2Ray,
}

impl ExportFormat {
    /// 从字符串解析格式（未知值回落 clash）
    pub fn parse(s: &str) -> ExportFormat {
        match s.trim().to_ascii_lowercase().as_str() {
            "ss" | "shadowsocks" => ExportFormat::Ss,
            "v2ray" | "vmess" | "json" => ExportFormat::V2Ray,
            _ => ExportFormat::Clash,
        }
    }
    pub fn content_type(&self) -> &'static str {
        match self {
            ExportFormat::Clash => "text/yaml; charset=utf-8",
            ExportFormat::Ss => "text/plain; charset=utf-8",
            ExportFormat::V2Ray => "application/json; charset=utf-8",
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            ExportFormat::Clash => "clash",
            ExportFormat::Ss => "ss",
            ExportFormat::V2Ray => "v2ray",
        }
    }
}

fn node_name(n: &Node) -> String {
    if let Some(c) = &n.country {
        if !c.is_empty() {
            return format!("{}-{}", c, &n.id[..n.id.len().min(8)]);
        }
    }
    n.id.clone()
}

/// 由中转站南向入口合成导出节点（entry 模式）
pub fn build_entry_nodes(
    cred: &Credential,
    public_host: &str,
    http_listen: &str,
    socks5_listen: &str,
) -> Vec<Node> {
    let mut v = Vec::new();
    if !http_listen.is_empty() {
        let port = parse_port(http_listen);
        v.push(synthetic_node(
            "iprelay-entry-http",
            public_host,
            port,
            UpstreamProto::Http,
            &cred.username,
            &cred.password,
        ));
    }
    if !socks5_listen.is_empty() {
        let port = parse_port(socks5_listen);
        v.push(synthetic_node(
            "iprelay-entry-socks5",
            public_host,
            port,
            UpstreamProto::Socks5,
            &cred.username,
            &cred.password,
        ));
    }
    v
}

fn parse_port(listen: &str) -> u16 {
    listen
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(0)
}

/// 把可能是浮点 / 字符串的端口值归一化为整数（Clash 只接受整数端口）
fn port_as_int(v: &Value) -> Option<u64> {
    if let Some(i) = v.as_u64() {
        return Some(i);
    }
    if let Some(f) = v.as_f64() {
        return Some(f as u64);
    }
    if let Some(s) = v.as_str() {
        return s.parse::<u64>().ok();
    }
    None
}

fn synthetic_node(
    name: &str,
    host: &str,
    port: u16,
    proto: UpstreamProto,
    username: &str,
    password: &str,
) -> Node {
    let now = chrono::Utc::now().timestamp();
    Node {
        id: format!("entry-{}-{}", name, host),
        host: host.to_string(),
        port,
        username: if username.is_empty() {
            None
        } else {
            Some(username.to_string())
        },
        password: if password.is_empty() {
            None
        } else {
            Some(password.to_string())
        },
        proto,
        country: None,
        vendor: Some("iprelay".into()),
        tags: vec!["entry".into()],
        weight: 100,
        state: iprelay_core::types::NodeState::Healthy,
        created_at: now,
        updated_at: now,
        expire_at: now + 86400 * 365,
        draining_since: None,
        disabled: false,
        raw_config: None,
        subscription_id: None,
        bridge_port: None,
        tls: false,
        skip_cert_verify: false,
        geo: None,
        health: iprelay_core::types::Health::default(),
    }
}

/// 把节点渲染为指定格式的文本
pub fn export_nodes(nodes: &[Node], fmt: ExportFormat) -> String {
    match fmt {
        ExportFormat::Clash => to_clash(nodes),
        ExportFormat::Ss => to_ss(nodes),
        ExportFormat::V2Ray => to_v2ray(nodes),
    }
}

/// Clash YAML：优先复用 clash 形状 raw_config，否则由 host/port 合成
fn to_clash(nodes: &[Node]) -> String {
    let proxies: Vec<Value> = nodes.iter().map(clash_proxy).collect();
    let doc = json!({ "proxies": proxies });
    serde_yaml_ng::to_string(&doc).unwrap_or_default()
}

fn clash_proxy(n: &Node) -> Value {
    if let Some(rc) = &n.raw_config {
        if let Some(t) = rc.get("type").and_then(|v| v.as_str()) {
            if matches!(
                t,
                "vless" | "trojan" | "hysteria" | "hysteria2" | "shadowsocks" | "ss" | "http"
                    | "socks5" | "socks"
            ) {
                let mut o = rc.clone();
                // 端口归一化为整数：源数据常写成 8686.0 / '9002'，Clash 会拒解析
                if let Some(p) = o.get("port") {
                    if let Some(i) = port_as_int(p) {
                        o["port"] = json!(i);
                    }
                }
                if o.get("name").is_none() {
                    o["name"] = json!(node_name(n));
                }
                return o;
            }
        }
    }
    let proto = match n.proto {
        UpstreamProto::Socks5 => "socks5",
        _ => "http",
    };
    json!({
        "name": node_name(n),
        "type": proto,
        "server": n.host,
        "port": n.port,
        "username": n.username,
        "password": n.password,
    })
}

/// SS 订阅：ss:// 链接按行拼接后整体 base64（SS 订阅标准）
fn to_ss(nodes: &[Node]) -> String {
    let mut uris = Vec::new();
    for n in nodes {
        if let Some(u) = ss_uri(n) {
            uris.push(u);
        }
    }
    if uris.is_empty() {
        return String::new();
    }
    let joined = uris.join("\n");
    base64::engine::general_purpose::STANDARD.encode(joined)
}

fn ss_uri(n: &Node) -> Option<String> {
    // 仅 shadowsocks 能表达为 ss://
    let is_ss = match &n.raw_config {
        Some(rc) => rc
            .get("type")
            .and_then(|v| v.as_str())
            .map(|t| t == "ss" || t == "shadowsocks")
            .unwrap_or(false),
        None => false,
    };
    if !is_ss {
        return None;
    }
    let method = n
        .raw_config
        .as_ref()
        .and_then(|r| r.get("cipher").or_else(|| r.get("method")))
        .and_then(|v| v.as_str())?;
    let password = n.password.as_ref()?;
    let userinfo = format!("{}:{}", method, password);
    let encoded = base64::engine::general_purpose::STANDARD.encode(userinfo);
    let name = utf8_percent_encode(&node_name(n), NON_ALPHANUMERIC).to_string();
    Some(format!("ss://{}@{}:{}#{}", encoded, n.host, n.port, name))
}

/// v2Ray / SIP008 风格 outbounds JSON
fn to_v2ray(nodes: &[Node]) -> String {
    let outbounds: Vec<Value> = nodes.iter().map(v2ray_outbound).collect();
    let doc = json!({
        "outbounds": outbounds,
        "remarks": "iprelay export",
    });
    serde_json::to_string_pretty(&doc).unwrap_or_default()
}

fn v2ray_outbound(n: &Node) -> Value {
    match n.proto {
        UpstreamProto::Http => json!({
            "protocol": "http",
            "tag": node_name(n),
            "settings": {
                "servers": [ server_obj(n) ]
            }
        }),
        UpstreamProto::Socks5 => json!({
            "protocol": "socks",
            "tag": node_name(n),
            "settings": {
                "servers": [ server_obj(n) ]
            }
        }),
        _ => {
            // 上游协议（vless/trojan/hysteria2/ss）：尽力把 raw_config 作为 settings 透传
            let proto = n
                .raw_config
                .as_ref()
                .and_then(|r| r.get("type"))
                .and_then(|v| v.as_str())
                .unwrap_or("freedom");
            let mut settings = n.raw_config.clone().unwrap_or_else(|| json!({}));
            if let Some(obj) = settings.as_object_mut() {
                if let Some(p) = obj.get("port") {
                    if let Some(i) = port_as_int(p) {
                        obj.insert("port".into(), json!(i));
                    }
                }
            }
            json!({
                "protocol": proto,
                "tag": node_name(n),
                "settings": settings,
            })
        }
    }
}

fn server_obj(n: &Node) -> Value {
    let mut s = json!({ "address": n.host, "port": n.port });
    if n.username.is_some() || n.password.is_some() {
        let mut users = json!({});
        if let Some(u) = &n.username {
            users["user"] = json!(u);
        }
        if let Some(p) = &n.password {
            users["pass"] = json!(p);
        }
        s["users"] = json!([users]);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use iprelay_core::types::{Credential, NodeState, UpstreamProto};

    fn http_node() -> Node {
        Node {
            id: "n1".into(),
            host: "1.2.3.4".into(),
            port: 8080,
            username: Some("u".into()),
            password: Some("p".into()),
            proto: UpstreamProto::Http,
            country: Some("US".into()),
            vendor: None,
            tags: vec![],
            weight: 100,
            state: NodeState::Healthy,
            created_at: 0,
            updated_at: 0,
            expire_at: 0,
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: iprelay_core::types::Health::default(),
        }
    }

    #[test]
    fn clash_export_contains_proxy() {
        let out = export_nodes(&[http_node()], ExportFormat::Clash);
        assert!(out.contains("proxies:"));
        assert!(out.contains("1.2.3.4"));
        assert!(out.contains("type: http") || out.contains("type: http"));
    }

    #[test]
    fn upstream_port_normalized_to_int() {
        let mut n = http_node();
        n.raw_config = Some(json!({
            "type": "http",
            "server": "1.2.3.4",
            "port": 8686.0,
            "password": "p",
        }));
        let out = export_nodes(&[n], ExportFormat::Clash);
        assert!(out.contains("port: 8686"), "float port must normalize to int\n{out}");
        assert!(!out.contains("8686.0"), "no float port should remain\n{out}");
        // 字符串端口也应归一化
        let mut n2 = http_node();
        n2.id = "n2".into();
        n2.raw_config = Some(json!({ "type": "http", "server": "5.6.7.8", "port": "9002" }));
        let out2 = export_nodes(&[n2], ExportFormat::Clash);
        assert!(out2.contains("port: 9002"), "string port must normalize to int\n{out2}");
        assert!(!out2.contains("'9002'"), "no quoted port should remain\n{out2}");
    }

    #[test]
    fn entry_nodes_built() {
        let cred = Credential {
            id: "c1".into(),
            username: "spider".into(),
            password: "pw".into(),
            enabled: true,
            remark: "".into(),
            authorization_no: "".into(),
            allowed_domains: vec![],
            max_conns: 0,
            pool_tags: vec![],
            created_at: 0,
        };
        let ns = build_entry_nodes(&cred, "proxy.example.com", "0.0.0.0:7890", "0.0.0.0:7891");
        assert_eq!(ns.len(), 2);
        assert!(ns.iter().any(|n| n.proto == UpstreamProto::Http && n.port == 7890));
        assert!(ns.iter().any(|n| n.proto == UpstreamProto::Socks5 && n.port == 7891));
        let out = export_nodes(&ns, ExportFormat::Clash);
        assert!(out.contains("proxy.example.com"));
        assert!(out.contains("spider"));
    }
}
