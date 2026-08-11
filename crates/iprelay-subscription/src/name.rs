//! 节点名解析：国旗 emoji → ISO 3166-1 alpha-2 国家码；`|` 分隔标签提取。
//!
//! 样例：`🇰🇷KR_1|723KB/s|GPT⁺-KR|YT-KR|GM-KR|0%`

/// 区域指示符基址
const REGIONAL_BASE: u32 = 0x1F1E6;

/// 国旗 emoji（两个区域指示符）→ 国家码
pub fn country_from_flag(name: &str) -> Option<String> {
    let mut chars = name.chars();
    let c1 = chars.next()?;
    let c2 = chars.next()?;
    let r1 = (c1 as u32).wrapping_sub(REGIONAL_BASE);
    let r2 = (c2 as u32).wrapping_sub(REGIONAL_BASE);
    if r1 <= 25 && r2 <= 25 {
        let code = format!(
            "{}{}",
            (b'A' + r1 as u8) as char,
            (b'A' + r2 as u8) as char
        );
        Some(code)
    } else {
        None
    }
}

/// 退化文本猜测（如 "KR_1" / "香港"）
pub fn country_from_text(name: &str) -> Option<String> {
    let upper = name.to_uppercase();
    let patterns: &[(&str, &str)] = &[
        ("KR", "KR"), ("한국", "KR"), ("KOREA", "KR"),
        ("RO", "RO"), ("ROMANIA", "RO"),
        ("SG", "SG"), ("SINGAPORE", "SG"),
        ("DE", "DE"), ("GERMANY", "DE"),
        ("HK", "HK"), ("香港", "HK"), ("HONGKONG", "HK"),
        ("US", "US"), ("AMERICA", "US"), ("美国", "US"),
        ("JP", "JP"), ("JAPAN", "JP"), ("日本", "JP"),
        ("GB", "GB"), ("UK", "GB"), ("BRITAIN", "GB"), ("英国", "GB"),
        ("VN", "VN"), ("VIETNAM", "VN"), ("越南", "VN"),
        ("PL", "PL"), ("POLAND", "PL"),
        ("FR", "FR"), ("FRANCE", "FR"), ("法国", "FR"),
    ];
    for (pat, code) in patterns {
        if upper.contains(pat) {
            return Some(code.to_string());
        }
    }
    None
}

/// 综合：先国旗，后文本
pub fn country(name: &str) -> Option<String> {
    country_from_flag(name).or_else(|| country_from_text(name))
}

/// 按 `|` 切分提取标签
/// - `723KB/s` → "723KB/s" 速度标签（保留）
/// - `GPT⁺-KR` → 取 "GPT"（服务名）
/// - `YT-KR` / `GM-KR` → 取 "YT" / "GM"（平台）
/// - `0%` → 丢弃（纯百分比）
pub fn tags(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    for seg in name.split('|') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        // 纯百分比丢弃
        if seg.chars().all(|c| c.is_ascii_digit() || c == '%') {
            continue;
        }
        // 包含 `-` 的多段：取第一段（服务/平台标识）
        let cleaned: String = seg
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '+' || *c == '-' || *c == '_')
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        let token = if let Some((head, _)) = cleaned.split_once('-') {
            head.to_string()
        } else {
            cleaned
        };
        if !token.is_empty() && !out.contains(&token) {
            out.push(token);
        }
    }
    out
}

/// 解析 name → (country, tags)
pub fn parse_name(name: &str) -> (Option<String>, Vec<String>) {
    (country(name), tags(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_kr() {
        assert_eq!(country_from_flag("\u{1F1F0}\u{1F1F7}KR"), Some("KR".into()));
    }

    #[test]
    fn parse_sample_name() {
        let (c, t) = parse_name("\u{1F1F0}\u{1F1F7}KR_1|723KB/s|GPT⁺-KR|YT-KR|GM-KR|0%");
        assert_eq!(c, Some("KR".into()));
        assert!(t.contains(&"GPT".to_string()));
        assert!(t.contains(&"YT".to_string()));
        assert!(t.contains(&"GM".to_string()));
        assert!(!t.contains(&"0".to_string()));
    }
}
