pub mod archive;
pub mod mirrored_registry;
pub mod postgres_registry;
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

/// Returns true if `input` contains at least one ASCII letter and all non-whitespace/non-punct
/// characters are Latin letters (ASCII or common macrons/circumflexes used in Romaji).
pub fn is_latin_text(input: &str) -> bool {
    let mut has_letter = false;
    for c in input.chars() {
        if c.is_whitespace() || is_strip_punct(c) {
            continue;
        }
        if c.is_ascii_alphabetic()
            || matches!(
                c,
                'ā' | 'Ā'
                    | 'ī'
                    | 'Ī'
                    | 'ū'
                    | 'Ū'
                    | 'ē'
                    | 'Ē'
                    | 'ō'
                    | 'Ō'
                    | 'â'
                    | 'Â'
                    | 'î'
                    | 'Î'
                    | 'û'
                    | 'Û'
                    | 'ê'
                    | 'Ê'
                    | 'ô'
                    | 'Ô'
            )
        {
            has_letter = true;
        } else {
            return false;
        }
    }
    has_letter
}

/// Fold common Japanese Romaji long-vowel representations (`ou`, `oo`, `oh`, `uu`, macrons)
/// into simplified short vowels so queries like `Honoka Kato` match `Katou Honoka`.
pub fn fold_romaji_long_vowels(norm: &str) -> String {
    let mapped: String = norm
        .chars()
        .map(|c| match c {
            'ō' | 'ô' => 'o',
            'ū' | 'û' => 'u',
            'ā' | 'â' => 'a',
            'ē' | 'ê' => 'e',
            'ī' | 'î' => 'i',
            other => other,
        })
        .collect();
    if !mapped.is_ascii() {
        return mapped;
    }
    let bytes = mapped.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() {
            match (bytes[i], bytes[i + 1]) {
                (b'o', b'u') | (b'o', b'o') | (b'o', b'h') => {
                    out.push('o');
                    i += 2;
                    continue;
                }
                (b'u', b'u') => {
                    out.push('u');
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

/// Compute the exclusive Unicode lexicographical upper bound for a B-tree prefix range scan
/// (`WHERE norm_text > ?1 AND norm_text < ?2`), avoiding SQLite `LIKE` full-table scans.
pub fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut next = last as u32 + 1;
        if (0xD800..=0xDFFF).contains(&next) {
            next = 0xE000;
        }
        if let Some(c) = char::from_u32(next) {
            chars.push(c);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// Generate bounded, deduplicated normalized variants for 2-word Western-order Romaji
/// person/character queries (`First Last` ↔ `Last First`, plus long-vowel folding & expansion).
pub fn romaji_name_query_variants(raw_query: &str) -> Vec<(String, f64)> {
    let tokens: Vec<String> = raw_query
        .split(|c: char| c.is_whitespace() || is_strip_punct(c))
        .filter(|t| !t.is_empty())
        .map(normalize_search_text)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.len() != 2 || !tokens.iter().all(|t| is_latin_text(t)) {
        return Vec::new();
    }
    let primary = normalize_search_text(raw_query);
    let (a, b) = (&tokens[0], &tokens[1]);
    let mut variants: Vec<(String, f64)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(primary);

    let mut push = |cand: String, weight: f64| {
        if !cand.is_empty() && variants.len() < 8 && seen.insert(cand.clone()) {
            variants.push((cand, weight));
        }
    };

    // 1. Reversed family-name-first order (`Mai Sakurajima` -> `sakurajimamai`)
    push(format!("{b}{a}"), 0.98);

    // 2. Long-vowel folded original & reversed (`Honoka Kato` / `Katou Honoka` -> `katohonoka`)
    let fa = fold_romaji_long_vowels(a);
    let fb = fold_romaji_long_vowels(b);
    push(format!("{fa}{fb}"), 0.95);
    push(format!("{fb}{fa}"), 0.95);

    // 3. Trailing-o/u long-vowel expansion (`Honoka Kato` -> `katouhonoka`, `Yu Ito` -> `itouyuu`)
    let expand = |tok: &str| -> Vec<String> {
        let mut out = vec![tok.to_string()];
        if tok.ends_with('o') || tok.ends_with('u') {
            out.push(format!("{tok}u"));
        }
        out
    };
    let ea = expand(&fa);
    let eb = expand(&fb);
    for xb in &eb {
        for xa in &ea {
            push(format!("{xb}{xa}"), 0.94);
        }
    }
    for xa in &ea {
        for xb in &eb {
            push(format!("{xa}{xb}"), 0.93);
        }
    }

    variants
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_prefix_upper_bound_and_romaji_variants() {
        assert_eq!(prefix_upper_bound("abc"), Some("abd".to_string()));
        let cjk_upper = prefix_upper_bound("咒术").unwrap();
        assert!("咒术回战" < cjk_upper.as_str());
        assert!("咒术" < cjk_upper.as_str());
        assert_eq!(prefix_upper_bound(""), None);

        assert_eq!(fold_romaji_long_vowels("katouhonoka"), "katohonoka");
        assert_eq!(fold_romaji_long_vowels("saitō"), "saito");
        assert_eq!(fold_romaji_long_vowels("yuu"), "yu");

        let v_mai: Vec<String> = romaji_name_query_variants("Mai Sakurajima")
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(v_mai.contains(&"sakurajimamai".to_string()));

        let v_sakuta: Vec<String> = romaji_name_query_variants("Sakuta Azusagawa")
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(v_sakuta.contains(&"azusagawasakuta".to_string()));

        let v_honoka: Vec<String> = romaji_name_query_variants("Honoka Kato")
            .into_iter()
            .map(|(s, _)| s)
            .collect();
        assert!(v_honoka.contains(&"katohonoka".to_string()));
        assert!(v_honoka.contains(&"katouhonoka".to_string()));

        // CJK names should not generate Romaji reversal variants
        assert!(romaji_name_query_variants("御坂 美琴").is_empty());
    }
}
