//! 订阅拉取：HTTP GET 订阅链接，返回原始文本。
//!
//! 机场证书多为自签 / 短链 / SNI 不匹配，故默认 `danger_accept_invalid_certs`，
//! 并允许调用方自带 User-Agent（部分机场按 UA 下发不同节点集）。
//!
//! **UA 嗅探兜底（P0 修复）**：大量机场订阅面板（v2board / sspanel / 各类自建订阅）
//! 会按 `User-Agent` 决定是否下发节点——有的只对浏览器 UA 放款，有的（如本项目的
//! yuyun 机场）只对 Clash / mihomo UA 返回正文，否则直接 404。因此拉取时按顺序尝试
//! 多个候选 UA，任一返回非空 2xx 正文即采用，最大化兼容性。

use anyhow::{Context, Result};

/// 默认 User-Agent：浏览器 UA（部分面板要求浏览器 UA 才下发节点）。
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// Clash / mihomo UA：机场订阅客户端的事实标准，部分面板只对它返回正文。
pub const CLASH_USER_AGENT: &str = "clash-meta/1.18.0";

/// 拉取订阅原始文本。
///
/// - `url`        订阅链接（可能含 token 查询参数）
/// - `ua`         自定义 User-Agent，空串表示使用本模块的候选 UA 列表（clash → 浏览器）
/// - `timeout_ms` 超时（毫秒）
///
/// 拉取策略：
/// 1. 若调用方显式指定 `ua`，则以其为首选，再依次回退另一类 UA；
/// 2. 若 `ua` 为空，首选 `CLASH_USER_AGENT`（代理中继天然是 Clash 客户端），再回退浏览器 UA；
/// 3. 任一候选返回非空 2xx 正文即成功；全部失败则汇总报错。
pub async fn fetch_subscription_text(url: &str, ua: &str, timeout_ms: u64) -> Result<String> {
    let candidates: Vec<&str> = build_candidates(ua);
    let mut last_err: Option<String> = None;

    for cand in &candidates {
        match fetch_once(url, cand, timeout_ms).await {
            Ok(body) if !body.trim().is_empty() => {
                return Ok(body);
            }
            Ok(_) => {
                last_err = Some("订阅响应为空".into());
                continue;
            }
            Err(e) => {
                last_err = Some(e.to_string());
                continue;
            }
        }
    }

    anyhow::bail!(
        "订阅拉取失败（已尝试 UA: {}）：{}",
        candidates.join(", "),
        last_err.unwrap_or_else(|| "未知错误".into())
    )
}

/// 构造候选 UA 列表（去重，首选在前）。
fn build_candidates(ua: &str) -> Vec<&str> {
    let mut list: Vec<&str> = Vec::new();
    if !ua.is_empty() {
        list.push(ua);
    } else {
        // 空 UA：优先 clash（代理中继天然客户端），再浏览器兜底
        list.push(CLASH_USER_AGENT);
    }
    if !list.contains(&CLASH_USER_AGENT) {
        list.push(CLASH_USER_AGENT);
    }
    if !list.contains(&DEFAULT_USER_AGENT) {
        list.push(DEFAULT_USER_AGENT);
    }
    list
}

/// 单次拉取（单 UA）。非 2xx 直接报错；2xx 但正文为空也由上层判断。
async fn fetch_once(url: &str, ua: &str, timeout_ms: u64) -> Result<String> {
    let mut b = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        // 机场证书常自签，跳过证书校验（仅用于拉取订阅清单，不用于转发流量）
        .danger_accept_invalid_certs(true);
    b = b.user_agent(ua);
    let client = b.build().context("构造订阅拉取客户端失败")?;

    let resp = client
        .get(url)
        .header(
            reqwest::header::ACCEPT,
            "text/plain, application/json, application/yaml, */*",
        )
        .send()
        .await
        .with_context(|| format!("拉取订阅失败: {url}"))?;

    let status = resp.status();
    if !status.is_success() {
        anyhow::bail!("订阅拉取 HTTP {status}: {url}");
    }

    let text = resp
        .text()
        .await
        .context("读取订阅响应体失败")?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_explicit_ua_keeps_order_and_adds_fallbacks() {
        let c = build_candidates("MyAgent/1.0");
        assert_eq!(c[0], "MyAgent/1.0");
        assert!(c.contains(&CLASH_USER_AGENT));
        assert!(c.contains(&DEFAULT_USER_AGENT));
        assert_eq!(c.len(), 3);
    }

    #[test]
    fn candidates_empty_prefers_clash_then_browser() {
        let c = build_candidates("");
        assert_eq!(c[0], CLASH_USER_AGENT);
        assert_eq!(c[1], DEFAULT_USER_AGENT);
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn candidates_no_duplicate_when_explicit_clash() {
        let c = build_candidates(CLASH_USER_AGENT);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], CLASH_USER_AGENT);
        assert!(c.contains(&DEFAULT_USER_AGENT));
    }
}
