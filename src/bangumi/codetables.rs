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
        // Official Bangumi positions from https://github.com/bangumi/common/blob/master/subject_staffs.yml
        1 => (
            "ORIGINAL_CREATOR_ORIGINAL_WORK",
            "Original Creator/Original Work",
        ),
        2 => ("DIRECTOR_DIRECTION", "Director/Direction"),
        3 => ("SCRIPT_SCREENPLAY", "Script/Screenplay"),
        4 => ("STORYBOARD", "Storyboard"),
        5 => ("EPISODE_DIRECTION", "Episode Direction"),
        6 => ("MUSIC", "Music"),
        7 => ("ORIGINAL_CHARACTER_DESIGN", "Original Character Design"),
        8 => ("CHARACTER_DESIGN", "Character Design"),
        9 => ("LAYOUT", "Layout"),
        10 => ("SERIES_COMPOSITION", "Series Composition"),
        11 => ("ART_DIRECTION", "Art Direction"),
        13 => ("COLOR_DESIGN", "Color Design"),
        14 => ("CHIEF_ANIMATION_DIRECTOR", "Chief Animation Director"),
        15 => ("ANIMATION_DIRECTION", "Animation Direction"),
        16 => ("MECHANICAL_DESIGN", "Mechanical Design"),
        17 => ("DIRECTOR_OF_PHOTOGRAPHY", "Director of Photography"),
        18 => ("SUPERVISION_SUPERVISOR", "Supervision/Supervisor"),
        19 => ("PROP_DESIGN", "Prop Design"),
        20 => ("KEY_ANIMATION", "Key Animation"),
        21 => ("2ND_KEY_ANIMATION", "2nd Key Animation"),
        22 => ("ANIMATION_CHECK", "Animation Check"),
        23 => ("ASSISTANT_PRODUCER", "Assistant Producer"),
        24 => ("ASSOCIATE_PRODUCER", "Associate Producer"),
        25 => ("BACKGROUND_ART", "Background Art"),
        26 => ("COLOR_SETTING", "Color Setting"),
        27 => ("DIGITAL_PAINT", "Digital Paint"),
        28 => ("EDITING", "Editing"),
        29 => ("ORIGINAL_PLAN", "Original Plan"),
        30 => ("THEME_SONG_ARRANGEMENT", "Theme Song Arrangement"),
        31 => ("THEME_SONG_COMPOSITION", "Theme Song Composition"),
        32 => ("THEME_SONG_LYRICS", "Theme Song Lyrics"),
        33 => ("THEME_SONG_PERFORMANCE", "Theme Song Performance"),
        34 => ("INSERTED_SONG_PERFORMANCE", "Inserted Song Performance"),
        35 => ("PLANNING", "Planning"),
        36 => ("PLANNING_PRODUCER", "Planning Producer"),
        37 => ("PRODUCTION_MANAGER", "Production Manager"),
        38 => ("PUBLICITY", "Publicity"),
        39 => ("RECORDING", "Recording"),
        40 => ("RECORDING_ASSISTANT", "Recording Assistant"),
        41 => ("SERIES_PRODUCTION_DIRECTOR", "Series Production Director"),
        42 => ("PRODUCTION", "Production"),
        43 => ("SETTING", "Setting"),
        44 => ("SOUND_DIRECTOR", "Sound Director"),
        45 => ("SOUND", "Sound"),
        46 => ("SOUND_EFFECTS", "Sound Effects"),
        47 => ("SPECIAL_EFFECTS", "Special Effects"),
        48 => ("ADR_DIRECTOR", "ADR Director"),
        49 => ("CO_DIRECTOR", "Co-Director"),
        50 => ("ANIME_SETTING", "Setting"),
        51 => ("IN_BETWEEN_ANIMATION", "In-Between Animation"),
        52 => ("EXECUTIVE_PRODUCER", "Executive Producer"),
        53 => ("ANIME_ASSISTANT_PRODUCER", "Assistant Producer"),
        54 => ("PRODUCER", "Producer"),
        55 => ("MUSIC_ASSISTANT", "Music Assistant"),
        56 => (
            "ASSISTANT_PRODUCTION_MANAGER",
            "Assistant Production Manager",
        ),
        57 => ("CASTING_DIRECTOR", "Casting Director"),
        58 => ("CHIEF_PRODUCER", "Chief Producer"),
        59 => ("CO_PRODUCER", "Co-Producer"),
        60 => ("DIALOGUE_EDITING", "Dialogue Editing"),
        61 => ("POST_PRODUCTION_ASSISTANT", "Post-Production Assistant"),
        62 => ("PRODUCTION_ASSISTANT", "Production Assistant"),
        63 => ("ANIME_PRODUCTION", "Production"),
        64 => ("PRODUCTION_COORDINATION", "Production Coordination"),
        65 => ("MUSIC_WORK", "Music Work"),
        66 => ("SPECIAL_THANKS", "Special Thanks"),
        67 => ("ANIMATION_WORK", "Animation Work"),
        69 => ("CG_DIRECTOR", "CG Director"),
        70 => (
            "MECHANICAL_ANIMATION_DIRECTION",
            "Mechanical Animation Direction",
        ),
        71 => ("ART_DESIGN", "Art Design"),
        72 => ("ASSISTANT_DIRECTOR", "Assistant Director"),
        73 => ("OP_ED", "OP ED"),
        74 => ("CHIEF_DIRECTOR", "Chief Director"),
        75 => ("3DCG", "3DCG"),
        76 => ("WORK_ASSISTANCE", "Work Assistance"),
        77 => ("ACTION_ANIMATION_DIRECTION", "Action Animation Direction"),
        80 => ("SUPERVISING_PRODUCER", "Supervising Producer"),
        81 => ("ASSISTANCE", "Assistance"),
        82 => ("PHOTOGRAPHY", "Photography"),
        83 => (
            "ASSISTANT_PRODUCTION_MANAGER_ASSISTANCE",
            "Assistant Production Manager Assistance",
        ),
        84 => ("DESIGN_MANAGER", "Design Manager"),
        85 => ("MUSIC_PRODUCER", "Music Producer"),
        86 => ("3DCG_DIRECTOR", "3DCG Director"),
        87 => ("ANIMATION_PRODUCER", "Animation Producer"),
        88 => (
            "SPECIAL_EFFECTS_ANIMATION_DIRECTION",
            "Special Effects Animation Direction",
        ),
        89 => ("CHIEF_EPISODE_DIRECTION", "Chief Episode Direction"),
        90 => (
            "ASSISTANT_ANIMATION_DIRECTION",
            "Assistant Animation Direction",
        ),
        91 => ("ASSISTANT_EPISODE_DIRECTION", "Assistant Episode Direction"),
        92 => ("MAIN_ANIMATOR", "Main Animator"),
        93 => ("PAINT", "上色"),
        94 => ("PAINT_CHECK", "上色检查"),
        95 => ("COLOR_CHECK", "色彩检查"),
        96 => ("ART_BOARD", "美术板"),
        97 => ("ART", "美术"),
        98 => ("IMAGE_BOARD", "印象板"),
        99 => ("2D_WORKS", "2D WORKS"),
        100 => ("3D_WORKS", "3D WORKS"),
        101 => ("TECHNICAL_DIRECTOR", "Technical Director"),
        102 => ("EFFECTS_DIRECTOR", "特技导演"),
        103 => ("COLOR_SCRIPT", "Color Script"),
        104 => ("STORYBOARD_ASSISTANCE", "分镜协力"),
        105 => ("STORYBOARD_CLEANUP", "分镜抄写"),
        106 => ("SUB_CHARACTER_DESIGN", "Sub-Character Design"),
        107 => ("GUEST_CHARACTER_DESIGN", "Guest character design"),
        108 => ("LAYOUT_SUPERVISION", "构图监修"),
        109 => ("LAYOUT_ANIMATION_DIRECTION", "构图作画监督"),
        110 => ("ASSISTANT_CHIEF_ANIMATION_DIRECTOR", "总作画监督助理"),
        111 => ("PROP_ANIMATION_DIRECTION", "道具作画监督"),
        112 => ("CONCEPT_DESIGN", "Concept Design"),
        113 => ("COSTUME_DESIGN", "Costume Design"),
        114 => ("TITLE_DESIGN", "Title Design"),
        115 => ("SETTING_COOPERATION", "Setting Cooperation"),
        116 => ("MUSIC_DIRECTOR", "Music Director"),
        117 => ("MUSIC_SELECTION", "Music Selection"),
        118 => ("INSERTED_SONG_LYRICS", "Inserted Song Lyrics"),
        119 => ("INSERTED_SONG_COMPOSITION", "Inserted Song Composition"),
        120 => ("INSERTED_SONG_ARRANGEMENT", "Inserted Song Arrangement"),
        121 => ("CREATIVE_PRODUCER", "Creative Producer"),
        122 => ("ANIME_ASSOCIATE_PRODUCER", "Associate Producer"),
        123 => ("CHIEF_PRODUCTION_SUPERVISOR", "Chief Production Supervisor"),
        124 => ("LINE_PRODUCER", "Line Producer"),
        125 => ("LITERARY_PRODUCER", "Literary Producer"),
        127 => ("PLANNING_COOPERATION", "Planning Cooperation"),
        128 => ("OP_ED_DIRECTION", "OP・ED Direction"),
        129 => ("BANK_STORYBOARD_DIRECTION", "Bank Storyboard Direction"),
        130 => ("LIVE_STORYBOARD_DIRECTION", "Live Storyboard Direction"),
        131 => (
            "META_STORY_STORYBOARD_DIRECTION",
            "Meta-story Storyboard Direction",
        ),
        132 => ("META_STORY_CHARACTER_DESIGN", "Meta-story Character Design"),
        133 => ("VISUAL_DIRECTOR", "Visual Director"),
        134 => (
            "CREATIVE_SUPERVISOR_DIRECTOR",
            "Creative Supervisor/Director",
        ),
        135 => ("TOKUSATSU_EFFECTS", "Tokusatsu Effects"),
        136 => ("VISUAL_EFFECTS", "Visual Effects"),
        137 => ("ACTION_DIRECTOR", "动作导演"),
        138 => ("EYECATCH_ART", "Eyecatch Art"),
        139 => ("ILLUSTRATION", "Illustration"),
        140 => (
            "CHARACTER_ANIMATION_DIRECTOR",
            "Character Animation Director",
        ),
        141 => ("ANIMATION_SUPERVISOR", "Animation Supervisor"),
        142 => ("MECHANICAL_DESIGN_CONCEPT", "Mechanical Design Concept"),
        143 => ("CONCEPT_ART", "Concept Art"),
        144 => ("VISUAL_CONCEPT", "Visual Concept"),
        145 => ("SCENE_DESIGN", "Scene Design"),
        146 => ("MONSTER_DESIGN", "Monster Design"),
        147 => ("STORY_CONCEPT", "Story Concept"),
        148 => ("SCENARIO_COORDINATOR", "Scenario Coordinator"),
        149 => ("SCRIPT_COOPERATION", "Script Cooperation"),
        150 => (
            "ASSOCIATE_SERIES_COMPOSITION",
            "Associate Series Composition",
        ),
        151 => (
            "SERIES_COMPOSITION_COOPERATION",
            "Series Composition Cooperation",
        ),
        152 => ("RECORDING_STUDIO", "Recording Studio"),
        153 => ("SOUND_MIXING", "Sound Mixing"),
        154 => (
            "SOUND_PRODUCTION_COORDINATOR",
            "Sound Production Coordinator",
        ),
        155 => ("ONLINE_EDITING", "Online Editing"),
        156 => ("OFFLINE_EDITING", "Offline Editing"),
        157 => ("3D_ANIMATOR", "3D Animator"),
        158 => ("CG_PRODUCER", "CG Producer"),
        159 => ("PUBLICITY_PRODUCER", "Publicity Producer"),
        160 => ("ART_PRODUCER", "Art Producer"),
        161 => ("SOUND_PRODUCER", "Sound Producer"),
        162 => ("CG_PRODUCTION_COORDINATOR", "CG Production Coordinator"),
        163 => ("ART_PRODUCTION_COORDINATOR", "Art Production Coordinator"),
        164 => ("ASSISTANT_ART_DIRECTOR", "Assistant Art Director"),
        165 => ("ASSISTANT_COLOR_DESIGNER", "Assistant Color Designer"),
        166 => (
            "ASSISTANT_DIRECTOR_OF_PHOTOGRAPHY",
            "Assistant Director of Photography",
        ),
        167 => ("ASSISTANT_PRODUCTION_DESK", "Assistant Production Desk"),
        168 => ("ASSISTANT_DESIGN_MANAGER", "Assistant Design Manager"),
        169 => ("ASSISTANT_EDITOR", "Assistant Editor"),
        170 => ("PUBLICITY_COOPERATION", "Publicity Cooperation"),
        171 => ("MODELING", "Modeling"),
        172 => ("LOOK_DEVELOPMENT", "Look Development"),
        173 => ("ANIMATION_DIRECTOR", "Animation Director"),
        174 => ("DISTRIBUTION", "Distribution"),
        175 => ("ORIGINAL_WORK_COOPERATION", "Original Work Cooperation"),
        176 => ("PRODUCTION_COOPERATION", "Production Cooperation"),
        177 => ("PRODUCTION_SUPERVISOR", "Production Supervisor"),
        178 => ("PRODUCTION_ADMINISTRATION", "Production Administration"),
        179 => ("OP_ED_ANIMATION_PRODUCTION", "OP・ED Animation Production"),
        180 => ("ASSISTANT_3DCG_DIRECTOR", "Assistant 3DCG Director"),
        181 => ("ASSISTANT_CG_DIRECTOR", "Assistant CG Director"),
        182 => ("PRODUCTION_PRODUCER", "Production Producer"),
        1001 => ("DEVELOPER", "Developer"),
        1002 => ("PUBLISHER", "Publisher"),
        1003 => ("GAME_DESIGNER", "Game Designer"),
        1004 => ("SCENARIO", "剧本"),
        1005 => ("GAME_ART", "美工"),
        1006 => ("GAME_MUSIC", "音乐"),
        1007 => ("LEVEL_DESIGN", "关卡设计"),
        1008 => ("GAME_CHARACTER_DESIGN", "Character Design"),
        1009 => ("GAME_THEME_SONG_COMPOSITION", "Theme Song Composition"),
        1010 => ("GAME_THEME_SONG_LYRICS", "Theme Song Lyrics"),
        1011 => ("GAME_THEME_SONG_PERFORMANCE", "Theme Song Performance"),
        1012 => (
            "GAME_INSERTED_SONG_PERFORMANCE",
            "Inserted Song Performance",
        ),
        1013 => ("GAME_KEY_ANIMATION", "原画"),
        1014 => ("GAME_ANIMATION_WORK", "Animation Work"),
        1015 => ("ORIGINAL_CREATOR", "原作"),
        1016 => ("GAME_DIRECTOR_DIRECTION", "Director/Direction"),
        1017 => ("ANIMATION_DIRECTOR_GAME", "动画监督"),
        1018 => ("EXECUTIVE_DIRECTOR", "制作总指挥"),
        1019 => ("QC", "QC"),
        1020 => ("ANIMATION_SCRIPT", "动画剧本"),
        1021 => ("PROGRAM", "Program"),
        1022 => ("GAME_ASSISTANCE", "协力"),
        1023 => ("CG_SUPERVISION", "CG 监修"),
        1024 => ("SD_KEY_ANIMATION", "SD原画"),
        1025 => ("BACKGROUND", "背景"),
        1026 => ("SUPERVISION", "监修"),
        1027 => ("GAME_SERIES_COMPOSITION", "系列构成"),
        1028 => ("GAME_PLANNING", "企画"),
        1029 => ("GAME_MECHANICAL_DESIGN", "Mechanical Design"),
        1030 => ("GAME_SOUND_DIRECTOR", "Sound Director"),
        1031 => ("GAME_ANIMATION_DIRECTION", "作画监督"),
        1032 => ("GAME_PRODUCER", "Producer"),
        1033 => ("COVER_ART", "Cover Art"),
        1034 => ("USER_INTERFACE", "User Interface"),
        1035 => ("VOICE_DIRECTOR", "Voice Director"),
        2001 => ("AUTHOR", "作者"),
        2002 => ("ILLUSTRATION_ART", "作画"),
        2003 => ("ILLUSTRATOR", "插图"),
        2004 => ("BOOK_PUBLISHER", "出版社"),
        2005 => ("SERIALIZATION", "连载杂志"),
        2006 => ("TRANSLATOR", "译者"),
        2007 => (
            "BOOK_ORIGINAL_CREATOR_ORIGINAL_WORK",
            "Original Creator/Original Work",
        ),
        2008 => ("GUEST", "Guest"),
        2009 => (
            "BOOK_ORIGINAL_CHARACTER_DESIGN",
            "Original Character Design",
        ),
        2010 => ("SCRIPT", "脚本"),
        2011 => ("LABEL", "Label"),
        2012 => ("PRESENTED_BY", "出品方"),
        2013 => ("BRAND", "Brand"),
        2014 => ("COMPILATION", "Compilation"),
        2015 => ("COMPOSITION", "Composition"),
        2016 => ("BOOK_SUPERVISION", "Supervision"),
        2017 => ("COMMENTARY", "Commentary"),
        3001 => ("ARTIST", "Artist"),
        3002 => ("MUSIC_PRODUCER_3002", "Producer"),
        3003 => ("COMPOSER", "Composer"),
        3004 => ("MUSIC_LABEL", "Label"),
        3005 => (
            "MUSIC_ORIGINAL_CREATOR_ORIGINAL_WORK",
            "Original Creator/Original Work",
        ),
        3006 => ("LYRIC", "Lyric"),
        3007 => ("MUSIC_RECORDING", "Recording"),
        3008 => ("ARRANGE", "Arrange"),
        3009 => ("MUSIC_ILLUSTRATOR", "Illustrator"),
        3010 => ("MUSIC_SCENARIO", "Scenario"),
        3011 => ("O_P", "O.P."),
        3012 => ("MASTERING", "Mastering"),
        3013 => ("MIXING", "Mixing"),
        3014 => ("INSTRUMENT", "Instrument"),
        3015 => ("VOCAL", "Vocal"),
        3016 => ("NARRATION", "Narration"),
        3017 => ("VOCAL_EDIT", "Vocal Edit"),
        3018 => ("VOCAL_DIRECTION", "Vocal Direction"),
        3019 => ("FEATURED", "Featured"),
        3020 => ("MUSIC_SOUND_DIRECTOR", "Sound Director"),
        3021 => ("CHOIR", "Choir"),
        3022 => ("CHORUS", "Chorus"),
        3023 => ("DESIGN", "Design"),
        4001 => ("CREATOR", "Creator"),
        4002 => ("DIRECTOR", "Director"),
        4003 => ("WRITER", "Writer"),
        4004 => ("REAL_COMPOSER", "Composer"),
        4005 => ("REAL_EXECUTIVE_PRODUCER", "Executive Producer"),
        4006 => ("CO_EXECUTIVE_PRODUCER", "Co-Executive Producer"),
        4007 => ("REAL_PRODUCER", "Producer"),
        4008 => ("REAL_SUPERVISING_PRODUCER", "Supervising Producer"),
        4009 => ("CONSULTING_PRODUCER", "Consulting Producer"),
        4010 => ("STORY", "Story"),
        4011 => ("STORY_EDITOR", "Story Editor"),
        4012 => ("EDITOR", "Editor"),
        4013 => ("CREATIVE_DIRECTOR", "Creative Director"),
        4014 => ("CINEMATOGRAPHY", "Cinematography"),
        4015 => ("REAL_THEME_SONG_PERFORMANCE", "Theme Song Performance"),
        4016 => ("ACTOR", "Actor"),
        4017 => ("SUPPORTING_ACTOR", "Supporting Actor"),
        4018 => ("REAL_PRODUCTION", "Production"),
        4019 => ("PRESENT", "Present"),
        4020 => ("REAL_ADR_DIRECTOR", "ADR Director"),
        4021 => ("REAL_RECORDING", "Recording"),
        4022 => ("POSTER", "Poster"),
        4023 => ("REAL_PLANNING", "Planning"),
        4024 => ("REAL_ASSISTANT_DIRECTOR", "Assistant Director"),
        4025 => ("REAL_ART", "Art"),
        4026 => ("REAL_ASSOCIATE_PRODUCER", "Associate Producer"),
        4027 => ("REAL_ACTION_DIRECTOR", "Action Director"),
        4028 => ("STUNT_COORDINATOR", "Stunt Coordinator"),
        4029 => ("TOKUSATSU_DIRECTOR", "Tokusatsu Director"),
        4030 => ("REAL_SPECIAL_EFFECTS", "Special Effects"),
        4031 => ("REAL_VISUAL_EFFECTS", "Visual Effects"),
        4032 => ("REAL_3DCG", "3DCG"),
        4033 => ("REAL_SETTING", "Setting"),
        4034 => ("REAL_CHARACTER_DESIGN", "Character Design"),
        4035 => ("CHARACTER_MODELING", "Character Modeling"),
        4036 => ("CREATURE_DESIGN", "Creature Design"),
        4037 => ("REAL_MONSTER_DESIGN", "Monster Design"),
        4038 => ("PRODUCTION_COMPANY", "Production Company"),
        4039 => ("REAL_PUBLICITY", "Publicity"),
        4040 => ("REAL_ASSISTANCE", "Assistance"),
        4041 => ("REAL_SPECIAL_THANKS", "Special Thanks"),
        4042 => ("REAL_SOUND_DIRECTOR", "Sound Director"),
        4043 => ("POST_PRODUCTION_EDITOR", "Post-Production Editor"),
        4044 => ("REAL_DISTRIBUTION", "Distribution"),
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
        assert_eq!(
            decode_staff_position(67),
            ("ANIMATION_WORK".to_string(), "Animation Work".to_string())
        );
        assert_eq!(
            decode_staff_position(87),
            (
                "ANIMATION_PRODUCER".to_string(),
                "Animation Producer".to_string()
            )
        );
        assert_eq!(
            decode_staff_position(84),
            ("DESIGN_MANAGER".to_string(), "Design Manager".to_string())
        );
        assert_eq!(
            decode_staff_position(56),
            (
                "ASSISTANT_PRODUCTION_MANAGER".to_string(),
                "Assistant Production Manager".to_string()
            )
        );
        assert_eq!(
            decode_staff_position(42),
            ("PRODUCTION".to_string(), "Production".to_string())
        );
        assert_eq!(
            decode_staff_position(125),
            (
                "LITERARY_PRODUCER".to_string(),
                "Literary Producer".to_string()
            )
        );
        assert_eq!(decode_staff_position(1001).0, "DEVELOPER");
        assert_eq!(decode_staff_position(2001).0, "AUTHOR");
        assert_eq!(decode_staff_position(3001).0, "ARTIST");
        assert_eq!(decode_staff_position(4001).0, "CREATOR");
    }
}
