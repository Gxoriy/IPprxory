//! Clash 格式订阅解析（YAML `proxies:` 列表）。
//!
//! 样例见 `data/节点.yml`：支持 vless / trojan / http / hysteria / hysteria2 / mieru 等 type。
//! 注意点：
//! - `port` 字段可能是整数或字符串（如 `"9002"`），必须宽松处理。
//! - 空 `username`/`password` 归一化为 `None`，避免 ID 碰撞。
//! - `tls: true` 的 http 节点为 HTTPS 代理（到代理这一跳加密），标 `tls=true` 供数据面 TLS 包装。

use crate::{name, ParsedNode, SubParseResult};
use anyhow::Result;
use serde::Deserialize;
use serde_yaml_ng::Value;

/// 解析 Clash YAML 文本
pub fn parse_clash(text: &str) -> Result<SubParseResult> {
    let docs = serde_yaml_ng::Deserializer::from_str(text);
    let mut result = SubParseResult::default();

    for doc in docs {
        let v: Value = match serde_yaml_ng::Value::deserialize(doc) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let proxies = v
            .get("proxies")
            .and_then(|p| p.as_sequence())
            .cloned()
            .unwrap_or_default();

        for p in proxies {
            result.total += 1;
            match parse_one(&p) {
                Ok(node) => result.nodes.push(node),
                Err(e) => {
                    let name = p.get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("<unknown>")
                        .to_string();
                    result.skipped.push((name, e));
                }
            }
        }
    }

    Ok(result)
}

fn parse_one(v: &Value) -> Result<ParsedNode, String> {
    let kind = v
        .get("type")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "缺少 type 字段".to_string())?
        .to_ascii_lowercase();

    let name = v
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("")
        .to_string();

    let host = v
        .get("server")
        .and_then(|s| s.as_str())
        .ok_or_else(|| format!("节点 {name}: 缺少 server"))?
        .to_string();

    let port = flex_port(v.get("port")).ok_or_else(|| format!("节点 {name}: port 非法"))?;

    // 凭据归一化
    let username = opt_str(v.get("username")).filter(|s| !s.is_empty());
    let password = opt_str(v.get("password")).filter(|s| !s.is_empty());

    let tls = v
        .get("tls")
        .and_then(|t| t.as_bool())
        .unwrap_or(false);
    let sni = opt_str(v.get("sni")).or_else(|| opt_str(v.get("servername")));
    let skip_cert_verify = v
        .get("skip-cert-verify")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);

    // 国家 / 标签从 name 推断
    let (country, tags) = name::parse_name(&name);

    // raw_config：保留原始协议参数，供桥接与展示
    let raw: serde_json::Value = yaml_to_json(v);

    Ok(ParsedNode {
        name,
        host,
        port,
        username,
        password,
        kind,
        tls,
        sni,
        skip_cert_verify,
        country,
        tags,
        raw,
    })
}

/// port 可能是 9002 或 "9002"
pub fn flex_port(v: Option<&Value>) -> Option<u16> {
    let v = v?;
    v.as_u64().map(|n| n as u16).or_else(|| {
        v.as_str()
            .and_then(|s| s.trim().parse::<u16>().ok())
    })
}

fn opt_str(v: Option<&Value>) -> Option<String> {
    v.and_then(|s| s.as_str()).map(|s| s.to_string())
}

/// serde_yaml_ng::Value → serde_json::Value
fn yaml_to_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Null => serde_json::Value::Null,
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::Number(n) => {
            // 保留整数形态：serde_json 的 as_u64 对浮点变体返回 None，
            // 否则 raw_config 里的 port 等整型字段会被翻译层当作缺失而落到 0。
            if let Some(i) = n.as_i64() {
                serde_json::Value::from(i)
            } else if let Some(f) = n.as_f64() {
                serde_json::Value::from(f)
            } else {
                serde_json::Value::Null
            }
        }
        Value::String(s) => serde_json::Value::String(s.clone()),
        Value::Sequence(seq) => {
            serde_json::Value::Array(seq.iter().map(yaml_to_json).collect())
        }
        Value::Mapping(map) => {
            let mut obj = serde_json::Map::new();
            for (k, val) in map {
                let key = match k {
                    Value::String(s) => s.clone(),
                    other => serde_yaml_ng::to_string(other).unwrap_or_default(),
                };
                obj.insert(key, yaml_to_json(val));
            }
            serde_json::Value::Object(obj)
        }
        Value::Tagged(t) => yaml_to_json(&t.value),
    }
}
