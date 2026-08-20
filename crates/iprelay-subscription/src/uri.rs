//! 节点 URI 解析：ss:// / vmess:// / vless:// / trojan:// / hysteria2://
//!
//! 逐行解析，单条失败不中断（容错）。

use crate::name;
use crate::{decode_base64_whole, ParsedNode, SubParseResult};
use anyhow::Result;
use percent_encoding::percent_decode_str;
use serde_json::json;

/// 解析原始 HTTP 代理列表（每行 `user:pass@host:port` 或 `host:port`）。
///
/// 常见于代理供应商导出的纯文本代理表。逐行解析，单条失败不中断（容错）。
pub fn parse_raw_http_list(text: &str) -> SubParseResult {
    let mut result = SubParseResult::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        result.total += 1;
        match parse_raw_http_line(line) {
            Ok(node) => result.nodes.push(node),
            Err(e) => result.skipped.push((line.to_string(), e)),
        }
    }
    result
}

fn parse_raw_http_line(line: &str) -> Result<ParsedNode, String> {
    if line.contains("://") {
        return Err("含方案前缀，非原始代理列表".into());
    }
    let (host, port, username, password, name) = if let Some((userinfo, rest)) = line.rsplit_once('@')
    {
        // user:pass@host:port（密码可能含冒号，按首个冒号切分用户名）
        let (u, p) = match userinfo.split_once(':') {
            Some((u, p)) => (Some(u.to_string()), Some(p.to_string())),
            None => (Some(userinfo.to_string()), None),
        };
        let (host, port) = split_host_port(rest)?;
        let name = format!("{host}:{port}");
        (host, port, u, p, name)
    } else {
        let (host, port) = split_host_port(line)?;
        let name = format!("{host}:{port}");
        (host, port, None, None, name)
    };

    let mut raw = json!({
        "type": "http",
        "server": host,
        "server_port": port,
        "name": name
    });
    // 带认证时补 Clash http 代理标准的 username/password 字段
    if username.is_some() || password.is_some() {
        if let serde_json::Value::Object(ref mut m) = raw {
            if let Some(u) = &username {
                m.insert("username".into(), json!(u));
            }
            if let Some(p) = &password {
                m.insert("password".into(), json!(p));
            }
        }
    }

    let (country, tags) = name::parse_name(&name);
    Ok(ParsedNode {
        name,
        host,
        port,
        username,
        password,
        kind: "http".into(),
        tls: false,
        sni: None,
        skip_cert_verify: false,
        country,
        tags,
        raw,
    })
}

/// 解析 URI 列表（每行一条）
pub fn parse_uri_list(text: &str) -> SubParseResult {
    let mut result = SubParseResult::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        result.total += 1;
        let parsed = parse_one(line);
        match parsed {
            Ok(node) => result.nodes.push(node),
            Err(e) => result.skipped.push((line.to_string(), e)),
        }
    }
    result
}

fn parse_one(uri: &str) -> Result<ParsedNode, String> {
    let (scheme, rest) = uri
        .split_once("://")
        .ok_or_else(|| "缺少 :// 分隔".to_string())?;
    let scheme = scheme.to_ascii_lowercase();

    // 取出 #name（percent-encoded）
    let (body, name_raw) = match rest.split_once('#') {
        Some((b, n)) => (b, Some(n)),
        None => (rest, None),
    };
    let name = name_raw
        .map(|n| percent_decode_str(n).decode_utf8_lossy().to_string())
        .unwrap_or_default();

    let (host, port, username, password, kind, raw) = match scheme.as_str() {
        "ss" => parse_ss(body, &name)?,
        "vmess" => parse_vmess(body, &name)?,
        "vless" => parse_vless(body, &name)?,
        "trojan" => parse_trojan(body, &name)?,
        "hysteria2" | "hysteria" => parse_hysteria2(body, &name, scheme.as_str())?,
        "socks5" | "socks" => parse_socks(body, &name, "socks5")?,
        "http" | "https" => parse_socks(body, &name, "http")?,
        other => return Err(format!("不支持的协议: {other}")),
    };

    let (country, tags) = name::parse_name(&name);

    Ok(ParsedNode {
        name,
        host,
        port,
        username,
        password,
        kind,
        tls: scheme == "https" || scheme == "vless" || scheme == "trojan" || scheme.contains("hysteria"),
        sni: None,
        skip_cert_verify: false,
        country,
        tags,
        raw,
    })
}

/// ss://base64(method:password)@host:port#name 或 ss://base64(整体)
fn parse_ss(body: &str, name: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    // 优先 userinfo@host 形式
    if let Some((userinfo, rest)) = body.rsplit_once('@') {
        let (host, port) = split_host_port(rest)?;
        let decoded = decode_base64_whole(userinfo).unwrap_or_else(|_| userinfo.to_string());
        // decoded = "method:password"
        let (method, password) = match decoded.split_once(':') {
            Some((m, p)) => (m.to_string(), p.to_string()),
            None => (decoded.clone(), String::new()),
        };
        let raw = json!({
            "type": "shadowsocks", "server": host, "server_port": port,
            "method": method, "password": password, "name": name
        });
        Ok((host, port, None, Some(password), "shadowsocks".into(), raw))
    } else {
        // 旧式整体 base64
        let decoded = decode_base64_whole(body).map_err(|_| "ss 解码失败".to_string())?;
        let (part1, hostport) = decoded
            .rsplit_once('@')
            .ok_or_else(|| "ss 格式无法解析".to_string())?;
        let (host, port) = split_host_port(hostport)?;
        let (method, password) = match part1.split_once(':') {
            Some((m, p)) => (m.to_string(), p.to_string()),
            None => (part1.to_string(), String::new()),
        };
        let raw = json!({
            "type": "shadowsocks", "server": host, "server_port": port,
            "method": method, "password": password, "name": name
        });
        Ok((host, port, None, Some(password), "shadowsocks".into(), raw))
    }
}

/// vmess://base64(json{...})
fn parse_vmess(body: &str, name: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    let decoded = decode_base64_whole(body).map_err(|_| "vmess 解码失败".to_string())?;
    let v: serde_json::Value = serde_json::from_str(&decoded).map_err(|_| "vmess JSON 解析失败".to_string())?;
    let host = v.get("add").and_then(|s| s.as_str()).ok_or("vmess 缺 add")?.to_string();
    let port = v.get("port").and_then(|p| p.as_u64()).ok_or("vmess 缺 port")? as u16;
    let id = v.get("id").and_then(|s| s.as_str()).unwrap_or("").to_string();
    let raw = json!({
        "type": "vmess", "server": host, "server_port": port,
        "uuid": id, "name": name
    });
    Ok((host, port, None, Some(id), "vmess".into(), raw))
}

/// 从 URI 的 `host:port?query` 段提取 query 参数（值已 percent-decode）。
///
/// vless/hysteria2/trojan 的 TLS/Reality/obfs 等关键参数全部在 query 里：
/// `?security=reality&pbk=...&sid=...&flow=...&sni=...`，缺失它们桥接翻译就无法工作。
fn query_map(rest: &str) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    let query = match rest.split_once('?') {
        Some((_, q)) => q,
        None => return m,
    };
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        let val = percent_decode_str(v).decode_utf8_lossy().to_string();
        m.insert(k.to_ascii_lowercase(), val);
    }
    m
}

fn q_bool(m: &std::collections::HashMap<String, String>, k: &str) -> bool {
    matches!(m.get(k).map(|s| s.as_str()), Some("1") | Some("true"))
}

/// vless://uuid@host:port?security=reality&flow=xtls-rprx-vision&pbk=...&sid=...&sni=...&fp=chrome#name
///
/// 生成 Clash 风格 raw_config（port / tls / sni / flow / reality-opts / client-fingerprint），
/// 与 `iprelay-bridge::translate` 期望的字段名完全对齐。
fn parse_vless(body: &str, name: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    let (uuid, rest) = body.split_once('@').ok_or("vless 缺 @")?;
    let (host, port) = split_host_port(rest)?;
    let q = query_map(rest);

    let mut raw = json!({
        "type": "vless", "server": host, "port": port,
        "uuid": uuid, "name": name
    });
    let obj = raw.as_object_mut().unwrap();
    if let Some(flow) = q.get("flow").filter(|s| !s.is_empty()) {
        obj.insert("flow".into(), json!(flow));
    }
    // security=reality → tls + reality-opts；security=tls → tls
    match q.get("security").map(|s| s.as_str()).unwrap_or("") {
        "reality" => {
            obj.insert("tls".into(), json!(true));
            let mut ro = serde_json::Map::new();
            if let Some(pbk) = q.get("pbk").filter(|s| !s.is_empty()) {
                ro.insert("public-key".into(), json!(pbk));
            }
            if let Some(sid) = q.get("sid").filter(|s| !s.is_empty()) {
                ro.insert("short-id".into(), json!(sid));
            }
            obj.insert("reality-opts".into(), serde_json::Value::Object(ro));
        }
        "tls" => {
            obj.insert("tls".into(), json!(true));
        }
        _ => {}
    }
    if let Some(sni) = q
        .get("sni")
        .or_else(|| q.get("servername"))
        .or_else(|| q.get("peer"))
        .filter(|s| !s.is_empty())
    {
        obj.insert("sni".into(), json!(sni));
    }
    if let Some(fp) = q.get("fp").filter(|s| !s.is_empty()) {
        obj.insert("client-fingerprint".into(), json!(fp));
    }
    if let Some(net) = q.get("type").filter(|s| !s.is_empty()) {
        // vless URI 的 type 是传输层（tcp/ws/grpc），映射为 clash 的 network
        obj.insert("network".into(), json!(net));
    }
    if q_bool(&q, "allowinsecure") || q_bool(&q, "insecure") {
        obj.insert("skip-cert-verify".into(), json!(true));
    }
    Ok((host, port, None, Some(uuid.to_string()), "vless".into(), raw))
}

/// trojan://password@host:port?sni=x.com&allowInsecure=1#name
fn parse_trojan(body: &str, name: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    let (password, rest) = body.split_once('@').ok_or("trojan 缺 @")?;
    let (host, port) = split_host_port(rest)?;
    let q = query_map(rest);
    // trojan 默认走 TLS
    let mut raw = json!({
        "type": "trojan", "server": host, "port": port,
        "password": password, "name": name, "tls": true
    });
    let obj = raw.as_object_mut().unwrap();
    if let Some(sni) = q
        .get("sni")
        .or_else(|| q.get("peer"))
        .filter(|s| !s.is_empty())
    {
        obj.insert("sni".into(), json!(sni));
    }
    if q_bool(&q, "allowinsecure") || q_bool(&q, "insecure") {
        obj.insert("skip-cert-verify".into(), json!(true));
    }
    Ok((host, port, None, Some(password.to_string()), "trojan".into(), raw))
}

fn parse_hysteria2(body: &str, name: &str, scheme: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    // hysteria2://password@host:port 或 hysteria://...
    let (auth, rest) = body.split_once('@').ok_or("hysteria 缺 @")?;
    let (host, port) = split_host_port(rest)?;
    let q = query_map(rest);
    let kind = if scheme.contains('2') { "hysteria2" } else { "hysteria" };
    let mut raw = json!({
        "type": kind, "server": host, "port": port,
        "password": auth, "name": name
    });
    let obj = raw.as_object_mut().unwrap();
    if let Some(sni) = q.get("sni").or_else(|| q.get("peer")).filter(|s| !s.is_empty()) {
        obj.insert("sni".into(), json!(sni));
    }
    if q_bool(&q, "insecure") || q_bool(&q, "allowinsecure") {
        obj.insert("skip-cert-verify".into(), json!(true));
    }
    if let Some(obfs) = q.get("obfs").filter(|s| !s.is_empty()) {
        let mut o = serde_json::Map::new();
        o.insert("type".into(), json!(obfs));
        if let Some(opw) = q.get("obfs-password").filter(|s| !s.is_empty()) {
            o.insert("password".into(), json!(opw));
        }
        obj.insert("obfs".into(), serde_json::Value::Object(o));
    }
    Ok((host, port, None, Some(auth.to_string()), kind.to_string(), raw))
}

fn parse_socks(body: &str, name: &str, kind: &str) -> Result<(String, u16, Option<String>, Option<String>, String, serde_json::Value), String> {
    // socks5://user:pass@host:port 或 host:port
    let (host, port, user, pass) = if let Some((userinfo, rest)) = body.rsplit_once('@') {
        let (h, p) = split_host_port(rest)?;
        let (u, pw) = match userinfo.split_once(':') {
            Some((u, pw)) => (Some(u.to_string()), Some(pw.to_string())),
            None => (Some(userinfo.to_string()), None),
        };
        (h, p, u, pw)
    } else {
        let (h, p) = split_host_port(body)?;
        (h, p, None, None)
    };
    let raw = json!({
        "type": kind, "server": host, "server_port": port, "name": name
    });
    Ok((host, port, user, pass, kind.to_string(), raw))
}

fn split_host_port(s: &str) -> Result<(String, u16), String> {
    // 去掉 query
    let s = s.split('?').next().unwrap_or(s);
    let (host, port) = if let Some(stripped) = s.strip_prefix('[') {
        // IPv6 [::1]:8080
        let (h, p) = stripped.split_once(']').ok_or("IPv6 格式错误")?;
        let port = p.trim_start_matches(':').parse::<u16>().map_err(|_| "端口非法".to_string())?;
        (h.to_string(), port)
    } else {
        let (h, p) = s.rsplit_once(':').ok_or("缺少 :端口".to_string())?;
        let port = p.parse::<u16>().map_err(|_| "端口非法".to_string())?;
        (h.to_string(), port)
    };
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{detect_format, SubFormat};

    #[test]
    fn raw_http_list_parses_user_pass_and_plain() {
        let text = "\
as7ajtk1t6o8:w3h2qvz5fe6plx6@65.111.31.111:3129
r27j6txj5s7j:994vipp2hrqaqh7@209.50.180.207:3129
108.181.22.37:8080
# 这是注释，应跳过
1.2.3.4
";
        let r = parse_raw_http_list(text);
        // 注释行在计数前已被过滤，total 不含注释
        assert_eq!(r.total, 4, "应计入 4 行（注释除外）");
        // 3 行有效代理（2 带认证 + 1 纯 host:port），缺端口行被跳过
        assert_eq!(r.nodes.len(), 3, "应解析出 3 个有效代理，跳过 1 行");
        assert!(r.skipped.len() >= 1, "缺端口行应被跳过");

        let with_auth = r.nodes.iter().find(|n| n.username.is_some()).unwrap();
        assert_eq!(with_auth.host, "65.111.31.111");
        assert_eq!(with_auth.port, 3129);
        assert_eq!(with_auth.username.as_deref(), Some("as7ajtk1t6o8"));
        assert_eq!(with_auth.password.as_deref(), Some("w3h2qvz5fe6plx6"));
        assert_eq!(with_auth.kind, "http");
        // raw_config 应带 username/password 字段
        let raw = with_auth.raw.as_object().unwrap();
        assert_eq!(raw.get("username").unwrap().as_str(), Some("as7ajtk1t6o8"));
        assert_eq!(raw.get("password").unwrap().as_str(), Some("w3h2qvz5fe6plx6"));

        let plain = r.nodes.iter().find(|n| n.username.is_none()).unwrap();
        assert_eq!(plain.host, "108.181.22.37");
        assert_eq!(plain.port, 8080);
    }

    #[test]
    fn detect_raw_http_over_clash_and_uri() {
        // 纯文本代理表不应被识别成 base64/uri/clash
        let raw = "a:b@1.2.3.4:3129\nc:d@5.6.7.8:3129\n";
        assert_eq!(detect_format(raw), SubFormat::RawHttp);

        // 带方案前缀的应为 Uri，而非 RawHttp
        let uri = "ss://YWVzLTEyOC1nY206cGFzcw@example.com:8388#n\n";
        assert_eq!(detect_format(uri), SubFormat::Uri);

        // Clash YAML 仍优先
        let clash = "proxies:\n  - name: x\n    type: http\n    server: 1.1.1.1\n    port: 80\n";
        assert_eq!(detect_format(clash), SubFormat::Clash);
    }

    #[test]
    fn vless_uri_keeps_reality_params() {
        // 真实机场下发的 vless:// URI（含 Reality 全参）
        let uri = "vless://7a52bf04-05dc-4251-9a3a-160670a5a8f8@18.136.212.107:50284?mode=multi&security=reality&encryption=none&type=tcp&flow=xtls-rprx-vision&pbk=cv23j5RQKJBa72H9O_Ui-yWvKJ5TeSf08gmqIYJ2JG0&sid=35e0273c5d256abb&sni=www.tue.nl&servername=www.tue.nl&fp=chrome#%F0%9F%87%AD%F0%9F%87%B0%E9%A6%99%E6%B8%AF01";
        let r = parse_uri_list(uri);
        assert_eq!(r.nodes.len(), 1);
        let n = &r.nodes[0];
        assert_eq!(n.kind, "vless");
        assert_eq!(n.host, "18.136.212.107");
        assert_eq!(n.port, 50284);
        // raw_config 必须保留桥接翻译所需的全部字段
        let raw = n.raw.as_object().unwrap();
        assert_eq!(raw.get("port").and_then(|v| v.as_u64()), Some(50284));
        assert_eq!(raw.get("flow").and_then(|v| v.as_str()), Some("xtls-rprx-vision"));
        assert_eq!(raw.get("tls").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(raw.get("sni").and_then(|v| v.as_str()), Some("www.tue.nl"));
        assert_eq!(raw.get("client-fingerprint").and_then(|v| v.as_str()), Some("chrome"));
        let ro = raw.get("reality-opts").unwrap().as_object().unwrap();
        assert_eq!(
            ro.get("public-key").and_then(|v| v.as_str()),
            Some("cv23j5RQKJBa72H9O_Ui-yWvKJ5TeSf08gmqIYJ2JG0")
        );
        assert_eq!(ro.get("short-id").and_then(|v| v.as_str()), Some("35e0273c5d256abb"));
    }

    #[test]
    fn hysteria2_uri_keeps_sni_insecure_obfs() {
        let uri = "hysteria2://pass123@a6.mhlnf.cn:41391?sni=www.bing.com&insecure=1&obfs=salamander&obfs-password=obpw#%E9%A6%99%E6%B8%AF01";
        let r = parse_uri_list(uri);
        let n = &r.nodes[0];
        assert_eq!(n.kind, "hysteria2");
        assert_eq!(n.port, 41391);
        let raw = n.raw.as_object().unwrap();
        assert_eq!(raw.get("port").and_then(|v| v.as_u64()), Some(41391));
        assert_eq!(raw.get("sni").and_then(|v| v.as_str()), Some("www.bing.com"));
        assert_eq!(raw.get("skip-cert-verify").and_then(|v| v.as_bool()), Some(true));
        let ob = raw.get("obfs").unwrap().as_object().unwrap();
        assert_eq!(ob.get("type").and_then(|v| v.as_str()), Some("salamander"));
        assert_eq!(ob.get("password").and_then(|v| v.as_str()), Some("obpw"));
    }

    #[test]
    fn trojan_uri_keeps_sni_and_insecure() {
        let uri = "trojan://pw@1.2.3.4:443?sni=x.com&allowInsecure=1#tj";
        let r = parse_uri_list(uri);
        let n = &r.nodes[0];
        assert_eq!(n.kind, "trojan");
        let raw = n.raw.as_object().unwrap();
        assert_eq!(raw.get("tls").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(raw.get("sni").and_then(|v| v.as_str()), Some("x.com"));
        assert_eq!(raw.get("skip-cert-verify").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(raw.get("port").and_then(|v| v.as_u64()), Some(443));
    }

    #[test]
    fn vless_uri_without_security_has_no_tls() {
        // 无 security 参数 → 不开 TLS，不能凭空捏造 reality
        let uri = "vless://u-1@1.2.3.4:443?type=tcp#n";
        let r = parse_uri_list(uri);
        let raw = r.nodes[0].raw.as_object().unwrap();
        assert!(raw.get("tls").is_none());
        assert!(raw.get("reality-opts").is_none());
    }

    #[test]
    fn uri_raw_config_translates_to_singbox() {
        // 端到端：URI 解析的 raw_config 必须能被桥接翻译器接受
        let uri = "vless://7a52bf04-05dc-4251-9a3a-160670a5a8f8@18.136.212.107:50284?security=reality&type=tcp&flow=xtls-rprx-vision&pbk=cv23j5RQKJBa72H9O_Ui-yWvKJ5TeSf08gmqIYJ2JG0&sid=35e0273c5d256abb&sni=www.tue.nl&fp=chrome#n";
        let r = parse_uri_list(uri);
        let out = iprelay_bridge::translate::to_singbox_outbound(&r.nodes[0].raw).unwrap();
        assert_eq!(out["server_port"], 50284);
        assert_eq!(out["flow"], "xtls-rprx-vision");
        assert_eq!(out["tls"]["enabled"], true);
        assert_eq!(out["tls"]["reality"]["public_key"], "cv23j5RQKJBa72H9O_Ui-yWvKJ5TeSf08gmqIYJ2JG0");
        assert_eq!(out["tls"]["utls"]["fingerprint"], "chrome");
    }
}
