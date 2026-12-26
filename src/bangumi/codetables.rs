//! Bangumi code tables based on https://github.com/bangumi/common
//! Unknown numeric codes ALWAYS return `UNKNOWN_<code>` rather than guessing.

pub fn decode_media_type(code: i64) -> String {
    match code {
        1 => "BOOK".to_string(),
        2 => "ANIME".to_string(),
        3 => "MUSIC".to_string(),
        4 => "GAME".to_string(),
        6 => "REAL".to_string(),
        _ => format!("UNKNOWN_{code}"),
    }
}

pub fn decode_platform(media_type_code: i64, platform_code: i64) -> String {
    match (media_type_code, platform_code) {
        // Anime
        (2, 0) => "OTHER".to_string(),
        (2, 1) => "TV".to_string(),
        (2, 2) => "OVA".to_string(),
        (2, 3) => "MOVIE".to_string(),
        (2, 5) => "WEB".to_string(),
        // Book
        (1, 0) => "OTHER".to_string(),
        (1, 1001) => "MANGA".to_string(),
        (1, 1002) => "NOVEL".to_string(),
        (1, 1003) => "ARTBOOK".to_string(),
        (1, 1004) => "COMIC".to_string(),
        (1, 1005) => "PICTURE_BOOK".to_string(),
        // Music
        (3, 0) => "OTHER".to_string(),
        // Game
        (4, 0) => "OTHER".to_string(),
        (4, 4001) => "GAME".to_string(),
        (4, 4002) => "SOFTWARE".to_string(),
        (4, 4003) => "EXPANSION".to_string(),
        (4, 4005) => "TABLETOP".to_string(),
        // Real
        (6, 0) => "OTHER".to_string(),
        (6, 6001) => "JP_DRAMA".to_string(),
        (6, 6002) => "US_EU_DRAMA".to_string(),
        (6, 6003) => "HK_TW_DRAMA".to_string(),
        (6, 6004) => "MOVIE".to_string(),
        (6, 6005) => "OTHER".to_string(),
        _ => format!("UNKNOWN_{platform_code}"),
    }
}

pub fn decode_platform_name(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "tv" => "TV".to_string(),
        "ova" => "OVA".to_string(),
        "剧场版" | "movie" => "MOVIE".to_string(),
        "web" | "ona" => "WEB".to_string(),
        "漫画" | "manga" => "MANGA".to_string(),
        "小说" | "novel" => "NOVEL".to_string(),
        "画集" | "artbook" => "ARTBOOK".to_string(),
        "游戏" | "game" => "GAME".to_string(),
        "其他" | "other" => "OTHER".to_string(),
        "" => "OTHER".to_string(),
        other => other.to_ascii_uppercase(),
    }
}

pub fn decode_subject_relation(code: i64) -> String {
    match code {
        1 => "ADAPTATION".to_string(),
        2 => "PREQUEL".to_string(),
        3 => "SEQUEL".to_string(),
        4 => "SUMMARY".to_string(),
        5 => "FULL_STORY".to_string(),
        6 => "SIDE_STORY".to_string(),
        7 => "CHARACTER".to_string(),
        8 => "SAME_SETTING".to_string(),
        9 => "ALTERNATIVE_SETTING".to_string(),
        10 => "ALTERNATIVE_VERSION".to_string(),
        11 => "SPINOFF".to_string(),
        12 => "MAIN_STORY".to_string(),
        99 => "OTHER".to_string(),
        1002 => "OFFPRINT".to_string(),
        1003 => "SERIES".to_string(),
        1004 => "ALBUM".to_string(),
        1005 => "TRACK".to_string(),
        _ => format!("UNKNOWN_{code}"),
    }
}

pub fn is_strong_work_relation(relation_code: &str) -> bool {
    matches!(
        relation_code,
        "PREQUEL"
            | "SEQUEL"
            | "SUMMARY"
            | "FULL_STORY"
            | "SIDE_STORY"
            | "MAIN_STORY"
            | "ALTERNATIVE_VERSION"
    )
}

pub fn decode_person_type(code: i64) -> String {
    match code {
        1 => "INDIVIDUAL".to_string(),
        2 => "COMPANY".to_string(),
        3 => "GROUP".to_string(),
        _ => format!("UNKNOWN_{code}"),
    }
}

pub fn decode_staff_position(code: i64) -> (String, String) {
    let (code_str, label) = match code {
        // Common / Anime positions (bangumi/common/subject_staffs.yml)
        1 => ("ORIGINAL_CREATOR", "Original Creator"),
        2 => ("DIRECTOR", "Director"),
        3 => ("SCRIPT", "Script"),
        4 => ("STORYBOARD", "Storyboard"),
        5 => ("EPISODE_DIRECTOR", "Episode Director"),
        6 => ("MUSIC", "Music"),
        7 => ("ORIGINAL_CHARACTER_DESIGN", "Original Character Design"),
        8 => ("CHARACTER_DESIGN", "Character Design"),
        9 => ("ART_DIRECTOR", "Art Director"),
        10 => ("SERIES_COMPOSITION", "Series Composition"),
        11 => ("COLOR_DESIGN", "Color Design"),
        12 => ("CHIEF_ANIMATION_DIRECTOR", "Chief Animation Director"),
        13 => ("ANIMATION_DIRECTOR", "Animation Director"),
        14 => ("MECHANIC_DESIGN", "Mechanical Design"),
        15 => ("PROP_DESIGN", "Prop Design"),
        16 => ("CINEMATOGRAPHY_DIRECTOR", "Director of Photography"),
        17 => ("SOUND_DIRECTOR", "Sound Director"),
        18 => ("EDITING", "Editing"),
        19 => ("PRODUCER", "Producer"),
        20 => ("ANIMATION_PRODUCTION", "Animation Production"),
        21 => ("PRODUCTION", "Production"),
        22 => ("ANIMATION_STUDIO", "Animation Studio"),
        23 => ("KEY_ANIMATION", "Key Animation"),
        24 => ("SECOND_KEY_ANIMATION", "2nd Key Animation"),
        25 => ("BACKGROUND_ART", "Background Art"),
        26 => ("SPECIAL_EFFECTS", "Special Effects"),
        27 => ("IN_BETWEEN_ANIMATION", "In-Between Animation"),
        28 => ("DIGITAL_PAINT", "Digital Paint"),
        29 => ("SOUND_EFFECTS", "Sound Effects"),
        30 => ("RECORDING", "Recording"),
        31 => ("THEME_SONG_COMPOSITION", "Theme Song Composition"),
        32 => ("THEME_SONG_LYRICS", "Theme Song Lyrics"),
        33 => ("THEME_SONG_PERFORMANCE", "Theme Song Performance"),
        34 => ("PLANNING", "Planning"),
        35 => ("GENERAL_PRODUCER", "General Producer"),
        36 => ("ASSISTANT_DIRECTOR", "Assistant Director"),
        37 => ("SERIES_PRODUCTION", "Series Production"),
        // Book / Manga
        2001 => ("AUTHOR", "Author"),
        2002 => ("ILLUSTRATOR", "Illustrator"),
        2003 => ("PUBLISHER", "Publisher"),
        2004 => ("SERIALIZATION", "Serialization"),
        // Music
        3001 => ("ARTIST", "Artist"),
        3002 => ("COMPOSER", "Composer"),
        3003 => ("LABEL", "Label"),
        3004 => ("LYRICIST", "Lyricist"),
        3005 => ("ARRANGER", "Arranger"),
        // Game
        4001 => ("DEVELOPER", "Developer"),
        4002 => ("PUBLISHER_GAME", "Publisher"),
        4003 => ("GAME_DESIGNER", "Game Designer"),
        4004 => ("SCENARIO", "Scenario"),
        4005 => ("GAME_MUSIC", "Music"),
        4006 => ("GAME_CHARACTER_DESIGN", "Character Design"),
        _ => return (format!("UNKNOWN_{code}"), format!("Unknown ({code})")),
    };
    (code_str.to_string(), label.to_string())
}

pub fn decode_character_role(code: i64) -> String {
    match code {
        1 => "MAIN".to_string(),
        2 => "SUPPORTING".to_string(),
        3 => "CAMEO".to_string(),
        _ => "OTHER".to_string(),
    }
}

pub fn decode_episode_type(code: i64) -> String {
    match code {
        0 => "MAIN".to_string(),
        1 => "SP".to_string(),
        2 => "OP".to_string(),
        3 => "ED".to_string(),
        4 => "PV".to_string(),
        5 => "MAD".to_string(),
        _ => "OTHER".to_string(),
    }
}

pub fn episode_type_to_numeric(ep_type: &str) -> i64 {
    match ep_type {
        "MAIN" => 0,
        "SP" => 1,
        "OP" => 2,
        "ED" => 3,
        "PV" => 4,
        "MAD" => 5,
        _ => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_codes_are_never_fabricated() {
        assert_eq!(decode_media_type(99), "UNKNOWN_99");
        assert_eq!(decode_platform(2, 999), "UNKNOWN_999");
        assert_eq!(decode_subject_relation(777), "UNKNOWN_777");
        assert_eq!(decode_person_type(9), "UNKNOWN_9");
        let (code, label) = decode_staff_position(9999);
        assert_eq!(code, "UNKNOWN_9999");
        assert!(label.contains("9999"));
    }

    #[test]
    fn known_codes_decode_cleanly() {
        assert_eq!(decode_media_type(2), "ANIME");
        assert_eq!(decode_media_type(4), "GAME");
        assert_eq!(decode_platform(2, 1), "TV");
        assert_eq!(decode_platform(2, 3), "MOVIE");
        assert_eq!(decode_subject_relation(3), "SEQUEL");
        assert!(is_strong_work_relation("SEQUEL"));
        assert!(!is_strong_work_relation("ADAPTATION"));
        assert!(!is_strong_work_relation("SAME_SETTING"));
        assert_eq!(decode_episode_type(0), "MAIN");
        assert_eq!(decode_episode_type(1), "SP");
    }
}
