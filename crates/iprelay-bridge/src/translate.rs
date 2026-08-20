//! 把 Clash 风格的 `raw_config` 翻译成 sing-box 出站（outbound）配置。
//!
//! 支持的协议：vless / trojan / hysteria2 / shadowsocks（含 ss 别名）。
//! 输入是 `iprelay_subscription` 解析时原样保留的 Clash YAML 字段（server / port / uuid /
//! password / flow / tls / sni / client-fingerprint / reality-opts / skip-cert-verify …）。
//!
//! 返回 `None` 表示无法翻译（协议不支持或字段缺失），调用方据此跳过桥接。

use serde_json::{json, Value};

/// 已知可桥接的协议
pub fn is_bridged_type(t: &str) -> bool {
    matches!(
        t,
        "vless" | "trojan" | "hysteria" | "hysteria2" | "shadowsocks" | "ss"
    )
}

fn s<'a>(raw: &'a Value, k: &str) -> Option<&'a str> {
    raw.get(k).and_then(|v| v.as_str())
}

fn port_of(raw: &Value) -> Option<u16> {
    // Clash 风格用 "port"，URI/sing-box 风格用 "server_port"，两者都认
    let from_key = |k: &str| {
        raw.get(k)
            .and_then(|v| v.as_u64().map(|n| n as u16))
            .or_else(|| s(raw, k).and_then(|p| p.parse::<u16>().ok()))
    };
    from_key("port").or_else(|| from_key("server_port"))
}

fn tls_enabled(raw: &Value) -> bool {
    match raw.get("tls") {
        Some(Value::Bool(b)) => *b,
        // clash 里有时写成字符串 "true"
        Some(Value::String(st)) => st == "true",
        _ => false,
    }
}

fn bool_of(raw: &Value, k: &str) -> bool {
    raw.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// 构造 sing-box 的 tls 块（reality / sni / utls / insecure）
fn tls_block(raw: &Value) -> Value {
    let mut t = json!({
        "enabled": tls_enabled(raw),
        "server_name": s(raw, "sni").or_else(|| s(raw, "servername")).unwrap_or(""),
        "insecure": bool_of(raw, "skip-cert-verify"),
    });
    // utls 指纹（clash client-fingerprint）
    if let Some(fp) = s(raw, "client-fingerprint") {
        t.as_object_mut().unwrap().insert(
            "utls".into(),
            json!({ "enabled": true, "fingerprint": fp }),
        );
    }
    // reality
    if let Some(ro) = raw.get("reality-opts").and_then(|v| v.as_object()) {
        let pk = ro.get("public-key").and_then(|v| v.as_str()).unwrap_or("");
        let sid = ro
            .get("short-id")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        t.as_object_mut().unwrap().insert(
            "reality".into(),
            json!({ "enabled": true, "public_key": pk, "short_id": sid }),
        );
    }
    t
}

fn vless_outbound(raw: &Value) -> Value {
    json!({
        "type": "vless",
        "server": s(raw, "server").unwrap_or(""),
        "server_port": port_of(raw).unwrap_or(0),
        "uuid": s(raw, "uuid").unwrap_or(""),
        "flow": s(raw, "flow").unwrap_or(""),
        "tls": tls_block(raw),
    })
}

fn trojan_outbound(raw: &Value) -> Value {
    json!({
        "type": "trojan",
        "server": s(raw, "server").unwrap_or(""),
        "server_port": port_of(raw).unwrap_or(0),
        "password": s(raw, "password").unwrap_or(""),
        "tls": tls_block(raw),
    })
}

fn hysteria2_outbound(raw: &Value) -> Value {
    // Hysteria2 基于 QUIC，订阅里常省略 `tls: true`（默认即 TLS）。
    let tls = {
        let mut t = tls_block(raw);
        if t.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
            t["enabled"] = serde_json::Value::Bool(true);
        }
        t
    };
    let mut o = json!({
        "type": "hysteria2",
        "server": s(raw, "server").unwrap_or(""),
        "server_port": port_of(raw).unwrap_or(0),
        "password": s(raw, "password").unwrap_or(""),
        "tls": tls,
    });
    // 可选 obfs
    if let Some(obfs) = raw.get("obfs") {
        if let Some(pw) = obfs.get("password").and_then(|v| v.as_str()) {
            o.as_object_mut()
                .unwrap()
                .insert("obfs".into(), json!({ "type": "salamander", "password": pw }));
        }
    }
    o
}

fn shadowsocks_outbound(raw: &Value) -> Value {
    json!({
        "type": "shadowsocks",
        "server": s(raw, "server").unwrap_or(""),
        "server_port": port_of(raw).unwrap_or(0),
        "method": s(raw, "cipher").or_else(|| s(raw, "method")).unwrap_or(""),
        "password": s(raw, "password").unwrap_or(""),
    })
}

/// 把节点 raw_config 翻译成 sing-box 出站配置。None = 无法桥接。
pub fn to_singbox_outbound(raw: &Value) -> Option<Value> {
    let t = s(raw, "type")?;
    let out = match t {
        "vless" => vless_outbound(raw),
        "trojan" => trojan_outbound(raw),
        "hysteria" | "hysteria2" => hysteria2_outbound(raw),
        "shadowsocks" | "ss" => shadowsocks_outbound(raw),
        _ => return None,
    };
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn vless_with_reality() {
        let r = raw(
            r#"{"type":"vless","server":"1.2.3.4","port":443,"uuid":"u-1","flow":"xtls-rprx-vision",
                "tls":true,"sni":"www.apple.com","client-fingerprint":"chrome",
                "reality-opts":{"public-key":"pk","short-id":"sid"}}"#,
        );
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["type"], "vless");
        assert_eq!(o["server"], "1.2.3.4");
        assert_eq!(o["server_port"], 443);
        assert_eq!(o["uuid"], "u-1");
        assert_eq!(o["flow"], "xtls-rprx-vision");
        assert_eq!(o["tls"]["enabled"], true);
        assert_eq!(o["tls"]["server_name"], "www.apple.com");
        assert_eq!(o["tls"]["utls"]["fingerprint"], "chrome");
        assert_eq!(o["tls"]["reality"]["enabled"], true);
        assert_eq!(o["tls"]["reality"]["public_key"], "pk");
    }

    #[test]
    fn trojan_basic() {
        let r = raw(
            r#"{"type":"trojan","server":"5.6.7.8","port":8443,"password":"pw",
                "tls":true,"sni":"x.com","skip-cert-verify":true}"#,
        );
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["type"], "trojan");
        assert_eq!(o["password"], "pw");
        assert_eq!(o["tls"]["server_name"], "x.com");
        assert_eq!(o["tls"]["insecure"], true);
    }

    #[test]
    fn hysteria2_obfs() {
        let r = raw(
            r#"{"type":"hysteria2","server":"9.9.9.9","port":36712,"password":"hp",
                "tls":true,"obfs":{"type":"salamander","password":"op"}}"#,
        );
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["type"], "hysteria2");
        assert_eq!(o["obfs"]["type"], "salamander");
    }

    #[test]
    fn shadowsocks() {
        let r = raw(
            r#"{"type":"ss","server":"2.2.2.2","port":8388,"cipher":"aes-256-gcm","password":"sp"}"#,
        );
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["type"], "shadowsocks");
        assert_eq!(o["method"], "aes-256-gcm");
    }

    #[test]
    fn unsupported_returns_none() {
        let r = raw(r#"{"type":"mieru","server":"1.1.1.1","port":80}"#);
        assert!(to_singbox_outbound(&r).is_none());
        let r2 = raw(r#"{"type":"http","server":"1.1.1.1","port":80}"#);
        assert!(to_singbox_outbound(&r2).is_none());
    }

    #[test]
    fn port_accepts_server_port_key_fallback() {
        // URI 解析器等来源可能产出 sing-box 风格的 server_port 键
        let r = raw(r#"{"type":"vless","server":"1.2.3.4","server_port":38709,"uuid":"u","tls":true}"#);
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["server_port"], 38709);
    }

    #[test]
    fn hysteria2_without_tls_field_defaults_to_tls() {
        // URI 解析的 hysteria2 raw 可能不带 tls 字段 → 翻译层默认开启
        let r = raw(r#"{"type":"hysteria2","server":"9.9.9.9","port":36712,"password":"hp","sni":"www.bing.com"}"#);
        let o = to_singbox_outbound(&r).unwrap();
        assert_eq!(o["tls"]["enabled"], true);
        assert_eq!(o["tls"]["server_name"], "www.bing.com");
    }
}
