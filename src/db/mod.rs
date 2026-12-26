pub mod archive;
pub mod registry;

use unicode_normalization::UnicodeNormalization;

/// Normalize search text for both exact `name_lookup` B-tree queries and FTS5 trigram indexing.
pub fn normalize_search_text(input: &str) -> String {
    input
        .nfkc()
        .flat_map(|c| c.to_lowercase())
        .filter(|c| !c.is_whitespace() && !is_strip_punct(*c))
        .collect()
}

fn is_strip_punct(c: char) -> bool {
    matches!(
        c,
        '-' | '_'
            | ':'
            | '：'
            | ';'
            | '；'
            | ','
            | '，'
            | '.'
            | '。'
            | '!'
            | '！'
            | '?'
            | '？'
            | '/'
            | '\\'
            | '|'
            | '·'
            | '・'
            | '('
            | ')'
            | '（'
            | '）'
            | '['
            | ']'
            | '【'
            | '】'
            | '{'
            | '}'
            | '"'
            | '\''
            | '「'
            | '」'
            | '『'
            | '』'
            | '~'
            | '～'
            | '—'
            | '–'
    )
}

pub fn parse_duration_to_seconds(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let parts: Vec<i64> = s
            .split(':')
            .filter_map(|p| p.trim().parse::<i64>().ok())
            .collect();
        return match parts.as_slice() {
            [h, m, sec] => Some(h * 3600 + m * 60 + sec),
            [m, sec] => Some(m * 60 + sec),
            _ => None,
        };
    }
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let num = digits.parse::<i64>().ok()?;
    if s.contains("小时") || s.contains('h') || s.contains('H') {
        Some(num * 3600)
    } else if s.contains("秒") || s.contains('s') || s.contains('S') {
        Some(num)
    } else if num > 0 {
        // Default Bangumi numeric durations like "24" or "24分钟" mean minutes.
        Some(num * 60)
    } else {
        None
    }
}
