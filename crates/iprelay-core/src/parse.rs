//! 代理导入解析器 —— 多分隔符容错。
//!
//! 支持的输入格式（每行一条，大小写不敏感）：
//!
//! ```text
//! 1.2.3.4 8080 user pass                  # 空格分隔（原始需求格式）
//! 1.2.3.4:8080:user:pass                  # 冒号分隔
//! 1.2.3.4,8080,user,pass                  # 逗号分隔
//! 1.2.3.4<TAB>8080<TAB>user<TAB>pass      # 制表符分隔
//! 1.2.3.4:8080                            # 无认证
//! user:pass@1.2.3.4:8080                  # 认证前置（URL 风格）
//! 1.2.3.4:8080@user:pass                  # 认证后置（部分供应商）
//! http://user:pass@1.2.3.4:8080           # 带 scheme
//! socks5://user:pass@1.2.3.4:8080
//! [2001:db8::1]:8080:user:pass            # IPv6 需方括号
//! proxy.vendor.com:8080 user pass         # 域名代理
//! ```
//!
//! 行尾可追加元数据（`#` 后必须含 `=`，否则视为注释被忽略）：
//! ```text
//! 1.2.3.4 8080 u p  #country=US;vendor=abc;weight=200;tag=hot,us;proto=socks5;ttl=3600
//! ```

use crate::types::{make_node_id, Health, Node, NodeState, UpstreamProto};
use crate::{now_ts, Error, Result};
use serde::{Deserialize, Serialize};

/// 解析出的一条代理（尚未落库）
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedProxy {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub proto: Option<UpstreamProto>,
    pub country: Option<String>,
    pub vendor: Option<String>,
    pub tags: Vec<String>,
    pub weight: Option<u32>,
    /// 自定义 TTL（秒）；None 表示用全局默认 24h
    pub ttl_secs: Option<i64>,
}

impl ParsedProxy {
    /// 转换为完整 Node。`default_proto` 与 `default_ttl` 来自全局配置。
    pub fn into_node(self, default_proto: UpstreamProto, default_ttl: i64) -> Node {
        let now = now_ts();
        let proto = self.proto.unwrap_or(default_proto);
        let id = make_node_id(&self.host, self.port, self.username.as_deref());
        Node {
            id,
            host: self.host,
            port: self.port,
            username: self.username,
            password: self.password,
            proto,
            country: self.country,
            vendor: self.vendor,
            tags: self.tags,
            weight: self.weight.unwrap_or(100),
            state: NodeState::Pending,
            created_at: now,
            updated_at: now,
            expire_at: now + self.ttl_secs.unwrap_or(default_ttl),
            draining_since: None,
            disabled: false,
            raw_config: None,
            subscription_id: None,
            bridge_port: None,
            tls: false,
            skip_cert_verify: false,
            geo: None,
            health: Health::default(),
        }
    }
}

/// 单行解析结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineResult {
    pub line_no: usize,
    pub raw: String,
    pub ok: bool,
    pub endpoint: Option<String>,
    pub username: Option<String>,
    pub proto: Option<String>,
    pub error: Option<String>,
}

/// 批量解析报告
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParseReport {
    pub total_lines: usize,
    pub parsed: usize,
    pub skipped: usize,
    pub failed: usize,
    pub results: Vec<LineResult>,
}

/// 批量解析文本，返回 (成功解析的代理列表, 报告)
pub fn parse_batch(text: &str) -> (Vec<ParsedProxy>, ParseReport) {
    let mut proxies = Vec::new();
    let mut report = ParseReport::default();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        report.total_lines += 1;

        if line.is_empty() || line.starts_with("//") || is_pure_comment(line) {
            report.skipped += 1;
            continue;
        }

        match parse_line(line) {
            Ok(p) => {
                report.parsed += 1;
                report.results.push(LineResult {
                    line_no,
                    raw: raw_line.to_string(),
                    ok: true,
                    endpoint: Some(format!("{}:{}", p.host, p.port)),
                    username: p.username.clone(),
                    proto: p.proto.map(|x| x.to_string()),
                    error: None,
                });
                proxies.push(p);
            }
            Err(e) => {
                report.failed += 1;
                report.results.push(LineResult {
                    line_no,
                    raw: raw_line.to_string(),
                    ok: false,
                    endpoint: None,
                    username: None,
                    proto: None,
                    error: Some(e.to_string()),
                });
            }
        }
    }
    (proxies, report)
}

fn is_pure_comment(line: &str) -> bool {
    line.starts_with('#') && !line.contains('=')
}

/// 解析单行
pub fn parse_line(input: &str) -> Result<ParsedProxy> {
    let (body, meta) = split_meta(input);
    let body = body.trim();
    if body.is_empty() {
        return Err(Error::parse("空行"));
    }

    // 1) scheme
    let (mut proto, rest) = strip_scheme(body);

    // 2) '@' 形态
    let core = rest.trim();
    let parsed = if let Some(at) = core.rfind('@') {
        let left = &core[..at];
        let right = &core[at + 1..];
        // 先试 右侧=host:port（URL 风格 user:pass@host:port）
        match split_host_port(right) {
            Ok((h, p)) => {
                let (u, pw) = split_user_pass(left);
                ParsedProxy {
                    host: h,
                    port: p,
                    username: u,
                    password: pw,
                    proto: None,
                    country: None,
                    vendor: None,
                    tags: vec![],
                    weight: None,
                    ttl_secs: None,
                }
            }
            // 再试 左侧=host:port（host:port@user:pass）
            Err(_) => {
                let (h, p) = split_host_port(left)?;
                let (u, pw) = split_user_pass(right);
                ParsedProxy {
                    host: h,
                    port: p,
                    username: u,
                    password: pw,
                    proto: None,
                    country: None,
                    vendor: None,
                    tags: vec![],
                    weight: None,
                    ttl_secs: None,
                }
            }
        }
    } else {
        parse_delimited(core)?
    };

    let mut out = parsed;
    // 3) 元数据覆盖
    if let Some(meta) = meta {
        apply_meta(&mut out, meta, &mut proto)?;
    }
    if out.proto.is_none() {
        out.proto = proto;
    }
    validate(&out)?;
    Ok(out)
}

/// 剥离 `scheme://` 前缀
fn strip_scheme(s: &str) -> (Option<UpstreamProto>, &str) {
    if let Some(pos) = s.find("://") {
        let scheme = &s[..pos];
        let rest = &s[pos + 3..];
        match scheme.parse::<UpstreamProto>() {
            Ok(p) => (Some(p), rest),
            Err(_) => (None, rest),
        }
    } else {
        (None, s)
    }
}

/// 分离行尾元数据：仅当 `#` 之后含 `=` 才视为元数据，否则当注释丢弃
fn split_meta(s: &str) -> (&str, Option<&str>) {
    match s.find('#') {
        Some(pos) => {
            let after = &s[pos + 1..];
            if after.contains('=') {
                (&s[..pos], Some(after))
            } else {
                (&s[..pos], None)
            }
        }
        None => (s, None),
    }
}

fn apply_meta(p: &mut ParsedProxy, meta: &str, proto_hint: &mut Option<UpstreamProto>) -> Result<()> {
    for kv in meta.split(|c| c == ';' || c == '|') {
        let kv = kv.trim();
        if kv.is_empty() {
            continue;
        }
        let (k, v) = match kv.split_once('=') {
            Some(x) => x,
            None => continue,
        };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim();
        match k.as_str() {
            "country" | "cc" | "region" => p.country = Some(v.to_ascii_uppercase()),
            "vendor" | "provider" | "supplier" => p.vendor = Some(v.to_string()),
            "tag" | "tags" => {
                p.tags = v
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect()
            }
            "weight" | "w" => {
                p.weight = Some(v.parse::<u32>().map_err(|_| Error::parse(format!("weight 非法: {v}")))?)
            }
            "ttl" | "ttl_secs" | "expire_in" => {
                p.ttl_secs =
                    Some(v.parse::<i64>().map_err(|_| Error::parse(format!("ttl 非法: {v}")))?)
            }
            "proto" | "protocol" | "type" => {
                let pr: UpstreamProto = v.parse()?;
                p.proto = Some(pr);
                *proto_hint = Some(pr);
            }
            _ => {}
        }
    }
    Ok(())
}

/// 处理无 '@' 的分隔符形态
fn parse_delimited(core: &str) -> Result<ParsedProxy> {
    // 统一把 tab / 逗号 / 分号 / 多空格 归一为单空格
    let normalized: String = core
        .chars()
        .map(|c| if c == '\t' || c == ',' || c == ';' { ' ' } else { c })
        .collect();
    let parts: Vec<&str> = normalized.split_whitespace().collect();

    if parts.is_empty() {
        return Err(Error::parse("空内容"));
    }

    // 单 token：整体按 ':' 切
    if parts.len() == 1 {
        return parse_colon_form(parts[0]);
    }

    // parts[0] 自带 host:port（如 "1.2.3.4:8080 user pass"）
    if let Ok((h, p)) = split_host_port(parts[0]) {
        if looks_like_hostport(parts[0]) {
            let username = parts.get(1).map(|s| s.to_string());
            let password = parts.get(2).map(|s| s.to_string());
            return Ok(mk(h, p, username, password));
        }
    }

    // 形如 "host port [user] [pass]"
    let host = parts[0].to_string();
    let port = parts
        .get(1)
        .ok_or_else(|| Error::parse("缺少端口"))?
        .parse::<u16>()
        .map_err(|_| Error::parse(format!("端口非法: {}", parts[1])))?;
    let username = parts.get(2).map(|s| s.to_string());
    let password = parts.get(3).map(|s| s.to_string());
    Ok(mk(strip_brackets(&host), port, username, password))
}

/// `host:port[:user[:pass]]`
fn parse_colon_form(tok: &str) -> Result<ParsedProxy> {
    // IPv6 带方括号：[::1]:8080:user:pass
    if tok.starts_with('[') {
        let close = tok.find(']').ok_or_else(|| Error::parse("IPv6 缺少 ]"))?;
        let host = tok[1..close].to_string();
        let tail = tok[close + 1..].trim_start_matches(':');
        let segs: Vec<&str> = tail.split(':').collect();
        let port = segs
            .first()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or_else(|| Error::parse("IPv6 端口非法"))?;
        return Ok(mk(
            host,
            port,
            segs.get(1).map(|s| s.to_string()),
            segs.get(2).map(|s| s.to_string()),
        ));
    }

    let segs: Vec<&str> = tok.split(':').collect();
    match segs.len() {
        2 => {
            let port = segs[1]
                .parse::<u16>()
                .map_err(|_| Error::parse(format!("端口非法: {}", segs[1])))?;
            Ok(mk(segs[0].to_string(), port, None, None))
        }
        3 => {
            let port = segs[1]
                .parse::<u16>()
                .map_err(|_| Error::parse(format!("端口非法: {}", segs[1])))?;
            Ok(mk(segs[0].to_string(), port, Some(segs[2].to_string()), None))
        }
        n if n >= 4 => {
            let port = segs[1]
                .parse::<u16>()
                .map_err(|_| Error::parse(format!("端口非法: {}", segs[1])))?;
            // 密码中可能含 ':'，把第 4 段之后全部拼回
            let pass = segs[3..].join(":");
            Ok(mk(
                segs[0].to_string(),
                port,
                Some(segs[2].to_string()),
                Some(pass),
            ))
        }
        _ => Err(Error::parse(format!("无法识别的格式: {tok}"))),
    }
}

fn mk(host: String, port: u16, username: Option<String>, password: Option<String>) -> ParsedProxy {
    ParsedProxy {
        host,
        port,
        username: username.filter(|s| !s.is_empty()),
        password: password.filter(|s| !s.is_empty()),
        proto: None,
        country: None,
        vendor: None,
        tags: vec![],
        weight: None,
        ttl_secs: None,
    }
}

/// 拆 `host:port`，IPv6 需方括号
fn split_host_port(s: &str) -> Result<(String, u16)> {
    let s = s.trim();
    if s.starts_with('[') {
        let close = s.find(']').ok_or_else(|| Error::parse("IPv6 缺少 ]"))?;
        let host = s[1..close].to_string();
        let rest = s[close + 1..].trim_start_matches(':');
        let port = rest
            .parse::<u16>()
            .map_err(|_| Error::parse("IPv6 端口非法"))?;
        return Ok((host, port));
    }
    let (h, p) = s
        .rsplit_once(':')
        .ok_or_else(|| Error::parse(format!("缺少端口: {s}")))?;
    let port = p
        .parse::<u16>()
        .map_err(|_| Error::parse(format!("端口非法: {p}")))?;
    if h.is_empty() {
        return Err(Error::parse("主机为空"));
    }
    Ok((h.to_string(), port))
}

/// 判断 token 是否"看起来像 host:port"（恰好一个 ':' 且右侧是数字）
fn looks_like_hostport(s: &str) -> bool {
    if s.starts_with('[') {
        return true;
    }
    match s.rsplit_once(':') {
        Some((h, p)) => !h.contains(':') && p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty(),
        None => false,
    }
}

fn split_user_pass(s: &str) -> (Option<String>, Option<String>) {
    let s = s.trim();
    if s.is_empty() {
        return (None, None);
    }
    match s.split_once(':') {
        Some((u, p)) => (
            Some(pct_decode(u)).filter(|x| !x.is_empty()),
            Some(pct_decode(p)).filter(|x| !x.is_empty()),
        ),
        None => (Some(pct_decode(s)), None),
    }
}

fn pct_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .to_string()
}

fn strip_brackets(s: &str) -> String {
    s.trim_start_matches('[').trim_end_matches(']').to_string()
}

fn validate(p: &ParsedProxy) -> Result<()> {
    if p.host.is_empty() {
        return Err(Error::parse("主机为空"));
    }
    if p.port == 0 {
        return Err(Error::parse("端口不能为 0"));
    }
    // 主机必须是 IP 或合法域名字符
    let valid_chars = p
        .host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' || c == ':');
    if !valid_chars {
        return Err(Error::parse(format!("主机名含非法字符: {}", p.host)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> ParsedProxy {
        parse_line(s).unwrap_or_else(|e| panic!("解析失败 {s:?}: {e}"))
    }

    #[test]
    fn space_separated() {
        let r = p("1.2.3.4 8080 user pass");
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.port, 8080);
        assert_eq!(r.username.as_deref(), Some("user"));
        assert_eq!(r.password.as_deref(), Some("pass"));
    }

    #[test]
    fn colon_separated() {
        let r = p("1.2.3.4:8080:user:pass");
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.port, 8080);
        assert_eq!(r.username.as_deref(), Some("user"));
        assert_eq!(r.password.as_deref(), Some("pass"));
    }

    #[test]
    fn comma_and_tab() {
        let r = p("1.2.3.4,8080,user,pass");
        assert_eq!(r.port, 8080);
        let r = p("1.2.3.4\t8080\tuser\tpass");
        assert_eq!(r.username.as_deref(), Some("user"));
    }

    #[test]
    fn no_auth() {
        let r = p("1.2.3.4:8080");
        assert!(r.username.is_none());
        assert!(r.password.is_none());
        let r = p("1.2.3.4 8080");
        assert_eq!(r.port, 8080);
    }

    #[test]
    fn url_style_auth_first() {
        let r = p("user:pass@1.2.3.4:8080");
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.username.as_deref(), Some("user"));
        assert_eq!(r.password.as_deref(), Some("pass"));
    }

    #[test]
    fn auth_last() {
        let r = p("1.2.3.4:8080@user:pass");
        assert_eq!(r.host, "1.2.3.4");
        assert_eq!(r.port, 8080);
        assert_eq!(r.username.as_deref(), Some("user"));
        assert_eq!(r.password.as_deref(), Some("pass"));
    }

    #[test]
    fn with_scheme() {
        let r = p("socks5://user:pass@1.2.3.4:1080");
        assert_eq!(r.proto, Some(UpstreamProto::Socks5));
        assert_eq!(r.port, 1080);
        let r = p("http://1.2.3.4:8080");
        assert_eq!(r.proto, Some(UpstreamProto::Http));
    }

    #[test]
    fn hostport_then_userpass() {
        let r = p("proxy.vendor.com:8080 user pass");
        assert_eq!(r.host, "proxy.vendor.com");
        assert_eq!(r.port, 8080);
        assert_eq!(r.password.as_deref(), Some("pass"));
    }

    #[test]
    fn ipv6_bracketed() {
        let r = p("[2001:db8::1]:8080:user:pass");
        assert_eq!(r.host, "2001:db8::1");
        assert_eq!(r.port, 8080);
        assert_eq!(r.username.as_deref(), Some("user"));
    }

    #[test]
    fn password_with_colon() {
        let r = p("1.2.3.4:8080:user:pa:ss");
        assert_eq!(r.password.as_deref(), Some("pa:ss"));
    }

    #[test]
    fn metadata() {
        let r = p("1.2.3.4 8080 u pw #country=us;vendor=abc;weight=200;tag=hot,cn;proto=socks5;ttl=3600");
        assert_eq!(r.country.as_deref(), Some("US"));
        assert_eq!(r.vendor.as_deref(), Some("abc"));
        assert_eq!(r.weight, Some(200));
        assert_eq!(r.tags, vec!["hot".to_string(), "cn".to_string()]);
        assert_eq!(r.proto, Some(UpstreamProto::Socks5));
        assert_eq!(r.ttl_secs, Some(3600));
    }

    #[test]
    fn percent_encoded_credentials() {
        let r = p("us%20er:p%40ss@1.2.3.4:8080");
        assert_eq!(r.username.as_deref(), Some("us er"));
        assert_eq!(r.password.as_deref(), Some("p@ss"));
    }

    #[test]
    fn batch_mixed() {
        let text = "\
# 这是注释
1.2.3.4 8080 u1 p1
5.6.7.8:3128:u2:p2
socks5://u3:p3@9.9.9.9:1080

坏行没有端口
10.0.0.1:99999
";
        let (list, rep) = parse_batch(text);
        assert_eq!(list.len(), 3);
        assert_eq!(rep.parsed, 3);
        assert_eq!(rep.failed, 2);
        assert!(rep.skipped >= 2);
    }

    #[test]
    fn reject_bad_port() {
        assert!(parse_line("1.2.3.4:99999").is_err());
        assert!(parse_line("1.2.3.4:0").is_err());
        assert!(parse_line("just-a-word").is_err());
    }
}
