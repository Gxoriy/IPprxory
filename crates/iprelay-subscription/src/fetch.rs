//! 订阅拉取：HTTP GET 订阅链接，返回原始文本。
//!
//! 机场证书多为自签 / 短链 / SNI 不匹配，故默认 `danger_accept_invalid_certs`，
//! 并允许调用方自带 User-Agent（部分机场按 UA 下发不同节点集）。

use anyhow::{Context, Result};

/// 默认 User-Agent。
///
/// 许多机场面板（v2board / sspanel / 各类自建订阅）会按 `User-Agent` 过滤：
/// 未携带或携带非浏览器 UA 时直接返回 404。这里默认带一个常见浏览器 UA，
/// 调用方仍可通过 `ua` 参数覆盖（例如某些机场要求特定 UA 才下发节点）。
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 拉取订阅原始文本。
///
/// - `url`      订阅链接（可能含 token 查询参数）
/// - `ua`       自定义 User-Agent，空串表示使用 [`DEFAULT_USER_AGENT`]
/// - `timeout_ms` 超时（毫秒）
pub async fn fetch_subscription_text(url: &str, ua: &str, timeout_ms: u64) -> Result<String> {
    let ua = if ua.is_empty() { DEFAULT_USER_AGENT } else { ua };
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
            "text/plain, application/json, */*",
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
    if text.trim().is_empty() {
        anyhow::bail!("订阅响应为空: {url}");
    }
    Ok(text)
}
