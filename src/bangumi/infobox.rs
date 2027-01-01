use std::collections::HashSet;

/// Deterministically extracted metadata from Bangumi wiki infobox syntax.
/// Raw infobox text is intentionally NOT stored in archive.db.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedInfobox {
    pub aliases: Vec<String>,
    pub zh_name: Option<String>,
    pub en_name: Option<String>,
    pub official_website: Option<String>,
    pub duration: Option<String>,
    pub total_episodes: Option<i64>,
    pub original_source: Option<String>,
    pub air_date: Option<String>,
    pub broadcast_weekday: Option<u8>,
    pub broadcast_time: Option<String>,
    pub tv_station: Option<String>,
    pub origin_country_hint: Option<String>,
}

pub fn parse_infobox(raw: &str) -> ParsedInfobox {
    let mut parsed = ParsedInfobox::default();
    let mut seen_aliases = HashSet::new();
    let mut in_alias_block = false;
    let mut in_website_block = false;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("{{") || line == "}}" {
            continue;
        }

        if in_alias_block {
            if line.starts_with('}') {
                in_alias_block = false;
                continue;
            }
            if let Some(val) = extract_block_value(line) {
                push_alias(&mut parsed.aliases, &mut seen_aliases, &val);
            }
            continue;
        }

        if in_website_block {
            if line.starts_with('}') {
                in_website_block = false;
                continue;
            }
            if parsed.official_website.is_none() {
                if let Some(val) = extract_block_value(line) {
                    if val.starts_with("http://") || val.starts_with("https://") {
                        parsed.official_website = Some(val);
                    }
                }
            }
            continue;
        }

        let Some(rest) = line.strip_prefix('|') else {
            continue;
        };
        let Some((key_raw, val_raw)) = split_kv(rest) else {
            continue;
        };
        let key = key_raw.trim();
        let val = val_raw.trim();

        if key == "别名" || key.eq_ignore_ascii_case("alias") || key.eq_ignore_ascii_case("aliases")
        {
            if val.starts_with('{') {
                if val.ends_with('}') {
                    // Single-line block: {[a|b]}
                    for item in val.trim_matches(|c| c == '{' || c == '}').split(']') {
                        if let Some(inner) = item.trim().strip_prefix('[') {
                            let candidate = inner.split('|').next_back().unwrap_or("").trim();
                            push_alias(&mut parsed.aliases, &mut seen_aliases, candidate);
                        }
                    }
                } else {
                    in_alias_block = true;
                }
            } else {
                push_alias(&mut parsed.aliases, &mut seen_aliases, val);
            }
            continue;
        }

        if val.starts_with('{') {
            if matches!(key, "官方网站" | "官网" | "Website" | "website") && !val.ends_with('}')
            {
                in_website_block = true;
            }
            continue;
        }

        let cleaned = val.trim_matches(|c| c == '{' || c == '}').trim();
        if cleaned.is_empty() {
            continue;
        }

        match key {
            "中文名" => {
                if parsed.zh_name.is_none() {
                    parsed.zh_name = Some(cleaned.to_string());
                }
                push_alias(&mut parsed.aliases, &mut seen_aliases, cleaned);
            }
            "英文名" | "English" | "english" => {
                if parsed.en_name.is_none() {
                    parsed.en_name = Some(cleaned.to_string());
                }
                push_alias(&mut parsed.aliases, &mut seen_aliases, cleaned);
            }
            "日文名" | "原名" | "假名" => {
                push_alias(&mut parsed.aliases, &mut seen_aliases, cleaned);
            }
            "官方网站" | "官网" | "Website" | "website" => {
                if parsed.official_website.is_none()
                    && (cleaned.starts_with("http://") || cleaned.starts_with("https://"))
                {
                    parsed.official_website = Some(cleaned.to_string());
                }
            }
            "片长" => {
                if parsed.duration.is_none() {
                    parsed.duration = Some(cleaned.to_string());
                }
            }
            "话数" | "总话数" => {
                if parsed.total_episodes.is_none() {
                    parsed.total_episodes = parse_leading_int(cleaned);
                }
            }
            "原作" => {
                if parsed.original_source.is_none() {
                    parsed.original_source = Some(cleaned.to_string());
                }
            }
            "放送开始" | "上映年度" | "发售日期" | "开始" if parsed.air_date.is_none() =>
            {
                parsed.air_date = normalize_bangumi_date(cleaned);
            }
            "放送星期" | "播放星期" if parsed.broadcast_weekday.is_none() => {
                parsed.broadcast_weekday = parse_broadcast_weekday(cleaned);
            }
            "放送时间" | "播放时间" if parsed.broadcast_time.is_none() => {
                parsed.broadcast_time = parse_broadcast_time(cleaned);
            }
            "电视台" | "播放电视台" if parsed.tv_station.is_none() => {
                parsed.tv_station = Some(cleaned.to_string());
            }
            "制片国家/地区" | "国家/地区" | "地区" if parsed.origin_country_hint.is_none() =>
            {
                parsed.origin_country_hint = Some(cleaned.to_string());
            }
            _ => {}
        }
    }

    parsed
}

fn split_kv(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(['=', '：'])?;
    let sep_len = s[idx..].chars().next()?.len_utf8();
    Some((&s[..idx], &s[idx + sep_len..]))
}

fn extract_block_value(line: &str) -> Option<String> {
    let trimmed = line.trim().strip_prefix('[')?.strip_suffix(']')?;
    let val = trimmed.split('|').next_back()?.trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn push_alias(aliases: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    let cleaned = raw
        .replace(['{', '}', '[', ']'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.is_empty() || cleaned.chars().count() > 160 {
        return;
    }
    let key = cleaned.to_lowercase();
    if seen.insert(key) {
        aliases.push(cleaned);
    }
}

fn parse_leading_int(s: &str) -> Option<i64> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<i64>().ok().filter(|&n| n > 0)
    }
}

pub fn normalize_bangumi_date(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Match YYYY-MM-DD or YYYY/MM/DD or YYYY年MM月DD日
    let normalized = s.replace(['年', '月', '/'], "-").replace('日', "");
    let parts: Vec<&str> = normalized.split('-').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [y, m, d, ..] if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) => {
            let mm: u32 = m.parse().ok()?;
            let dd: u32 = d.parse().ok()?;
            if (1..=12).contains(&mm) && (1..=31).contains(&dd) {
                return Some(format!("{y}-{mm:02}-{dd:02}"));
            }
            None
        }
        [y, m] if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) => {
            let mm: u32 = m.parse().ok()?;
            if (1..=12).contains(&mm) {
                return Some(format!("{y}-{mm:02}"));
            }
            None
        }
        [y] if y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) => Some((*y).to_string()),
        _ => None,
    }
}

pub fn parse_broadcast_weekday(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if s.contains("星期一")
        || s.contains("周一")
        || s.contains("礼拜一")
        || s.contains("月曜")
        || s == "月"
        || lower.starts_with("mon")
    {
        Some(1)
    } else if s.contains("星期二")
        || s.contains("周二")
        || s.contains("礼拜二")
        || s.contains("火曜")
        || s == "火"
        || lower.starts_with("tue")
    {
        Some(2)
    } else if s.contains("星期三")
        || s.contains("周三")
        || s.contains("礼拜三")
        || s.contains("水曜")
        || s == "水"
        || lower.starts_with("wed")
    {
        Some(3)
    } else if s.contains("星期四")
        || s.contains("周四")
        || s.contains("礼拜四")
        || s.contains("木曜")
        || s == "木"
        || lower.starts_with("thu")
    {
        Some(4)
    } else if s.contains("星期五")
        || s.contains("周五")
        || s.contains("礼拜五")
        || s.contains("金曜")
        || s == "金"
        || lower.starts_with("fri")
    {
        Some(5)
    } else if s.contains("星期六")
        || s.contains("周六")
        || s.contains("礼拜六")
        || s.contains("土曜")
        || s == "土"
        || lower.starts_with("sat")
    {
        Some(6)
    } else if s.contains("星期日")
        || s.contains("星期天")
        || s.contains("周日")
        || s.contains("周天")
        || s.contains("礼拜日")
        || s.contains("礼拜天")
        || s.contains("日曜")
        || s == "日"
        || lower.starts_with("sun")
    {
        Some(7)
    } else {
        None
    }
}

pub fn parse_broadcast_time(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let normalized = s.replace(['：', '点', '时'], ":");
    let bytes = normalized.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b':' && i >= 1 && i + 1 < bytes.len() {
            let before = &normalized[..i];
            let h_start = before.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            let h_str = &before[h_start..];
            let after = &normalized[i + 1..];
            let m_len = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
            let m_str = &after[..m_len];
            if !h_str.is_empty() && h_str.len() <= 2 && m_str.len() == 2 {
                if let (Ok(h), Ok(m)) = (h_str.parse::<u32>(), m_str.parse::<u32>()) {
                    if h <= 29 && m <= 59 {
                        return Some(format!("{h:02}:{m:02}"));
                    }
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_broadcast_fields_from_infobox() {
        let raw = r#"{{Infobox animanga/TVAnime
|放送开始= 2026年6月21日
|放送星期= 星期日
|放送时间= 23:30（JST）
|电视台= TOKYO MX
|制片国家/地区= 日本
}}"#;
        let parsed = parse_infobox(raw);
        assert_eq!(parsed.air_date.as_deref(), Some("2026-06-21"));
        assert_eq!(parsed.broadcast_weekday, Some(7));
        assert_eq!(parsed.broadcast_time.as_deref(), Some("23:30"));
        assert_eq!(parsed.tv_station.as_deref(), Some("TOKYO MX"));
        assert_eq!(parsed.origin_country_hint.as_deref(), Some("日本"));
        assert_eq!(
            parse_broadcast_time("毎週日曜朝9:00").as_deref(),
            Some("09:00")
        );
        assert_eq!(
            parse_broadcast_time("早上9：30分").as_deref(),
            Some("09:30")
        );
        assert_eq!(
            parse_broadcast_time("深夜25点05分").as_deref(),
            Some("25:05")
        );
        assert_eq!(parse_broadcast_time("朝:分"), None);
        assert_eq!(
            normalize_bangumi_date("2021年4月7日").as_deref(),
            Some("2021-04-07")
        );
        assert_eq!(
            normalize_bangumi_date("2021年4月").as_deref(),
            Some("2021-04")
        );
        assert_eq!(normalize_bangumi_date("2021-4").as_deref(), Some("2021-04"));
        assert_eq!(normalize_bangumi_date("2027年").as_deref(), Some("2027"));
        assert_eq!(normalize_bangumi_date("2027").as_deref(), Some("2027"));
    }

    #[test]
    fn parses_multiline_infobox() {
        let raw = r#"{{Infobox animanga/TVAnime
|中文名= 咒术回战 第二季
|话数= 23
|放送开始= 2023年7月6日
|英文名= Jujutsu Kaisen Season 2
|官方网站= https://jujutsukaisen.jp/
|别名={
[JJK S2]
[英文|Jujutsu Kaisen: Hidden Inventory / Premature Death]
}
|片长= 24分钟
|原作= 芥見下々
}}"#;
        let parsed = parse_infobox(raw);
        assert_eq!(parsed.zh_name.as_deref(), Some("咒术回战 第二季"));
        assert_eq!(parsed.en_name.as_deref(), Some("Jujutsu Kaisen Season 2"));
        assert_eq!(parsed.total_episodes, Some(23));
        assert_eq!(parsed.air_date.as_deref(), Some("2023-07-06"));
        assert_eq!(
            parsed.official_website.as_deref(),
            Some("https://jujutsukaisen.jp/")
        );
        assert_eq!(parsed.duration.as_deref(), Some("24分钟"));
        assert_eq!(parsed.original_source.as_deref(), Some("芥見下々"));
        assert!(parsed.aliases.contains(&"JJK S2".to_string()));
        assert!(parsed
            .aliases
            .contains(&"Jujutsu Kaisen: Hidden Inventory / Premature Death".to_string()));
    }
}
