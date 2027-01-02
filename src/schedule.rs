use std::collections::HashSet;

use chrono::{Datelike, Duration, NaiveDate, Utc};

use crate::models::{AnimeScheduleRequest, BroadcastInfo, Episode, TagCount};

pub const DEFAULT_SEASON_CUTOFF_DAY: u32 = 10;
pub const END_SEASON_GRACE_DAYS: i64 = 21;
pub const MAX_AIRING_SEASONS_BEFORE_TRUNCATE: usize = 8;
pub const TRUNCATED_AIRING_SEASONS_KEEP: usize = 4;
pub const ONGOING_LONG_RUNNER_GRACE_DAYS: i64 = 90;
pub const ONGOING_FINITE_LONG_GRACE_DAYS: i64 = 30;
pub const LONG_RUNNER_EST_DAYS_PER_EP: i64 = 8;

#[derive(Debug, Clone)]
pub struct BroadcastComputeInput<'a> {
    pub name: &'a str,
    pub name_cn: Option<&'a str>,
    pub tags: &'a [TagCount],
    pub air_date: Option<&'a str>,
    pub max_episode_air_date: Option<&'a str>,
    pub total_episodes: Option<i64>,
    pub broadcast_weekday_hint: Option<u8>,
    pub broadcast_time_hint: Option<&'a str>,
    pub tv_station_hint: Option<&'a str>,
    pub country_hint: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct NormalizedScheduleQuery {
    pub years: HashSet<i32>,
    pub seasons: Vec<String>,
    pub season_set: HashSet<String>,
    pub premiere_months: HashSet<String>,
    pub season_mode: String, // "AIRING" | "DEBUT"
    pub include_long_running: bool,
    pub formats: HashSet<String>,          // empty = ALL
    pub origin_countries: HashSet<String>, // empty = ALL
    pub weekdays: HashSet<u8>,             // empty = ALL
    pub include_nsfw: bool,
    pub group_by: String, // "NONE" | "WEEKDAY" | "SEASON"
    pub sort_by: String,  // "AIR_DATE_ASC" | "AIR_DATE_DESC" | "SCORE_DESC" | "RANK_ASC"
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone)]
pub struct ScheduleMatchMeta {
    pub is_continuing: bool,
    pub matched_seasons: Vec<String>,
}

pub fn clamp_cutoff_day(day: u32) -> u32 {
    day.clamp(1, 25)
}

pub fn parse_ymd(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if let Some(prefix) = trimmed.get(..10) {
        if let Ok(d) = NaiveDate::parse_from_str(prefix, "%Y-%m-%d") {
            return Some(d);
        }
    }
    None
}

/// Map a calendar date to its Japanese anime cour season (`YYYY-01|04|07|10`)
/// using the configurable early-premiere cutoff day (default `10`):
/// - `12/cutoff ..= 03/(cutoff-1)` -> `01` (Dec dates roll into `year + 1`)
/// - `03/cutoff ..= 06/(cutoff-1)` -> `04`
/// - `06/cutoff ..= 09/(cutoff-1)` -> `07`
/// - `09/cutoff ..= 12/(cutoff-1)` -> `10`
pub fn season_for_date(date: NaiveDate, cutoff_day: u32) -> String {
    let cutoff = clamp_cutoff_day(cutoff_day);
    let y = date.year();
    let m = date.month();
    let d = date.day();

    let (sy, sm) = match m {
        12 if d >= cutoff => (y + 1, 1),
        12 => (y, 10),
        1 | 2 => (y, 1),
        3 if d >= cutoff => (y, 4),
        3 => (y, 1),
        4 | 5 => (y, 4),
        6 if d >= cutoff => (y, 7),
        6 => (y, 4),
        7 | 8 => (y, 7),
        9 if d >= cutoff => (y, 10),
        9 => (y, 7),
        10 | 11 => (y, 10),
        _ => (y, 1),
    };
    format!("{sy:04}-{sm:02}")
}

/// Map a show's finale date to its final broadcast cour using pure calendar quarters
/// with a grace window (`END_SEASON_GRACE_DAYS`, default 21 days).
///
/// Unlike `season_for_date`, this must NOT apply the early-premiere cutoff shift:
/// normal single-cour shows ending in late Mar/Jun/Sep/Dec—or spilling up to ~3 weeks
/// into the next month due to late premieres or broadcast delays—belong to their debut cour.
pub fn end_season_for_date(date: NaiveDate) -> String {
    let adjusted = date - Duration::days(END_SEASON_GRACE_DAYS);
    let y = adjusted.year();
    let m = match adjusted.month() {
        1..=3 => 1,
        4..=6 => 4,
        7..=9 => 7,
        _ => 10,
    };
    format!("{y:04}-{m:02}")
}

pub fn current_season(cutoff_day: u32) -> String {
    season_for_date(Utc::now().date_naive(), cutoff_day)
}

pub fn parse_season(season: &str) -> Option<(i32, u32)> {
    let s = season.trim();
    let (y_str, m_str) = s.split_once('-')?;
    let y: i32 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    if matches!(m, 1 | 4 | 7 | 10) {
        Some((y, m))
    } else {
        None
    }
}

pub fn season_ord(season: &str) -> Option<i32> {
    let (y, m) = parse_season(season)?;
    let q = match m {
        1 => 0,
        4 => 1,
        7 => 2,
        10 => 3,
        _ => return None,
    };
    Some(y * 4 + q)
}

pub fn season_from_ord(ord: i32) -> String {
    let y = ord.div_euclid(4);
    let q = ord.rem_euclid(4);
    let m = match q {
        0 => 1,
        1 => 4,
        2 => 7,
        _ => 10,
    };
    format!("{y:04}-{m:02}")
}

pub fn next_season(season: &str) -> Option<String> {
    Some(season_from_ord(season_ord(season)? + 1))
}

/// Returns `(seasons_vec, truncated, total_cour_count)`.
pub fn enumerate_seasons(start: &str, end: &str, max_items: usize) -> (Vec<String>, bool, usize) {
    let (Some(s_ord), Some(e_ord)) = (season_ord(start), season_ord(end)) else {
        return (vec![start.to_string()], false, 1);
    };
    if e_ord < s_ord {
        return (vec![start.to_string()], false, 1);
    }
    let total = (e_ord - s_ord + 1) as usize;
    if total > max_items {
        let kept = (0..TRUNCATED_AIRING_SEASONS_KEEP.min(total))
            .map(|i| season_from_ord(s_ord + i as i32))
            .collect();
        (kept, true, total)
    } else {
        let all = (s_ord..=e_ord).map(season_from_ord).collect();
        (all, false, total)
    }
}

/// Compute the approximate UTC/JST calendar date window covering `[start_season, end_season]`
/// for Bangumi `/v0/search/subjects` live overlay syncing.
pub fn date_window_for_seasons(
    start_season: &str,
    end_season: &str,
    cutoff_day: u32,
) -> (String, String) {
    let cutoff = clamp_cutoff_day(cutoff_day);
    let start = if let Some((y, m)) = parse_season(start_season) {
        let (sy, sm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
        NaiveDate::from_ymd_opt(sy, sm, cutoff).unwrap_or_else(|| Utc::now().date_naive())
    } else {
        Utc::now().date_naive() - Duration::days(30)
    };
    let end = if let Some((y, m)) = parse_season(end_season) {
        let (ey, em) = if m == 10 { (y, 12) } else { (y, m + 2) };
        NaiveDate::from_ymd_opt(ey, em, cutoff.saturating_sub(1).max(1))
            .unwrap_or_else(|| Utc::now().date_naive() + Duration::days(150))
    } else {
        Utc::now().date_naive() + Duration::days(150)
    };
    (
        start.format("%Y-%m-%d").to_string(),
        end.format("%Y-%m-%d").to_string(),
    )
}

fn contains_kana(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{31F0}'..='\u{31FF}')
    })
}

fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{4E00}'..='\u{9FFF}'))
}

/// High-frequency PRC-only Simplified Chinese characters absent from Japanese JIS X 0208 Kanji
/// (verified for zero false positives across all Japanese anime titles in Bangumi Archive).
fn contains_simplified_chinese_only(text: &str) -> bool {
    const PRC_ONLY: &str = "与风围记战专长东车门书华发时说这为个们红蓝绿龙凤剑灵圣诡药网剧场视盘监确码礼祸离种积称稳穷竞笔笼签紧约级纯纳纵纸纹线练组细织终结绕给绝统继维综缓编缘缩罚罢义习职联聪肃肠肤肿胆胜脉脏脑脚脱脸腾舰艺节范苍苹茧荐荣荧莱莲获营萧萨虑虽虾蚁蚕蛊蛮蜕蝇蝉蜡补衬裤览觉计订认讨让训议讯讲许论讼讽设访诀评识诈诉诊词试诗诚话诞询详语误诱请诸诺课谁调谅谈谊谋谍谎谐谓谜谢谨谬谱谴贝贞负贡财责贤败账货质贩贪贫购贯贱贴贵贷贸费贺贼贾资赋赌赎赏赐赔赖赛赠赢赵赶趋跃践踪躯轨轩轮软轰轻载轿较辅辆辈辉辑输辽迁迈违迹逊递逻遗遥邓邮邻郑酿释针钉钓钙钝钞钠钢钥钦钧钩钮钳钻铃铅铜铝铭铲铸铺链销锁锅锋错锦锡锤锭键锯锻镀镇镖闪闭闯闰闲闷闸闹闺闻阀阁阅阎阐阔队阵阶际陈险随隐隶难韦韧韩韵页顶顷项顺须顽顾顿颁颂预颅领颇颈颊颗题额颜愿颠类颤飒飓飘飙饥饭饮饰饱饲饵饶饺饼饿馆馈馋馒驭驯驰驱驳驴驶驹驻驼驾骂骄骆骇验骏骑骗骚骤鲤鲨鲸鸠鸡鸣鸥鸦鸭鸯鸳鸵鸽鸿鹅鹊鹏鹤鹰齿龚罗叶苏齐兰简权丰养头进远还连选适达运过热灭灯炼狮猎猪兽现环疯盖传纪录异无众飞马鸟鱼爱梦欢对开见钱银钟镜问间阳阴陆";
    text.chars().any(|c| PRC_ONLY.contains(c))
}

/// Detects Chinese-original titles (e.g. `永生 第六季`, `雪王来了！`, `喜羊羊与灰太狼之风卷围城`)
/// when Bangumi `/calendar` or archive lacks explicit country tags.
pub fn looks_like_chinese_original_title(name: &str, name_cn: Option<&str>) -> bool {
    let orig = name.trim();
    if orig.is_empty() || contains_kana(orig) || !contains_cjk(orig) {
        return false;
    }
    if contains_simplified_chinese_only(orig) {
        return true;
    }
    if (orig.contains('第') && (orig.contains('季') || orig.contains('部')))
        || orig.contains("剧场版")
        || orig.contains("特别篇")
        || orig.contains("番外篇")
        || orig.contains("学前篇")
        || orig.contains("喜羊羊")
        || orig.contains("灰太狼")
        || orig.contains("熊出没")
        || orig.contains('了')
        || orig.contains('的')
    {
        return true;
    }
    if let Some(cn) = name_cn.map(str::trim).filter(|s| !s.is_empty()) {
        if orig == cn {
            return true;
        }
    }
    false
}

fn has_tag(tags: &[TagCount], needle: &str) -> bool {
    tags.iter().any(|t| {
        let name = t.name.trim();
        name.eq_ignore_ascii_case(needle) || name.contains(needle)
    })
}

pub fn infer_origin_country(
    name: &str,
    name_cn: Option<&str>,
    tags: &[TagCount],
    country_hint: Option<&str>,
    tv_station: Option<&str>,
    has_jp_weekday: bool,
) -> String {
    if let Some(hint) = country_hint {
        let h = hint.to_ascii_lowercase();
        if h.contains("日本") || h.contains("japan") || h == "jp" {
            return "JP".to_string();
        }
        if h.contains("中国")
            || h.contains("国产")
            || h.contains("大陆")
            || h.contains("台湾")
            || h.contains("香港")
            || h.contains("china")
            || h == "cn"
        {
            return "CN".to_string();
        }
        if h.contains("美国")
            || h.contains("欧美")
            || h.contains("usa")
            || h.contains("united states")
            || h == "us"
        {
            return "US".to_string();
        }
        if h.contains("韩国") || h.contains("korea") || h == "kr" {
            return "KR".to_string();
        }
    }

    // Explicit non-JP tags take priority to prevent CN/US/KR shows with Japanese dubs slipping in.
    for cn_tag in [
        "国产",
        "国创",
        "国漫",
        "中国动画",
        "国产动画",
        "中国大陆",
        "中国",
        "玄幻",
        "修仙",
        "网文改",
        "腾讯视频",
        "优酷",
        "爱奇艺",
    ] {
        if has_tag(tags, cn_tag) {
            return "CN".to_string();
        }
    }
    if has_tag(tags, "韩国动画") || has_tag(tags, "韩漫") {
        return "KR".to_string();
    }
    for us_tag in ["美国", "欧美", "美漫"] {
        if has_tag(tags, us_tag) {
            return "US".to_string();
        }
    }

    // Strong JP signals (note: "TV" tag and Bangumi /calendar weekday apply to CN donghua too,
    // so do NOT treat them as JP before checking Chinese-original titles!).
    let jp_tag = has_tag(tags, "日本动画") || has_tag(tags, "日本");
    let jp_station = tv_station
        .map(|s| {
            let u = s.to_ascii_uppercase();
            [
                "TOKYO MX",
                "BS11",
                "MBS",
                "TBS",
                "NHK",
                "CX",
                "AT-X",
                "TV TOKYO",
                "テレビ",
            ]
            .iter()
            .any(|k| u.contains(k) || s.contains(k))
        })
        .unwrap_or(false);
    let kana_in_title = contains_kana(name);

    if kana_in_title || jp_station || jp_tag {
        return "JP".to_string();
    }
    if looks_like_chinese_original_title(name, name_cn) {
        return "CN".to_string();
    }
    if has_jp_weekday {
        return "JP".to_string();
    }
    "UNKNOWN".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartialDate {
    Full(NaiveDate),
    YearMonth(i32, u32),
    Year(i32),
}

pub fn parse_partial_date(raw: &str) -> Option<PartialDate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(d) = parse_ymd(trimmed) {
        return Some(PartialDate::Full(d));
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    match parts.as_slice() {
        [y, m] if y.len() == 4 => {
            let yr: i32 = y.parse().ok()?;
            let mo: u32 = m.parse().ok()?;
            if (1..=12).contains(&mo) {
                return Some(PartialDate::YearMonth(yr, mo));
            }
            None
        }
        [y] if y.len() == 4 => {
            let yr: i32 = y.parse().ok()?;
            Some(PartialDate::Year(yr))
        }
        _ => None,
    }
}

pub fn is_single_release_format(format: &str) -> bool {
    matches!(
        format.trim().to_ascii_uppercase().as_str(),
        "MOVIE" | "OVA" | "MUSIC_VIDEO"
    )
}

pub fn is_serial_broadcast_format(format: &str) -> bool {
    matches!(format.trim().to_ascii_uppercase().as_str(), "TV" | "WEB")
}

/// Returns true for unscheduled year-only TBA announcements (either `"YYYY"` or legacy
/// `"YYYY-01-01"` placeholders with 0 episodes and no broadcast time for `year >= today.year()`).
/// Used to keep unscheduled TBA announcements from polluting seasonal cour schedules.
pub fn is_legacy_year_only_tba(
    air_date: Option<&str>,
    total_episodes: Option<i64>,
    broadcast_time: Option<&str>,
    today: NaiveDate,
) -> bool {
    let Some(raw) = air_date.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if total_episodes.filter(|&n| n > 0).is_some() || broadcast_time.is_some() {
        return false;
    }
    match parse_partial_date(raw) {
        Some(PartialDate::Year(y)) => y >= today.year(),
        Some(PartialDate::Full(d)) => d.month() == 1 && d.day() == 1 && d.year() >= today.year(),
        _ => false,
    }
}

/// Dynamically determine whether a subject is a currently active long-running ongoing series
/// relative to `today` (never blindly trusting stale snapshot `anime_schedule_meta.is_ongoing`).
/// See ADR 0012 for heuristic rationale and known edge cases (e.g. >90-day hiatuses).
pub fn compute_dynamic_is_ongoing(
    format: &str,
    air_date: Option<&str>,
    end_date: Option<&str>,
    total_episodes: Option<i64>,
    main_episode_count: Option<i64>,
    max_main_episode_date: Option<NaiveDate>,
    today: NaiveDate,
) -> bool {
    // 1. Only TV / WEB serials can be ongoing long-runners (excludes MOVIE, OVA, OTHER, etc.).
    if !is_serial_broadcast_format(format) {
        return false;
    }

    // 2. Must have already premiered (not upcoming).
    let parsed_start = air_date.and_then(parse_partial_date);
    match parsed_start {
        Some(PartialDate::Full(sd)) if sd > today => return false,
        Some(PartialDate::YearMonth(y, m)) if (y, m) > (today.year(), today.month()) => {
            return false
        }
        Some(PartialDate::Year(y)) if y >= today.year() => return false,
        None if max_main_episode_date.is_none() => return false,
        _ => {}
    }

    let parsed_end = end_date.and_then(parse_ymd);
    let latest_signal = match (parsed_end, max_main_episode_date) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let known_eps = total_episodes
        .filter(|&n| n > 0)
        .or_else(|| main_episode_count.filter(|&n| n > 0));

    // Normal 1..4 cour seasonal series (<60 eps) are never flagged `is_ongoing`;
    // their daily UPCOMING/AIRING/FINISHED lifecycle is governed directly by `air_status`.
    if let Some(eps) = known_eps {
        if eps < 60 {
            return false;
        }
        let grace = if eps >= 100 {
            ONGOING_LONG_RUNNER_GRACE_DAYS
        } else {
            ONGOING_FINITE_LONG_GRACE_DAYS
        };
        if let Some(sig) = latest_signal {
            return sig >= today - Duration::days(grace);
        }
        if let Some(PartialDate::Full(sd)) = parsed_start {
            let est_end = sd + Duration::days((eps - 1) * LONG_RUNNER_EST_DAYS_PER_EP);
            return est_end >= today - Duration::days(grace);
        }
        return false;
    }

    // Unbounded long-runner (total_episodes == None): require BOTH a recent/future episode signal
    // AND at least 1 year of run history so newly debuted single-cour shows with missing `eps`
    // (e.g. Monogatari 2026-12-31) are never falsely flagged as long-running `is_ongoing`.
    if let Some(sig) = latest_signal {
        let old_enough = match parsed_start {
            Some(PartialDate::Full(sd)) => (today - sd).num_days() >= 365,
            Some(PartialDate::YearMonth(y, m)) => {
                (today.year() - y) * 12 + (today.month() as i32 - m as i32) >= 12
            }
            Some(PartialDate::Year(y)) => today.year() - y >= 1,
            None => false,
        };
        return old_enough && sig >= today - Duration::days(ONGOING_LONG_RUNNER_GRACE_DAYS);
    }
    false
}

fn season_for_year_month(year: i32, month: u32) -> String {
    let sm = match month {
        1..=3 => 1,
        4..=6 => 4,
        7..=9 => 7,
        _ => 10,
    };
    format!("{year:04}-{sm:02}")
}

/// Authoritative airing status (`UPCOMING` | `AIRING` | `FINISHED`) evaluated against `today`.
#[allow(clippy::too_many_arguments)]
pub fn compute_air_status(
    air_date: Option<&str>,
    end_date: Option<&str>,
    is_ongoing: bool,
    format: &str,
    broadcast_time: Option<&str>,
    total_episodes: Option<i64>,
    main_episode_count: Option<i64>,
    aired_episode_count: Option<i64>,
    max_main_episode_date: Option<NaiveDate>,
    today: NaiveDate,
) -> &'static str {
    let parsed_start = air_date.and_then(parse_partial_date);
    let total_eps = total_episodes.filter(|&n| n > 0).unwrap_or(0);
    let main_cnt = main_episode_count.filter(|&n| n > 0).unwrap_or(0);
    let aired_cnt = aired_episode_count.unwrap_or(0);

    // 1. Explicit future premiere date -> UPCOMING
    match parsed_start {
        Some(PartialDate::Full(sd)) => {
            if sd > today {
                return "UPCOMING";
            }
            // Legacy archive snapshots normalized year-only TBA dates to YYYY-01-01.
            if sd.month() == 1
                && sd.day() == 1
                && sd.year() >= today.year()
                && total_eps == 0
                && aired_cnt == 0
                && broadcast_time.is_none()
                && max_main_episode_date.is_none()
            {
                return "UPCOMING";
            }
        }
        Some(PartialDate::YearMonth(y, m)) => {
            if (y, m) > (today.year(), today.month()) {
                return "UPCOMING";
            }
        }
        Some(PartialDate::Year(y)) => {
            if y > today.year() || (y == today.year() && total_eps == 0 && aired_cnt == 0) {
                return "UPCOMING";
            }
        }
        None => {
            if aired_cnt == 0 {
                return "UPCOMING";
            }
        }
    }

    // 2. Single-release formats (MOVIE / OVA) that have reached their release date are FINISHED.
    if is_single_release_format(format) {
        if let Some(max_ep) = max_main_episode_date {
            if max_ep > today {
                return "AIRING";
            }
        }
        return "FINISHED";
    }

    // 3. Genuine long-running ongoing series (e.g. One Piece, Conan) -> AIRING.
    if is_ongoing {
        return "AIRING";
    }

    // 4. If an explicit MAIN episode airs in the future (e.g. delayed finale), still AIRING.
    if let Some(max_ep) = max_main_episode_date {
        if max_ep > today {
            return "AIRING";
        }
    }

    // 5. Known end_date (from archive or episodes): strictly past end_date => FINISHED.
    //    This prevents Bangumi SP-inflated total_episodes (e.g. 11 MAIN + 1 OVA = 12) from
    //    falsely marking finished historical anime as AIRING.
    let parsed_end = end_date.and_then(parse_ymd);
    let effective_end = match (parsed_end, max_main_episode_date) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(ed) = effective_end {
        if ed < today {
            return "FINISHED";
        }
        // Ending today or in the future: FINISHED only if all expected episodes have already aired.
        let target = if total_eps > 0 { total_eps } else { main_cnt };
        if target > 0 && aired_cnt >= target {
            return "FINISHED";
        }
        return "AIRING";
    }

    // 6. No end_date available: rely on episode completion or age heuristic.
    let target = if main_cnt > 0 { main_cnt } else { total_eps };
    if target > 0 && aired_cnt >= target {
        return "FINISHED";
    }
    if let Some(PartialDate::Full(sd)) = parsed_start {
        if (today - sd).num_days() > 180 {
            return "FINISHED";
        }
    } else if let Some(PartialDate::YearMonth(y, m)) = parsed_start {
        if (today.year() - y) * 12 + (today.month() as i32 - m as i32) > 6 {
            return "FINISHED";
        }
    } else if let Some(PartialDate::Year(y)) = parsed_start {
        if y < today.year() {
            return "FINISHED";
        }
    }
    "AIRING"
}

/// Compute authoritative `(main_episode_count, aired_episode_count)` and reconcile
/// `broadcast.air_status` (and legacy MOVIE/OVA `is_ongoing`) at serve time.
pub fn reconcile_broadcast_and_episodes(
    broadcast: Option<&mut BroadcastInfo>,
    format: &str,
    air_date: Option<&str>,
    total_episodes: Option<i64>,
    episodes: Option<&[Episode]>,
    today: NaiveDate,
) -> (Option<i64>, Option<i64>) {
    let mut main_eps: Vec<&Episode> = episodes
        .map(|list| {
            list.iter()
                .filter(|e| e.episode_type.eq_ignore_ascii_case("MAIN"))
                .collect()
        })
        .unwrap_or_default();
    main_eps.sort_by(|a, b| {
        let na = a.ep_number.map(|n| n as f64).unwrap_or(a.sort);
        let nb = b.ep_number.map(|n| n as f64).unwrap_or(b.sort);
        na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal)
    });

    let main_count = if episodes.is_some() && !main_eps.is_empty() {
        Some(main_eps.len() as i64)
    } else {
        None
    };

    let mut max_main_date: Option<NaiveDate> = None;
    let mut last_explicitly_aired_idx: Option<usize> = None;
    let mut explicit_aired_count: i64 = 0;

    for (idx, ep) in main_eps.iter().enumerate() {
        if let Some(d) = ep.air_date.as_deref().and_then(parse_ymd) {
            max_main_date = Some(match max_main_date {
                Some(prev) => prev.max(d),
                None => d,
            });
            if d <= today {
                last_explicitly_aired_idx = Some(idx);
                explicit_aired_count += 1;
            }
        } else if let Some(PartialDate::YearMonth(y, m)) =
            ep.air_date.as_deref().and_then(parse_partial_date)
        {
            if (y, m) <= (today.year(), today.month()) {
                last_explicitly_aired_idx = Some(idx);
                explicit_aired_count += 1;
            }
        }
    }

    // Recompute `is_ongoing` dynamically against `today` (zero static trust of snapshot flags).
    let (end_date_owned, b_time_owned) = match broadcast.as_deref() {
        Some(b) => (b.end_date.clone(), b.broadcast_time.clone()),
        None => (None, None),
    };
    let dynamic_ongoing = compute_dynamic_is_ongoing(
        format,
        air_date,
        end_date_owned.as_deref(),
        total_episodes,
        main_count,
        max_main_date,
        today,
    );

    let status = compute_air_status(
        air_date,
        end_date_owned.as_deref(),
        dynamic_ongoing,
        format,
        b_time_owned.as_deref(),
        total_episodes,
        main_count,
        if episodes.is_some() {
            Some(explicit_aired_count)
        } else {
            None
        },
        max_main_date,
        today,
    );

    let aired_count = if episodes.is_some() {
        let season_finished = status == "FINISHED";
        let mut cnt: i64 = 0;
        for (idx, ep) in main_eps.iter().enumerate() {
            let aired = match ep.air_date.as_deref().and_then(parse_partial_date) {
                Some(PartialDate::Full(d)) => d <= today,
                Some(PartialDate::YearMonth(y, m)) => (y, m) <= (today.year(), today.month()),
                Some(PartialDate::Year(y)) => y <= today.year(),
                None => season_finished || last_explicitly_aired_idx.is_some_and(|last| idx < last),
            };
            if aired {
                cnt += 1;
            }
        }
        Some(cnt)
    } else {
        None
    };

    if let Some(b) = broadcast {
        b.is_ongoing = dynamic_ongoing;
        if dynamic_ongoing {
            if !b.schedule_tags.iter().any(|t| t == "ONGOING") {
                b.schedule_tags.push("ONGOING".to_string());
            }
        } else {
            b.schedule_tags.retain(|t| t != "ONGOING");
        }
        // Guard against Bangumi sentinel dates (e.g. 9999-12-31) marking finite <60-ep series as LONG_RUNNING.
        if let Some(eps) = total_episodes.filter(|&n| n > 0 && n < 60) {
            if b.run_type == "LONG_RUNNING" {
                b.run_type = if eps >= 16 {
                    "MULTI_COUR".to_string()
                } else {
                    "SINGLE_COUR".to_string()
                };
                b.schedule_tags.retain(|t| t != "LONG_RUNNING");
            }
        }
        b.air_status = Some(status.to_string());
    }

    (main_count, aired_count)
}

pub fn compute_broadcast_info(input: &BroadcastComputeInput<'_>, cutoff_day: u32) -> BroadcastInfo {
    let cutoff = clamp_cutoff_day(cutoff_day);
    let origin_country = infer_origin_country(
        input.name,
        input.name_cn,
        input.tags,
        input.country_hint,
        input.tv_station_hint,
        input.broadcast_weekday_hint.is_some(),
    );

    let parsed_air = input.air_date.and_then(parse_partial_date);
    let start_date = match parsed_air {
        Some(PartialDate::Full(d)) => Some(d),
        _ => None,
    };
    let (air_year, premiere_month, debut_season) = match parsed_air {
        Some(PartialDate::Full(d)) => (
            Some(d.year()),
            Some(format!("{:04}-{:02}", d.year(), d.month())),
            Some(season_for_date(d, cutoff)),
        ),
        Some(PartialDate::YearMonth(y, m)) => (
            Some(y),
            Some(format!("{y:04}-{m:02}")),
            Some(season_for_year_month(y, m)),
        ),
        Some(PartialDate::Year(y)) => (Some(y), None, None),
        None => (None, None, None),
    };

    let broadcast_weekday = input
        .broadcast_weekday_hint
        .filter(|d| (1..=7).contains(d))
        .or_else(|| start_date.map(|d| d.weekday().number_from_monday() as u8));

    let total_eps = input.total_episodes.filter(|&e| e > 0);
    let max_ep_date = input.max_episode_air_date.and_then(parse_ymd);
    let today = Utc::now().date_naive();

    let estimated_end_date: Option<NaiveDate> = if let Some(ed) = max_ep_date {
        match (start_date, total_eps) {
            (Some(sd), Some(eps)) if eps < 60 && ed < sd + Duration::days((eps - 1) * 7) => {
                // Incomplete episode dates in archive (e.g. only ep 1..3 entered for upcoming 24-ep show).
                Some(sd + Duration::days((eps - 1) * 7))
            }
            _ => Some(ed),
        }
    } else if let (Some(sd), Some(eps)) = (start_date, total_eps) {
        if eps >= 1 {
            let step = if eps >= 60 {
                LONG_RUNNER_EST_DAYS_PER_EP
            } else {
                7
            };
            Some(sd + Duration::days((eps - 1) * step))
        } else {
            None
        }
    } else {
        None
    };

    let estimated_end_str = estimated_end_date.map(|ed| ed.format("%Y-%m-%d").to_string());
    let is_ongoing = compute_dynamic_is_ongoing(
        "TV",
        input.air_date,
        estimated_end_str.as_deref(),
        total_eps,
        None,
        max_ep_date,
        today,
    );

    // Keep `end_date` populated (latest known episode or estimate) even when `is_ongoing` is true
    // so downstream serve-time dynamic evaluation always has the freshest date signal.
    let (end_date, end_season) = if is_ongoing {
        (estimated_end_str, None)
    } else if let Some(ed) = estimated_end_date {
        let mut es = end_season_for_date(ed);
        if let Some(debut) = &debut_season {
            if matches!((season_ord(&es), season_ord(debut)), (Some(eo), Some(do_)) if eo < do_) {
                es = debut.clone();
            }
        }
        (Some(ed.format("%Y-%m-%d").to_string()), Some(es))
    } else {
        (None, None)
    };

    let (airing_seasons, airing_seasons_truncated, cour_count_opt, run_type) = match &debut_season {
        None => (Vec::new(), false, None, "UNKNOWN".to_string()),
        Some(debut) => {
            if is_ongoing {
                let first4 = season_ord(debut)
                    .map(|o| (0..4).map(|i| season_from_ord(o + i)).collect())
                    .unwrap_or_else(|| vec![debut.clone()]);
                (first4, true, None, "LONG_RUNNING".to_string())
            } else if let Some(es) = &end_season {
                let (seasons, truncated, total_cours) =
                    enumerate_seasons(debut, es, MAX_AIRING_SEASONS_BEFORE_TRUNCATE);
                let run_type = if total_cours >= 5 || total_eps.unwrap_or(0) >= 60 {
                    "LONG_RUNNING"
                } else if total_cours >= 2 || total_eps.unwrap_or(0) >= 16 {
                    "MULTI_COUR"
                } else {
                    "SINGLE_COUR"
                };
                (
                    seasons,
                    truncated,
                    Some(total_cours as i64),
                    run_type.to_string(),
                )
            } else {
                let run_type = if total_eps.unwrap_or(0) >= 60 {
                    "LONG_RUNNING"
                } else if total_eps.unwrap_or(0) >= 16 {
                    "MULTI_COUR"
                } else {
                    "SINGLE_COUR"
                };
                (vec![debut.clone()], false, Some(1), run_type.to_string())
            }
        }
    };

    let mut schedule_tags: Vec<String> = Vec::new();
    if !airing_seasons_truncated {
        for s in &airing_seasons {
            if !schedule_tags.contains(s) {
                schedule_tags.push(s.clone());
            }
        }
    }
    if run_type != "UNKNOWN" {
        schedule_tags.push(run_type.clone());
    }
    if airing_seasons.len() >= 2 || airing_seasons_truncated || cour_count_opt.unwrap_or(0) >= 2 {
        schedule_tags.push("CROSS_SEASON".to_string());
    }
    if is_ongoing {
        schedule_tags.push("ONGOING".to_string());
    }

    let air_status = compute_air_status(
        input.air_date,
        end_date.as_deref(),
        is_ongoing,
        "TV",
        input.broadcast_time_hint,
        input.total_episodes,
        None,
        None,
        max_ep_date,
        today,
    );

    BroadcastInfo {
        origin_country,
        air_year,
        premiere_month,
        debut_season,
        end_date,
        end_season,
        airing_seasons,
        airing_seasons_truncated,
        cour_count: cour_count_opt,
        run_type,
        is_ongoing,
        air_status: Some(air_status.to_string()),
        broadcast_weekday,
        broadcast_time: input.broadcast_time_hint.map(String::from),
        season_cutoff_day: cutoff,
        schedule_tags,
    }
}

pub fn normalize_schedule_query(
    req: &AnimeScheduleRequest,
    cutoff_day: u32,
) -> NormalizedScheduleQuery {
    let mut years: HashSet<i32> = req.years.iter().copied().collect();
    let mut seasons: Vec<String> = req
        .seasons
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| parse_season(s).is_some())
        .collect();
    let premiere_months: HashSet<String> = req
        .premiere_months
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() == 7 && s.as_bytes().get(4) == Some(&b'-'))
        .collect();

    if years.is_empty() && seasons.is_empty() && premiere_months.is_empty() {
        seasons.push(current_season(cutoff_day));
    }
    seasons.sort();
    seasons.dedup();
    let season_set: HashSet<String> = seasons.iter().cloned().collect();

    let season_mode = if req.season_mode.eq_ignore_ascii_case("DEBUT") {
        "DEBUT".to_string()
    } else {
        "AIRING".to_string()
    };

    let raw_formats = if req.formats.is_empty() {
        vec!["TV".to_string()]
    } else {
        req.formats.clone()
    };
    let formats: HashSet<String> = if raw_formats.iter().any(|f| f.eq_ignore_ascii_case("ALL")) {
        HashSet::new()
    } else {
        raw_formats
            .into_iter()
            .map(|f| f.trim().to_ascii_uppercase())
            .filter(|f| !f.is_empty())
            .collect()
    };

    let raw_countries = if req.origin_countries.is_empty() {
        vec!["JP".to_string()]
    } else {
        req.origin_countries.clone()
    };
    let origin_countries: HashSet<String> =
        if raw_countries.iter().any(|c| c.eq_ignore_ascii_case("ALL")) {
            HashSet::new()
        } else {
            raw_countries
                .into_iter()
                .map(|c| c.trim().to_ascii_uppercase())
                .filter(|c| !c.is_empty())
                .collect()
        };

    let weekdays: HashSet<u8> = req
        .weekdays
        .iter()
        .copied()
        .filter(|d| (1..=7).contains(d))
        .collect();

    let group_by = match req.group_by.trim().to_ascii_uppercase().as_str() {
        "WEEKDAY" => "WEEKDAY".to_string(),
        "SEASON" => "SEASON".to_string(),
        _ => "NONE".to_string(),
    };

    let sort_by = match req.sort_by.trim().to_ascii_uppercase().as_str() {
        "AIR_DATE_DESC" => "AIR_DATE_DESC".to_string(),
        "SCORE_DESC" => "SCORE_DESC".to_string(),
        "RANK_ASC" => "RANK_ASC".to_string(),
        _ => "AIR_DATE_ASC".to_string(),
    };

    // Guard against nonsense years
    years.retain(|&y| (1900..=2100).contains(&y));

    NormalizedScheduleQuery {
        years,
        seasons,
        season_set,
        premiere_months,
        season_mode,
        include_long_running: req.include_long_running,
        formats,
        origin_countries,
        weekdays,
        include_nsfw: req.include_nsfw,
        group_by,
        sort_by,
        limit: req.limit.clamp(1, 500),
        offset: req.offset,
    }
}

pub fn covers_season(info: &BroadcastInfo, target_season: &str, season_mode: &str) -> bool {
    let Some(debut) = info.debut_season.as_deref() else {
        return false;
    };
    if debut == target_season {
        return true;
    }
    if season_mode == "DEBUT" {
        return false;
    }
    if info.airing_seasons.iter().any(|s| s == target_season) {
        return true;
    }
    // Interval fallback for truncated multi-year / ongoing long-running series.
    let (Some(t_ord), Some(d_ord)) = (season_ord(target_season), season_ord(debut)) else {
        return false;
    };
    if t_ord < d_ord {
        return false;
    }
    if info.is_ongoing {
        return true;
    }
    if let Some(end) = info.end_season.as_deref().and_then(season_ord) {
        return t_ord <= end;
    }
    false
}

pub fn covers_year(info: &BroadcastInfo, target_year: i32, season_mode: &str) -> bool {
    if info.air_year == Some(target_year) {
        return true;
    }
    if season_mode == "DEBUT" {
        return false;
    }
    if info
        .airing_seasons
        .iter()
        .any(|s| s.starts_with(&format!("{target_year:04}-")))
    {
        return true;
    }
    let Some(start_y) = info.air_year else {
        return false;
    };
    if target_year < start_y {
        return false;
    }
    if info.is_ongoing {
        return true;
    }
    if let Some(end_y) = info
        .end_season
        .as_deref()
        .and_then(|s| s.get(0..4))
        .and_then(|y| y.parse::<i32>().ok())
    {
        return target_year <= end_y;
    }
    false
}

pub fn matches_schedule_query(
    info: &BroadcastInfo,
    format: &str,
    nsfw: bool,
    q: &NormalizedScheduleQuery,
) -> Option<ScheduleMatchMeta> {
    if !q.include_nsfw && nsfw {
        return None;
    }
    if !q.include_long_running && info.run_type == "LONG_RUNNING" {
        return None;
    }
    if !q.formats.is_empty() && !q.formats.contains(&format.to_ascii_uppercase()) {
        return None;
    }
    if !q.origin_countries.is_empty()
        && !q
            .origin_countries
            .contains(&info.origin_country.to_ascii_uppercase())
    {
        return None;
    }
    if !q.weekdays.is_empty() {
        match info.broadcast_weekday {
            Some(wd) if q.weekdays.contains(&wd) => {}
            _ => return None,
        }
    }

    // Time filters are OR'd across years, seasons, and premiereMonths.
    let mut matched_seasons = Vec::new();
    let mut time_matched = false;

    for s in &q.seasons {
        if covers_season(info, s, &q.season_mode) {
            time_matched = true;
            matched_seasons.push(s.clone());
        }
    }
    for &y in &q.years {
        if covers_year(info, y, &q.season_mode) {
            time_matched = true;
        }
    }
    if let Some(pm) = info.premiere_month.as_deref() {
        if q.premiere_months.contains(pm) {
            time_matched = true;
        }
    }

    if !time_matched {
        return None;
    }

    if matched_seasons.is_empty() {
        if let Some(debut) = &info.debut_season {
            matched_seasons.push(debut.clone());
        }
    }

    // Contextual `isContinuing`: true when the query targets season(s) and none of the matched
    // seasons equals the show's debut season (i.e. it carried over from an earlier cour).
    let is_continuing = if !q.season_set.is_empty() {
        match info.debut_season.as_deref() {
            Some(debut) => !q.season_set.contains(debut),
            None => false,
        }
    } else {
        false
    };

    Some(ScheduleMatchMeta {
        is_continuing,
        matched_seasons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_season_cutoff_day_10_rules() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        assert_eq!(season_for_date(d(2026, 6, 5), 10), "2026-04");
        assert_eq!(season_for_date(d(2026, 6, 9), 10), "2026-04");
        assert_eq!(season_for_date(d(2026, 6, 10), 10), "2026-07");
        assert_eq!(season_for_date(d(2026, 6, 21), 10), "2026-07");
        assert_eq!(season_for_date(d(2026, 12, 9), 10), "2026-10");
        assert_eq!(season_for_date(d(2026, 12, 10), 10), "2027-01");
        assert_eq!(season_for_date(d(2026, 12, 25), 10), "2027-01");
        assert_eq!(season_for_date(d(2026, 3, 9), 10), "2026-01");
        assert_eq!(season_for_date(d(2026, 3, 10), 10), "2026-04");
        // Configurable cutoff day (e.g. 20)
        assert_eq!(season_for_date(d(2026, 6, 15), 20), "2026-04");
        assert_eq!(season_for_date(d(2026, 6, 21), 20), "2026-07");
    }

    #[test]
    fn test_multi_cour_and_long_running_classification() {
        let two_cour = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "フリーレン",
                name_cn: Some("葬送的芙莉莲"),
                tags: &[],
                air_date: Some("2026-06-21"),
                max_episode_air_date: None,
                total_episodes: Some(24),
                broadcast_weekday_hint: Some(7),
                broadcast_time_hint: Some("23:30"),
                tv_station_hint: Some("TOKYO MX"),
                country_hint: None,
            },
            10,
        );
        assert_eq!(two_cour.origin_country, "JP");
        assert_eq!(two_cour.premiere_month.as_deref(), Some("2026-06"));
        assert_eq!(two_cour.debut_season.as_deref(), Some("2026-07"));
        assert_eq!(two_cour.airing_seasons, vec!["2026-07", "2026-10"]);
        assert_eq!(two_cour.run_type, "MULTI_COUR");
        assert_eq!(two_cour.cour_count, Some(2));
        assert!(two_cour.schedule_tags.contains(&"MULTI_COUR".to_string()));
        assert!(two_cour.schedule_tags.contains(&"CROSS_SEASON".to_string()));

        // Querying 2026-10 AIRING includes it with is_continuing = true
        let q_oct_airing = normalize_schedule_query(
            &AnimeScheduleRequest {
                seasons: vec!["2026-10".to_string()],
                season_mode: "AIRING".to_string(),
                ..Default::default()
            },
            10,
        );
        let m = matches_schedule_query(&two_cour, "TV", false, &q_oct_airing).unwrap();
        assert!(m.is_continuing);

        // Querying 2026-10 DEBUT excludes it
        let q_oct_debut = normalize_schedule_query(
            &AnimeScheduleRequest {
                seasons: vec!["2026-10".to_string()],
                season_mode: "DEBUT".to_string(),
                ..Default::default()
            },
            10,
        );
        assert!(matches_schedule_query(&two_cour, "TV", false, &q_oct_debut).is_none());

        // Ongoing long-running series (with real Bangumi future/recent episode air_date signal)
        let conan = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "名探偵コナン",
                name_cn: Some("名侦探柯南"),
                tags: &[],
                air_date: Some("1996-01-08"),
                max_episode_air_date: Some("2099-01-01"),
                total_episodes: None,
                broadcast_weekday_hint: Some(6),
                broadcast_time_hint: Some("18:00"),
                tv_station_hint: None,
                country_hint: None,
            },
            10,
        );
        assert_eq!(conan.run_type, "LONG_RUNNING");
        assert!(conan.is_ongoing);
        assert!(conan.airing_seasons_truncated);
        assert!(conan.schedule_tags.contains(&"ONGOING".to_string()));
        assert!(matches_schedule_query(&conan, "TV", false, &q_oct_airing).is_none());

        let q_with_lr = normalize_schedule_query(
            &AnimeScheduleRequest {
                seasons: vec!["2026-10".to_string()],
                season_mode: "AIRING".to_string(),
                include_long_running: true,
                ..Default::default()
            },
            10,
        );
        let cm = matches_schedule_query(&conan, "TV", false, &q_with_lr).unwrap();
        assert!(cm.is_continuing);
    }

    #[test]
    fn test_origin_country_and_hybrid_or_query() {
        let cn = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "凡人修仙传",
                name_cn: Some("凡人修仙传"),
                tags: &[TagCount {
                    name: "国漫".to_string(),
                    count: 100,
                }],
                air_date: Some("2026-07-01"),
                max_episode_air_date: None,
                total_episodes: Some(12),
                broadcast_weekday_hint: None,
                broadcast_time_hint: None,
                tv_station_hint: None,
                country_hint: None,
            },
            10,
        );
        assert_eq!(cn.origin_country, "CN");

        let q = normalize_schedule_query(
            &AnimeScheduleRequest {
                years: vec![2025],
                seasons: vec!["2026-07".to_string()],
                ..Default::default()
            },
            10,
        );
        assert!(matches_schedule_query(&cn, "TV", false, &q).is_none());
        assert_eq!(parse_ymd("2026年1月1日"), None);
    }

    #[test]
    fn test_single_cour_finale_and_delay_grace_window() {
        let make = |name, air_date, eps| {
            compute_broadcast_info(
                &BroadcastComputeInput {
                    name,
                    name_cn: None,
                    tags: &[],
                    air_date: Some(air_date),
                    max_episode_air_date: None,
                    total_episodes: Some(eps),
                    broadcast_weekday_hint: None,
                    broadcast_time_hint: None,
                    tv_station_hint: None,
                    country_hint: None,
                },
                10,
            )
        };

        // Oshi no Ko S1: 2023-04-12 .. 2023-06-21 (11 eps) -> SINGLE_COUR
        let oshi_s1 = make("【推しの子】", "2023-04-12", 11);
        assert_eq!(oshi_s1.debut_season.as_deref(), Some("2023-04"));
        assert_eq!(oshi_s1.end_season.as_deref(), Some("2023-04"));
        assert_eq!(oshi_s1.airing_seasons, vec!["2023-04"]);
        assert_eq!(oshi_s1.cour_count, Some(1));
        assert_eq!(oshi_s1.run_type, "SINGLE_COUR");
        assert!(!oshi_s1.schedule_tags.contains(&"CROSS_SEASON".to_string()));

        // Oshi no Ko S2: 2024-07-03 .. 2024-09-25 (13 eps) -> SINGLE_COUR
        let oshi_s2 = make("【推しの子】 第2期", "2024-07-03", 13);
        assert_eq!(oshi_s2.debut_season.as_deref(), Some("2024-07"));
        assert_eq!(oshi_s2.end_season.as_deref(), Some("2024-07"));
        assert_eq!(oshi_s2.airing_seasons, vec!["2024-07"]);
        assert_eq!(oshi_s2.cour_count, Some(1));
        assert_eq!(oshi_s2.run_type, "SINGLE_COUR");
        assert!(!oshi_s2.schedule_tags.contains(&"CROSS_SEASON".to_string()));

        // Delayed Spring show finishing 2026-07-15 (within 21-day grace) -> SINGLE_COUR
        let delayed = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "遅延アニメ",
                name_cn: None,
                tags: &[],
                air_date: Some("2026-04-15"),
                max_episode_air_date: Some("2026-07-15"),
                total_episodes: Some(13),
                broadcast_weekday_hint: None,
                broadcast_time_hint: None,
                tv_station_hint: None,
                country_hint: None,
            },
            10,
        );
        assert_eq!(delayed.airing_seasons, vec!["2026-04"]);
        assert_eq!(delayed.run_type, "SINGLE_COUR");
        assert!(!delayed.schedule_tags.contains(&"CROSS_SEASON".to_string()));

        // Real 2-cour 24-ep Winter show: 2026-01-10 .. 2026-06-27 -> 2 cours (NOT 3!)
        let winter_2c = make("勇者のクズ", "2026-01-10", 24);
        assert_eq!(winter_2c.airing_seasons, vec!["2026-01", "2026-04"]);
        assert_eq!(winter_2c.cour_count, Some(2));
        assert_eq!(winter_2c.run_type, "MULTI_COUR");
        assert!(winter_2c
            .schedule_tags
            .contains(&"CROSS_SEASON".to_string()));

        // Real 2-cour 24-ep Summer show: 2026-07-05 .. 2026-12-13 -> 2 cours
        let summer_2c = make("夏アニメ2クール", "2026-07-05", 24);
        assert_eq!(summer_2c.airing_seasons, vec!["2026-07", "2026-10"]);
        assert_eq!(summer_2c.cour_count, Some(2));
        assert_eq!(summer_2c.run_type, "MULTI_COUR");
        assert!(summer_2c
            .schedule_tags
            .contains(&"CROSS_SEASON".to_string()));

        // Early-debut 12-ep Summer show: 2026-06-21 .. 2026-09-06 -> SINGLE_COUR
        let early_summer = make("先行夏アニメ", "2026-06-21", 12);
        assert_eq!(early_summer.debut_season.as_deref(), Some("2026-07"));
        assert_eq!(early_summer.end_season.as_deref(), Some("2026-07"));
        assert_eq!(early_summer.airing_seasons, vec!["2026-07"]);
        assert_eq!(early_summer.run_type, "SINGLE_COUR");
    }

    #[test]
    fn test_reconcile_finished_anime_with_sp_inflated_total_and_partial_dates() {
        use crate::models::LocalizedNames;

        let make_ep = |idx: i64, ep_type: &str, air: Option<&str>| Episode {
            id: format!("aks_ep_{ep_type}_{idx}"),
            subject_id: "aks_subj_test".to_string(),
            episode_type: ep_type.to_string(),
            sort: idx as f64,
            ep_number: Some(idx),
            names: LocalizedNames::default(),
            air_date: air.map(String::from),
            duration_sec: None,
            description: None,
            external_refs: Vec::new(),
        };

        let today = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();

        // Dropkick on My Devil: Bangumi total_episodes=12 (11 MAIN + 1 OVA SP), finished in 2018-09-24
        let mut dropkick_b = BroadcastInfo {
            end_date: Some("2018-09-24".to_string()),
            is_ongoing: false,
            ..Default::default()
        };
        let mut eps: Vec<Episode> = (1..=11)
            .map(|i| make_ep(i, "MAIN", Some("2018-09-17")))
            .collect();
        eps.push(make_ep(12, "SP", Some("2018-10-01")));

        let (main_cnt, aired_cnt) = reconcile_broadcast_and_episodes(
            Some(&mut dropkick_b),
            "TV",
            Some("2018-07-09"),
            Some(12),
            Some(&eps),
            today,
        );
        assert_eq!(dropkick_b.air_status.as_deref(), Some("FINISHED"));
        assert_eq!(main_cnt, Some(11));
        assert_eq!(aired_cnt, Some(11));

        // Legacy MOVIE falsely flagged is_ongoing=true -> reconciled to FINISHED & is_ongoing=false
        let mut movie_b = BroadcastInfo {
            is_ongoing: true,
            schedule_tags: vec!["ONGOING".to_string()],
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut movie_b),
            "MOVIE",
            Some("2020-10-16"),
            None,
            None,
            today,
        );
        assert!(!movie_b.is_ongoing);
        assert_eq!(movie_b.air_status.as_deref(), Some("FINISHED"));
        assert!(!movie_b.schedule_tags.contains(&"ONGOING".to_string()));

        // Partial date precision: year-only "2027" must not fabricate debut_season="2027-01"
        let year_only = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "新作2027",
                name_cn: None,
                tags: &[],
                air_date: Some("2027"),
                max_episode_air_date: None,
                total_episodes: None,
                broadcast_weekday_hint: None,
                broadcast_time_hint: None,
                tv_station_hint: None,
                country_hint: None,
            },
            10,
        );
        assert_eq!(year_only.air_year, Some(2027));
        assert_eq!(year_only.premiere_month, None);
        assert_eq!(year_only.debut_season, None);
        assert_eq!(year_only.broadcast_weekday, None);

        // Year-month "2027-04" preserves month and spring season without fake weekday
        let ym = compute_broadcast_info(
            &BroadcastComputeInput {
                name: "新作2027春",
                name_cn: None,
                tags: &[],
                air_date: Some("2027-04"),
                max_episode_air_date: None,
                total_episodes: None,
                broadcast_weekday_hint: None,
                broadcast_time_hint: None,
                tv_station_hint: None,
                country_hint: None,
            },
            10,
        );
        assert_eq!(ym.air_year, Some(2027));
        assert_eq!(ym.premiere_month.as_deref(), Some("2027-04"));
        assert_eq!(ym.debut_season.as_deref(), Some("2027-04"));
        assert_eq!(ym.broadcast_weekday, None);

        // Dynamic is_ongoing: OTHER format & missing-episode antiques never stuck as ongoing
        let mut other_b = BroadcastInfo {
            is_ongoing: true,
            schedule_tags: vec!["ONGOING".to_string()],
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut other_b),
            "OTHER",
            Some("2015-01-01"),
            None,
            None,
            today,
        );
        assert!(!other_b.is_ongoing);
        assert_eq!(other_b.air_status.as_deref(), Some("FINISHED"));

        let mut antique_b = BroadcastInfo {
            is_ongoing: true,
            schedule_tags: vec!["ONGOING".to_string()],
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut antique_b),
            "TV",
            Some("1993-09-18"),
            None,
            None,
            today,
        );
        assert!(!antique_b.is_ongoing);
        assert_eq!(antique_b.air_status.as_deref(), Some("FINISHED"));

        // Dynamic is_ongoing: active long-runner (e.g. Doraemon with recent ep 48d ago) -> ongoing & AIRING
        let mut doraemon_b = BroadcastInfo {
            end_date: Some("2026-11-14".to_string()),
            is_ongoing: false,
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut doraemon_b),
            "TV",
            Some("2005-04-15"),
            None,
            None,
            today,
        );
        assert!(doraemon_b.is_ongoing);
        assert_eq!(doraemon_b.air_status.as_deref(), Some("AIRING"));

        // Dynamic is_ongoing: finite 64-ep series whose last ep aired 45d ago -> flips to FINISHED
        let mut finished_long_b = BroadcastInfo {
            end_date: Some("2026-11-15".to_string()),
            is_ongoing: true,
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut finished_long_b),
            "TV",
            Some("2025-07-01"),
            Some(64),
            None,
            today,
        );
        assert!(!finished_long_b.is_ongoing);
        assert_eq!(finished_long_b.air_status.as_deref(), Some("FINISHED"));

        // Legacy YYYY-01-01 TBA placeholder detection
        assert!(is_legacy_year_only_tba(
            Some("2027-01-01"),
            None,
            None,
            today
        ));
        assert!(is_legacy_year_only_tba(Some("2027"), None, None, today));
        assert!(!is_legacy_year_only_tba(
            Some("2027-01-01"),
            Some(12),
            None,
            today
        ));
        assert!(!is_legacy_year_only_tba(
            Some("2027-01-01"),
            None,
            Some("23:30"),
            today
        ));
        assert!(!is_legacy_year_only_tba(
            Some("2027-01-07"),
            None,
            None,
            today
        ));
        assert!(!is_legacy_year_only_tba(
            Some("2026-01-01"),
            None,
            None,
            today
        ));

        // Chinese-original titles without explicit tags (e.g. Bangumi /calendar overlay) -> CN, not JP
        assert_eq!(
            infer_origin_country("永生 第六季", Some("永生 第六季"), &[], None, None, true),
            "CN"
        );
        assert_eq!(
            infer_origin_country("雪王来了！", Some("雪王来了！"), &[], None, None, true),
            "CN"
        );
        assert_eq!(
            infer_origin_country(
                "喜羊羊与灰太狼之风卷围城",
                Some("羊羊与灰太狼之风卷围城"),
                &[],
                None,
                None,
                true
            ),
            "CN"
        );
        assert_eq!(
            infer_origin_country("罗小黑战记 学前篇", None, &[], None, None, true),
            "CN"
        );
        assert_eq!(
            infer_origin_country("诡秘之主 无面人篇 上半部", None, &[], None, None, true),
            "CN"
        );
        // Japanese Kanji-only titles (Shinjitai / Traditional Kanji) must remain JP
        assert_eq!(
            infer_origin_country(
                "異世界転生騒動記",
                Some("异世界转生骚动记"),
                &[],
                None,
                None,
                true
            ),
            "JP"
        );
        assert_eq!(
            infer_origin_country("茉莉花官吏伝", Some("茉莉花官吏传"), &[], None, None, true),
            "JP"
        );
        assert_eq!(
            infer_origin_country("闇芝居 十八期", None, &[], None, None, true),
            "JP"
        );
        // Brand-new show with missing total_episodes (e.g. Monogatari 2026-12-31) -> NOT is_ongoing
        let mut mono_b = BroadcastInfo {
            end_date: Some("2027-03-18".to_string()),
            run_type: "SINGLE_COUR".to_string(),
            is_ongoing: false,
            ..Default::default()
        };
        reconcile_broadcast_and_episodes(
            Some(&mut mono_b),
            "TV",
            Some("2026-12-31"),
            None,
            None,
            today,
        );
        assert!(!mono_b.is_ongoing);
        assert_eq!(mono_b.air_status.as_deref(), Some("AIRING"));
    }
}
