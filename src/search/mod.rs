use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use pinyin::ToPinyin;
use rusqlite::{Connection, OpenFlags};
use tantivy::collector::TopDocs;
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, BoostQuery, FuzzyTermQuery, Occur, Query, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, FAST, STORED, STRING,
};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{doc, DocAddress, Index, IndexReader, ReloadPolicy, Score, SegmentReader, Term};
use unicode_normalization::UnicodeNormalization;

use crate::db::archive::RawSearchMatch;
use crate::db::{
    fold_romaji_long_vowels, is_latin_text, normalize_search_text, romaji_name_query_variants,
};

pub const TANTIVY_SCHEMA_VERSION: &str = "tantivy-v1";
const READY_MARKER: &str = ".ready";
const CJK_NGRAM_TOKENIZER: &str = "cjk_ngram";
const LATIN_FOLD_TOKENIZER: &str = "latin_fold";

pub fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F // Hiragana
        | 0x30A0..=0x30FF // Katakana
        | 0x31F0..=0x31FF // Katakana phonetic extensions
        | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF // CJK Unified Ideographs
        | 0xF900..=0xFAFF // CJK Compatibility Ideographs
        | 0xAC00..=0xD7AF // Hangul Syllables
    )
}

pub fn is_han_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

/// Custom tokenizer producing CJK 2-grams + 1-grams (for index) and normalized ASCII/Latin words.
#[derive(Clone, Default)]
pub struct CjkNgramTokenizer {
    pub include_unigrams_for_multi: bool,
}

pub struct VecTokenStream {
    tokens: Vec<Token>,
    index: usize,
}

impl TokenStream for VecTokenStream {
    fn advance(&mut self) -> bool {
        if self.index < self.tokens.len() {
            self.index += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.tokens[self.index - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.index - 1]
    }
}

impl Tokenizer for CjkNgramTokenizer {
    type TokenStream<'a> = VecTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let tokens = tokenize_cjk_ngrams(text, self.include_unigrams_for_multi);
        VecTokenStream { tokens, index: 0 }
    }
}

pub fn tokenize_cjk_ngrams(text: &str, include_unigrams_for_multi: bool) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut pos = 0usize;
    let normalized: String = text.nfkc().flat_map(|c| c.to_lowercase()).collect();

    let mut cjk_run: Vec<char> = Vec::new();
    let flush_cjk = |run: &mut Vec<char>, tokens: &mut Vec<Token>, pos: &mut usize| {
        if run.is_empty() {
            return;
        }
        if run.len() == 1 {
            let s: String = run.iter().collect();
            tokens.push(Token {
                offset_from: 0,
                offset_to: s.len(),
                position: *pos,
                text: s,
                position_length: 1,
            });
            *pos += 1;
        } else {
            for win in run.windows(2) {
                let s: String = win.iter().collect();
                tokens.push(Token {
                    offset_from: 0,
                    offset_to: s.len(),
                    position: *pos,
                    text: s,
                    position_length: 1,
                });
                *pos += 1;
            }
            if include_unigrams_for_multi {
                for &ch in run.iter() {
                    let s = ch.to_string();
                    tokens.push(Token {
                        offset_from: 0,
                        offset_to: s.len(),
                        position: *pos,
                        text: s,
                        position_length: 1,
                    });
                    *pos += 1;
                }
            }
        }
        run.clear();
    };

    for ch in normalized.chars() {
        if is_cjk_char(ch) {
            cjk_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut tokens, &mut pos);
        }
    }
    flush_cjk(&mut cjk_run, &mut tokens, &mut pos);
    tokens
}

/// Custom tokenizer for Latin/Romaji words with NFKC + lowercase + long-vowel folding.
#[derive(Clone, Default)]
pub struct LatinFoldTokenizer;

impl Tokenizer for LatinFoldTokenizer {
    type TokenStream<'a> = VecTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        let mut tokens = Vec::new();
        let mut pos = 0usize;
        let normalized: String = text.nfkc().flat_map(|c| c.to_lowercase()).collect();
        let mut cur = String::new();

        let flush = |cur: &mut String, tokens: &mut Vec<Token>, pos: &mut usize| {
            if cur.is_empty() {
                return;
            }
            let folded = fold_romaji_long_vowels(cur);
            if !folded.is_empty() {
                tokens.push(Token {
                    offset_from: 0,
                    offset_to: folded.len(),
                    position: *pos,
                    text: folded,
                    position_length: 1,
                });
                *pos += 1;
            }
            cur.clear();
        };

        for ch in normalized.chars() {
            if ch.is_ascii_alphanumeric()
                || matches!(
                    ch,
                    'ā' | 'ī' | 'ū' | 'ē' | 'ō' | 'â' | 'î' | 'û' | 'ê' | 'ô'
                )
            {
                cur.push(ch);
            } else {
                flush(&mut cur, &mut tokens, &mut pos);
            }
        }
        flush(&mut cur, &mut tokens, &mut pos);
        VecTokenStream { tokens, index: 0 }
    }
}

/// Generate Chinese full pinyin and initial-letter variants for a title/name.
/// Also generates sub-segment and short suffix variants (e.g. "葬送的芙莉莲" -> "fulilian", "fll";
/// "电锯人" -> "dianjuren", "juren", "djr") so partial pinyin queries match effortlessly.
pub fn extract_pinyin_variants(input: &str) -> (Vec<String>, Vec<String>) {
    if !input.chars().any(is_han_char) {
        return (Vec::new(), Vec::new());
    }

    let mut full_set: HashSet<String> = HashSet::new();
    let mut init_set: HashSet<String> = HashSet::new();

    let mut add_segment = |seg: &str| {
        let mut syllables: Vec<String> = Vec::new();
        let mut inits = String::new();
        for ch in seg.chars() {
            if is_han_char(ch) {
                if let Some(py) = ch.to_pinyin() {
                    let plain = py.plain().to_ascii_lowercase();
                    if !plain.is_empty() {
                        if let Some(first) = plain.chars().next() {
                            inits.push(first);
                        }
                        syllables.push(plain);
                    }
                }
            }
        }
        if syllables.is_empty() {
            return;
        }
        let joined = syllables.concat();
        if joined.len() >= 2 {
            full_set.insert(joined);
        }
        if inits.len() >= 2 {
            init_set.insert(inits);
        }
        // For concise titles (3..=6 Han chars), also index suffix starting from 2nd char
        // so "juren" matches "电锯人" / "链锯人" and "lilian" matches "芙莉莲".
        if (3..=6).contains(&syllables.len()) {
            let suffix = syllables[1..].concat();
            if suffix.len() >= 4 {
                full_set.insert(suffix);
            }
            let suffix_init: String = syllables[1..]
                .iter()
                .filter_map(|s| s.chars().next())
                .collect();
            if suffix_init.len() >= 2 {
                init_set.insert(suffix_init);
            }
        }
    };

    // Whole title
    add_segment(input);

    // Split on common Chinese title delimiters ("的", "之", whitespace, punctuation)
    for part in input.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '的' | '之'
                    | '与'
                    | '和'
                    | '：'
                    | ':'
                    | '·'
                    | '・'
                    | '-'
                    | '—'
                    | '（'
                    | '）'
                    | '('
                    | ')'
                    | '「'
                    | '」'
                    | '『'
                    | '』'
                    | '!'
                    | '！'
                    | '?'
                    | '？'
                    | '/'
                    | '第'
            )
    }) {
        let han_count = part.chars().filter(|&c| is_han_char(c)).count();
        if han_count >= 2 && han_count < input.chars().filter(|&c| is_han_char(c)).count() {
            add_segment(part);
        }
    }

    (
        full_set.into_iter().collect(),
        init_set.into_iter().collect(),
    )
}

pub fn subject_popularity(rank: Option<i64>, score: Option<f64>, format: &str) -> f64 {
    let rank_part = match rank {
        Some(r) if r > 0 => 1.0 / (1.0 + ((r as f64) / 350.0).ln_1p()),
        _ => 0.14,
    };
    let format_bonus = match format.to_ascii_uppercase().as_str() {
        "TV" | "MOVIE" | "WEB" => 0.14,
        "OVA" => 0.06,
        _ => 0.0,
    };
    let score_bonus = match score {
        Some(s) if s > 5.5 => ((s - 5.5) / 4.5).clamp(0.0, 1.0) * 0.12,
        _ => 0.0,
    };
    (rank_part + format_bonus + score_bonus).clamp(0.05, 1.0)
}

#[derive(Clone)]
struct SearchFields {
    aks_id: Field,
    entity_type: Field,
    media_type: Field,
    popularity: Field,
    exact_terms: Field,
    cjk_ngram: Field,
    latin_text: Field,
    pinyin_raw: Field,
    pinyin_initials: Field,
}

fn build_schema() -> (Schema, SearchFields) {
    let mut builder = Schema::builder();

    let aks_id = builder.add_text_field("aks_id", STRING | STORED);
    let entity_type = builder.add_text_field("entity_type", STRING | STORED);
    let media_type = builder.add_text_field("media_type", STRING | STORED);
    let popularity = builder.add_f64_field("popularity", FAST | STORED);
    let exact_terms = builder.add_text_field("exact_terms", STRING);

    let cjk_indexing = TextFieldIndexing::default()
        .set_tokenizer(CJK_NGRAM_TOKENIZER)
        .set_index_option(IndexRecordOption::WithFreqs);
    let cjk_ngram = builder.add_text_field(
        "cjk_ngram",
        TextOptions::default().set_indexing_options(cjk_indexing),
    );

    let latin_indexing = TextFieldIndexing::default()
        .set_tokenizer(LATIN_FOLD_TOKENIZER)
        .set_index_option(IndexRecordOption::WithFreqs);
    let latin_text = builder.add_text_field(
        "latin_text",
        TextOptions::default().set_indexing_options(latin_indexing),
    );

    let pinyin_raw = builder.add_text_field("pinyin_raw", STRING);
    let pinyin_initials = builder.add_text_field("pinyin_initials", STRING);

    let schema = builder.build();
    let fields = SearchFields {
        aks_id,
        entity_type,
        media_type,
        popularity,
        exact_terms,
        cjk_ngram,
        latin_text,
        pinyin_raw,
        pinyin_initials,
    };
    (schema, fields)
}

fn register_tokenizers(index: &Index) {
    index.tokenizers().register(
        CJK_NGRAM_TOKENIZER,
        CjkNgramTokenizer {
            include_unigrams_for_multi: true,
        },
    );
    index
        .tokenizers()
        .register(LATIN_FOLD_TOKENIZER, LatinFoldTokenizer);
}

pub struct TantivySearchIndex {
    pub dir: PathBuf,
    _index: Index,
    reader: IndexReader,
    fields: SearchFields,
}

impl TantivySearchIndex {
    /// Open an existing ready Tantivy index on disk, or build it from `archive_db_path` atomically.
    pub fn open_or_build(archive_db_path: &Path, index_dir: &Path) -> Result<Self> {
        let marker = index_dir.join(READY_MARKER);
        if marker.is_file() {
            if let Ok(ver) = std::fs::read_to_string(&marker) {
                if ver.trim() == TANTIVY_SCHEMA_VERSION {
                    if let Ok(opened) = Self::open_existing(index_dir) {
                        return Ok(opened);
                    }
                }
            }
        }
        Self::build_from_archive(archive_db_path, index_dir)
    }

    pub fn open_existing(index_dir: &Path) -> Result<Self> {
        let (_schema, fields) = build_schema();
        let mmap = MmapDirectory::open(index_dir)
            .with_context(|| format!("Failed to open Tantivy dir {}", index_dir.display()))?;
        let index = Index::open(mmap)?;
        register_tokenizers(&index);
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        // Resolve fields from opened schema to stay resilient
        let s = index.schema();
        let fields = SearchFields {
            aks_id: s.get_field("aks_id").unwrap_or(fields.aks_id),
            entity_type: s.get_field("entity_type").unwrap_or(fields.entity_type),
            media_type: s.get_field("media_type").unwrap_or(fields.media_type),
            popularity: s.get_field("popularity").unwrap_or(fields.popularity),
            exact_terms: s.get_field("exact_terms").unwrap_or(fields.exact_terms),
            cjk_ngram: s.get_field("cjk_ngram").unwrap_or(fields.cjk_ngram),
            latin_text: s.get_field("latin_text").unwrap_or(fields.latin_text),
            pinyin_raw: s.get_field("pinyin_raw").unwrap_or(fields.pinyin_raw),
            pinyin_initials: s
                .get_field("pinyin_initials")
                .unwrap_or(fields.pinyin_initials),
        };
        Ok(Self {
            dir: index_dir.to_path_buf(),
            _index: index,
            reader,
            fields,
        })
    }

    pub fn build_from_archive(archive_db_path: &Path, target_dir: &Path) -> Result<Self> {
        let started = std::time::Instant::now();
        let parent = target_dir
            .parent()
            .context("Tantivy target dir has no parent")?;
        std::fs::create_dir_all(parent)?;

        let tmp_dir = parent.join(format!("tantivy-build-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp_dir)?;

        let build_res = (|| -> Result<usize> {
            let (schema, fields) = build_schema();
            let mmap = MmapDirectory::open(&tmp_dir)?;
            let index = Index::create_in_dir(&tmp_dir, schema.clone())
                .or_else(|_| Index::open_or_create(mmap, schema))?;
            register_tokenizers(&index);

            // Keep indexing heap modest (~32 MB) so small cloud VMs never OOM.
            let mut writer = index.writer_with_num_threads(1, 32_000_000)?;
            let conn = Connection::open_with_flags(
                archive_db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;

            let mut total_docs = 0usize;

            // 1. Precompute person & character anime popularity counts in 2 fast SQL aggregations
            let mut person_pop: std::collections::HashMap<i64, u32> =
                std::collections::HashMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT sp.person_bgm_id, COUNT(*)
                     FROM subject_persons sp
                     JOIN subjects s ON s.bgm_id = sp.subject_bgm_id
                     WHERE s.media_type = 'ANIME'
                     GROUP BY sp.person_bgm_id",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?;
                for row in rows {
                    let (pid, cnt) = row?;
                    *person_pop.entry(pid).or_insert(0) += cnt;
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT pc.person_bgm_id, COUNT(*)
                 FROM person_characters pc
                 JOIN subjects s ON s.bgm_id = pc.subject_bgm_id
                 WHERE s.media_type = 'ANIME'
                 GROUP BY pc.person_bgm_id",
            ) {
                if let Ok(rows) =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))
                {
                    for row in rows.flatten() {
                        *person_pop.entry(row.0).or_insert(0) += row.1 * 2;
                    }
                }
            }

            let mut char_pop: std::collections::HashMap<i64, u32> =
                std::collections::HashMap::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT sc.character_bgm_id, SUM(CASE WHEN sc.role_type_code = 1 THEN 3 ELSE 1 END)
                     FROM subject_characters sc
                     JOIN subjects s ON s.bgm_id = sc.subject_bgm_id
                     WHERE s.media_type = 'ANIME'
                     GROUP BY sc.character_bgm_id",
                )?;
                let rows =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, u32>(1)?)))?;
                for row in rows {
                    let (cid, weight) = row?;
                    char_pop.insert(cid, weight);
                }
            }

            // 2. Index SUBJECTS
            {
                let mut stmt = conn.prepare(
                    "SELECT aks_id, media_type, format, name, name_cn, name_en, aliases_json, rank, score
                     FROM subjects",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, Option<f64>>(8)?,
                    ))
                })?;
                for row in rows {
                    let (
                        aks_id,
                        media_type,
                        format,
                        name,
                        name_cn,
                        name_en,
                        aliases_json,
                        rank,
                        score,
                    ) = row?;
                    let aliases: Vec<String> =
                        serde_json::from_str(&aliases_json).unwrap_or_default();
                    let pop = subject_popularity(rank, score, &format);
                    let mut all_names = Vec::with_capacity(3 + aliases.len());
                    all_names.push(name);
                    if let Some(cn) = name_cn.filter(|s| !s.is_empty()) {
                        all_names.push(cn);
                    }
                    if let Some(en) = name_en.filter(|s| !s.is_empty()) {
                        all_names.push(en);
                    }
                    all_names.extend(aliases);

                    let d = build_entity_doc(
                        &fields,
                        &aks_id,
                        "SUBJECT",
                        &media_type,
                        pop,
                        &all_names,
                        false,
                    );
                    writer.add_document(d)?;
                    total_docs += 1;
                }
            }

            // 3. Index PERSONS
            {
                let mut stmt = conn
                    .prepare("SELECT aks_id, bgm_id, name, name_cn, aliases_json FROM persons")?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?;
                for row in rows {
                    let (aks_id, bgm_id, name, name_cn, aliases_json) = row?;
                    let aliases: Vec<String> =
                        serde_json::from_str(&aliases_json).unwrap_or_default();
                    let cnt = *person_pop.get(&bgm_id).unwrap_or(&0) as f64;
                    let pop = if cnt > 0.0 {
                        (cnt.ln_1p() / 5.2).clamp(0.10, 1.0)
                    } else {
                        0.05
                    };
                    let mut all_names = Vec::with_capacity(2 + aliases.len());
                    all_names.push(name);
                    if let Some(cn) = name_cn.filter(|s| !s.is_empty()) {
                        all_names.push(cn);
                    }
                    all_names.extend(aliases);

                    let d = build_entity_doc(&fields, &aks_id, "PERSON", "", pop, &all_names, true);
                    writer.add_document(d)?;
                    total_docs += 1;
                }
            }

            // 4. Index CHARACTERS
            {
                let mut stmt = conn.prepare(
                    "SELECT aks_id, bgm_id, name, name_cn, aliases_json FROM characters",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })?;
                for row in rows {
                    let (aks_id, bgm_id, name, name_cn, aliases_json) = row?;
                    let aliases: Vec<String> =
                        serde_json::from_str(&aliases_json).unwrap_or_default();
                    let weight = *char_pop.get(&bgm_id).unwrap_or(&0) as f64;
                    let pop = if weight > 0.0 {
                        (weight.ln_1p() / 4.2).clamp(0.10, 1.0)
                    } else {
                        0.05
                    };
                    let mut all_names = Vec::with_capacity(2 + aliases.len());
                    all_names.push(name);
                    if let Some(cn) = name_cn.filter(|s| !s.is_empty()) {
                        all_names.push(cn);
                    }
                    all_names.extend(aliases);

                    let d =
                        build_entity_doc(&fields, &aks_id, "CHARACTER", "", pop, &all_names, true);
                    writer.add_document(d)?;
                    total_docs += 1;
                }
            }

            // 5. Index ARCHIVE WORKS
            if let Ok(mut stmt) = conn.prepare(
                "SELECT aks_work_id, name, name_cn, name_en, aliases_json, member_count FROM archive_works",
            ) {
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })?;
                for row in rows {
                    let (work_id, name, name_cn, name_en, aliases_json, members) = row?;
                    let aliases: Vec<String> =
                        serde_json::from_str(&aliases_json).unwrap_or_default();
                    let pop = ((members.max(1) as f64).ln_1p() / 3.5).clamp(0.15, 0.95);
                    let mut all_names = Vec::with_capacity(3 + aliases.len());
                    all_names.push(name);
                    if let Some(cn) = name_cn.filter(|s| !s.is_empty()) {
                        all_names.push(cn);
                    }
                    if let Some(en) = name_en.filter(|s| !s.is_empty()) {
                        all_names.push(en);
                    }
                    all_names.extend(aliases);

                    let d = build_entity_doc(
                        &fields,
                        &work_id,
                        "WORK",
                        "",
                        pop,
                        &all_names,
                        false,
                    );
                    writer.add_document(d)?;
                    total_docs += 1;
                }
            }

            writer.commit()?;
            writer.wait_merging_threads()?;
            std::fs::write(tmp_dir.join(READY_MARKER), TANTIVY_SCHEMA_VERSION)?;
            Ok(total_docs)
        })();

        match build_res {
            Ok(total_docs) => {
                if target_dir.exists() {
                    let _ = std::fs::remove_dir_all(target_dir);
                }
                std::fs::rename(&tmp_dir, target_dir)?;
                tracing::info!(
                    docs = total_docs,
                    elapsed_ms = started.elapsed().as_millis(),
                    dir = %target_dir.display(),
                    "Built embedded Tantivy search index"
                );
                Self::open_existing(target_dir)
            }
            Err(err) => {
                let _ = std::fs::remove_dir_all(&tmp_dir);
                Err(err)
            }
        }
    }

    /// Execute a millisecond-level Tantivy search with CJK 2-grams, Pinyin full+initials,
    /// fuzzy typo tolerance, entity/media filtering, and popularity-weighted scoring.
    pub fn search(
        &self,
        raw_query: &str,
        entity_types: &[String],
        media_types: &[String],
        limit: usize,
    ) -> Result<Vec<RawSearchMatch>> {
        let trimmed = raw_query.trim();
        let norm = normalize_search_text(trimmed);
        if norm.is_empty() {
            return Ok(Vec::new());
        }

        let mut text_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();

        // 1. Exact normalized match (highest boost)
        text_clauses.push((
            Occur::Should,
            Box::new(BoostQuery::new(
                Box::new(TermQuery::new(
                    Term::from_field_text(self.fields.exact_terms, &norm),
                    IndexRecordOption::Basic,
                )),
                14.0,
            )),
        ));

        let has_cjk = trimmed.chars().any(is_cjk_char);
        let is_pure_latin = is_latin_text(trimmed);

        // 2. CJK 2-gram (or 1-gram for 1-char queries) clause
        if has_cjk {
            let query_tokens = tokenize_cjk_ngrams(trimmed, false);
            if !query_tokens.is_empty() {
                let must_ngrams: Vec<(Occur, Box<dyn Query>)> = query_tokens
                    .iter()
                    .map(|t| {
                        (
                            Occur::Must,
                            Box::new(TermQuery::new(
                                Term::from_field_text(self.fields.cjk_ngram, &t.text),
                                IndexRecordOption::WithFreqs,
                            )) as Box<dyn Query>,
                        )
                    })
                    .collect();
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(BooleanQuery::new(must_ngrams)),
                        6.0,
                    )),
                ));

                // Also allow partial bigram overlap for longer CJK queries (>= 4 bigrams)
                // so slight title wording differences (e.g. "第二季" vs "第2季") still match.
                if query_tokens.len() >= 4 {
                    let should_ngrams: Vec<(Occur, Box<dyn Query>)> = query_tokens
                        .iter()
                        .map(|t| {
                            (
                                Occur::Should,
                                Box::new(TermQuery::new(
                                    Term::from_field_text(self.fields.cjk_ngram, &t.text),
                                    IndexRecordOption::WithFreqs,
                                )) as Box<dyn Query>,
                            )
                        })
                        .collect();
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(BooleanQuery::new(should_ngrams)),
                            0.8,
                        )),
                    ));
                }
            }

            // Bridge Traditional <-> Simplified Chinese automatically via Pinyin!
            // e.g. "電鋸人" -> "dianjuren" matches Simplified "电锯人"
            let (py_full, _) = extract_pinyin_variants(trimmed);
            for py in py_full.into_iter().take(2) {
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.pinyin_raw, &py),
                            IndexRecordOption::Basic,
                        )),
                        5.0,
                    )),
                ));
            }
        }

        // 3. Latin / English / Romaji / Pinyin queries
        let folded_latin = fold_romaji_long_vowels(&norm);
        let latin_words: Vec<String> = trimmed
            .nfkc()
            .flat_map(|c| c.to_lowercase())
            .collect::<String>()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(fold_romaji_long_vowels)
            .filter(|w| !w.is_empty())
            .collect();

        if !latin_words.is_empty() {
            // 3A. Exact / Prefix match on Latin tokens (e.g. "chainsaw man", "mappa", "frieren")
            if latin_words.len() == 1 {
                let w = &latin_words[0];
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.latin_text, w),
                            IndexRecordOption::WithFreqs,
                        )),
                        6.0,
                    )),
                ));
                if w.len() >= 2 {
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(FuzzyTermQuery::new_prefix(
                                Term::from_field_text(self.fields.latin_text, w),
                                0,
                                true,
                            )),
                            4.0,
                        )),
                    ));
                }
                if w.len() >= 4 {
                    let dist = if w.len() >= 7 { 2 } else { 1 };
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(FuzzyTermQuery::new(
                                Term::from_field_text(self.fields.latin_text, w),
                                dist,
                                true,
                            )),
                            1.8,
                        )),
                    ));
                }
            } else {
                // Multi-word Latin query: require all words (with prefix/fuzzy on last word)
                let mut word_musts: Vec<(Occur, Box<dyn Query>)> = Vec::new();
                for (idx, w) in latin_words.iter().enumerate() {
                    let is_last = idx + 1 == latin_words.len();
                    let mut per_word: Vec<(Occur, Box<dyn Query>)> = vec![(
                        Occur::Should,
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.latin_text, w),
                            IndexRecordOption::WithFreqs,
                        )),
                    )];
                    if is_last && w.len() >= 2 {
                        per_word.push((
                            Occur::Should,
                            Box::new(FuzzyTermQuery::new_prefix(
                                Term::from_field_text(self.fields.latin_text, w),
                                0,
                                true,
                            )),
                        ));
                    }
                    if w.len() >= 4 {
                        per_word.push((
                            Occur::Should,
                            Box::new(FuzzyTermQuery::new(
                                Term::from_field_text(self.fields.latin_text, w),
                                1,
                                true,
                            )),
                        ));
                    }
                    word_musts.push((Occur::Must, Box::new(BooleanQuery::new(per_word))));
                }
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(BooleanQuery::new(word_musts)),
                        6.5,
                    )),
                ));
            }

            // 3B. Romaji 2-word reversed variants ("Mai Sakurajima" -> "sakurajimamai")
            for (variant, weight) in romaji_name_query_variants(trimmed) {
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.exact_terms, &variant),
                            IndexRecordOption::Basic,
                        )),
                        10.0 * weight as f32,
                    )),
                ));
            }

            // 3C. Pinyin full + prefix + typo tolerance (for pure ASCII/Latin queries)
            if is_pure_latin && folded_latin.len() >= 2 {
                // Exact full pinyin match (e.g. "dianjuren", "fulilian")
                text_clauses.push((
                    Occur::Should,
                    Box::new(BoostQuery::new(
                        Box::new(TermQuery::new(
                            Term::from_field_text(self.fields.pinyin_raw, &norm),
                            IndexRecordOption::Basic,
                        )),
                        9.0,
                    )),
                ));

                // Prefix full pinyin match (e.g. "dianju" -> "dianjuren")
                if norm.len() >= 3 {
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(FuzzyTermQuery::new_prefix(
                                Term::from_field_text(self.fields.pinyin_raw, &norm),
                                0,
                                true,
                            )),
                            5.5,
                        )),
                    ));
                }

                // Fuzzy typo-tolerant pinyin match (e.g. "fulilin" -> "fulilian", "dianjur" -> "dianjuren")
                if norm.len() >= 5 {
                    let dist = if norm.len() >= 8 { 2 } else { 1 };
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(FuzzyTermQuery::new_prefix(
                                Term::from_field_text(self.fields.pinyin_raw, &norm),
                                dist,
                                true,
                            )),
                            2.2,
                        )),
                    ));
                }

                // Pinyin initials exact + prefix match (e.g. "djr", "ljr", "fll", "zsdfll")
                if (2..=8).contains(&norm.len()) {
                    text_clauses.push((
                        Occur::Should,
                        Box::new(BoostQuery::new(
                            Box::new(TermQuery::new(
                                Term::from_field_text(self.fields.pinyin_initials, &norm),
                                IndexRecordOption::Basic,
                            )),
                            7.0,
                        )),
                    ));
                    if norm.len() >= 2 {
                        text_clauses.push((
                            Occur::Should,
                            Box::new(BoostQuery::new(
                                Box::new(FuzzyTermQuery::new_prefix(
                                    Term::from_field_text(self.fields.pinyin_initials, &norm),
                                    0,
                                    true,
                                )),
                                3.8,
                            )),
                        ));
                    }
                }
            }
        }

        if text_clauses.is_empty() {
            return Ok(Vec::new());
        }

        let mut root_clauses: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, Box::new(BooleanQuery::new(text_clauses)))];

        // 4. Entity type + Media type filter directly inside Tantivy!
        // Note: media_types only applies to SUBJECT documents (PERSON/CHARACTER/WORK have media_type = "").
        let allowed_entities: Vec<String> = if entity_types.is_empty() {
            vec![
                "SUBJECT".to_string(),
                "PERSON".to_string(),
                "CHARACTER".to_string(),
                "WORK".to_string(),
            ]
        } else {
            entity_types
                .iter()
                .map(|s| s.to_ascii_uppercase())
                .collect()
        };

        let mut scope_clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for et in &allowed_entities {
            if et == "SUBJECT" && !media_types.is_empty() {
                let mt_clauses: Vec<(Occur, Box<dyn Query>)> = media_types
                    .iter()
                    .map(|mt| {
                        (
                            Occur::Should,
                            Box::new(TermQuery::new(
                                Term::from_field_text(
                                    self.fields.media_type,
                                    &mt.to_ascii_uppercase(),
                                ),
                                IndexRecordOption::Basic,
                            )) as Box<dyn Query>,
                        )
                    })
                    .collect();
                scope_clauses.push((
                    Occur::Should,
                    Box::new(BooleanQuery::new(vec![
                        (
                            Occur::Must,
                            Box::new(TermQuery::new(
                                Term::from_field_text(self.fields.entity_type, "SUBJECT"),
                                IndexRecordOption::Basic,
                            )),
                        ),
                        (Occur::Must, Box::new(BooleanQuery::new(mt_clauses))),
                    ])),
                ));
            } else {
                scope_clauses.push((
                    Occur::Should,
                    Box::new(TermQuery::new(
                        Term::from_field_text(self.fields.entity_type, et),
                        IndexRecordOption::Basic,
                    )),
                ));
            }
        }
        if !scope_clauses.is_empty() {
            root_clauses.push((Occur::Must, Box::new(BooleanQuery::new(scope_clauses))));
        }

        let final_query = BooleanQuery::new(root_clauses);
        let searcher = self.reader.searcher();
        let fetch_k = (limit * 2).max(20);

        let collector =
            TopDocs::with_limit(fetch_k).tweak_score(move |segment_reader: &SegmentReader| {
                let pop_col = segment_reader.fast_fields().f64("popularity").ok();
                move |doc_id: tantivy::DocId, original_score: Score| -> Score {
                    let pop = pop_col
                        .as_ref()
                        .and_then(|c| c.first(doc_id))
                        .unwrap_or(0.15) as f32;
                    // Blend BM25 relevance with entity popularity so mainstream TV/Movie works & top studios/CVs rank first
                    original_score * (1.0 + 1.35 * pop)
                }
            });

        let top_docs: Vec<(Score, DocAddress)> = searcher.search(&final_query, &collector)?;
        let max_score = top_docs.first().map(|(s, _)| *s).unwrap_or(1.0).max(1e-6);

        let mut seen: HashSet<(String, String)> = HashSet::new();
        let mut out = Vec::with_capacity(limit);

        for (raw_score, doc_addr) in top_docs {
            let retrieved: tantivy::TantivyDocument = searcher.doc(doc_addr)?;
            let aks_id = retrieved
                .get_first(self.fields.aks_id)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let entity_type = retrieved
                .get_first(self.fields.entity_type)
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            if aks_id.is_empty() || entity_type.is_empty() {
                continue;
            }
            if !seen.insert((entity_type.clone(), aks_id.clone())) {
                continue;
            }
            let normalized_score = ((raw_score / max_score) as f64).clamp(0.1, 1.0);
            out.push(RawSearchMatch {
                entity_type,
                aks_id,
                score: normalized_score,
            });
            if out.len() >= limit {
                break;
            }
        }

        Ok(out)
    }
}

fn build_entity_doc(
    fields: &SearchFields,
    aks_id: &str,
    entity_type: &str,
    media_type: &str,
    popularity: f64,
    names: &[String],
    include_romaji_variants: bool,
) -> tantivy::TantivyDocument {
    let mut d = doc!(
        fields.aks_id => aks_id,
        fields.entity_type => entity_type,
        fields.media_type => media_type,
        fields.popularity => popularity,
    );

    let mut seen_exact: HashSet<String> = HashSet::new();
    let mut seen_py_full: HashSet<String> = HashSet::new();
    let mut seen_py_init: HashSet<String> = HashSet::new();

    for raw in names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_search_text(trimmed);
        if !norm.is_empty() && seen_exact.insert(norm.clone()) {
            d.add_text(fields.exact_terms, &norm);
        }
        if include_romaji_variants {
            for (variant, _) in romaji_name_query_variants(trimmed) {
                if seen_exact.insert(variant.clone()) {
                    d.add_text(fields.exact_terms, &variant);
                }
            }
        }
        if trimmed.chars().any(is_cjk_char) {
            d.add_text(fields.cjk_ngram, trimmed);
        }
        if trimmed.chars().any(|c| c.is_ascii_alphanumeric()) {
            d.add_text(fields.latin_text, trimmed);
        }

        let (py_fulls, py_inits) = extract_pinyin_variants(trimmed);
        for py in py_fulls {
            if seen_py_full.insert(py.clone()) {
                d.add_text(fields.pinyin_raw, &py);
            }
        }
        for ini in py_inits {
            if seen_py_init.insert(ini.clone()) {
                d.add_text(fields.pinyin_initials, &ini);
            }
        }
    }

    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::archive::ARCHIVE_SCHEMA_SQL;
    use tempfile::TempDir;

    fn build_fixture_archive(dir: &Path) -> PathBuf {
        let db_path = dir.join("archive.db");
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(ARCHIVE_SCHEMA_SQL).unwrap();

        // Insert subjects: Chainsaw Man TV, Chainsaw Man Reze Movie, Chainsaw Man Manga (BOOK), Frieren TV
        conn.execute(
            "INSERT INTO subjects (aks_id, bgm_id, media_type_code, media_type, platform_code, format, name, name_cn, name_en, aliases_json, air_date, total_episodes, score, rank, nsfw, tags_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, '[]')",
            rusqlite::params![
                "aks_subj_csm_tv", 321885, 2, "ANIME", 1, "TV",
                "チェンソーマン", "链锯人", "Chainsaw Man",
                r#"["电锯人","鋸人"]"#, "2022-10-12", 12, 7.6, 185
            ],
        ).unwrap();
        conn.execute(
            "INSERT INTO subjects (aks_id, bgm_id, media_type_code, media_type, platform_code, format, name, name_cn, name_en, aliases_json, air_date, total_episodes, score, rank, nsfw, tags_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, '[]')",
            rusqlite::params![
                "aks_subj_csm_reze", 470052, 2, "ANIME", 3, "MOVIE",
                "劇場版 チェンソーマン レゼ篇", "链锯人 蕾塞篇", "Chainsaw Man - The Movie: Reze Arc",
                r#"["电锯人 蕾塞篇"]"#, "2025-09-19", 1, 8.2, 90
            ],
        ).unwrap();
        conn.execute(
            "INSERT INTO subjects (aks_id, bgm_id, media_type_code, media_type, platform_code, format, name, name_cn, name_en, aliases_json, air_date, total_episodes, score, rank, nsfw, tags_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, '[]')",
            rusqlite::params![
                "aks_subj_csm_manga", 267615, 1, "BOOK", 1001, "COMIC",
                "チェンソーマン", "链锯人", "Chainsaw Man",
                r#"["电锯人"]"#, "2018-12-03", 0, 8.1, 120
            ],
        ).unwrap();
        conn.execute(
            "INSERT INTO subjects (aks_id, bgm_id, media_type_code, media_type, platform_code, format, name, name_cn, name_en, aliases_json, air_date, total_episodes, score, rank, nsfw, tags_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 0, '[]')",
            rusqlite::params![
                "aks_subj_frieren", 400602, 2, "ANIME", 1, "TV",
                "葬送のフリーレン", "葬送的芙莉莲", "Frieren: Beyond Journey's End",
                r#"["芙莉莲"]"#, "2023-09-29", 28, 8.6, 8
            ],
        ).unwrap();

        // Insert person (MAPPA) & character (Frieren)
        conn.execute(
            "INSERT INTO persons (aks_id, bgm_id, person_type_code, kind, name, name_cn, aliases_json, careers_json)
             VALUES ('aks_person_mappa', 7357, 2, 'COMPANY', 'MAPPA', 'MAPPA', '[\"马趴\"]', '[\"producer\"]')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO characters (aks_id, bgm_id, role_code, name, name_cn, aliases_json)
             VALUES ('aks_char_frieren', 88101, 1, 'フリーレン', '芙莉莲', '[\"Frieren\"]')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO subject_persons (subject_bgm_id, person_bgm_id, position_code) VALUES (321885, 7357, 1)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO subject_characters (subject_bgm_id, character_bgm_id, role_type_code) VALUES (400602, 88101, 1)",
            [],
        ).unwrap();

        db_path
    }

    #[test]
    fn test_tantivy_cjk_2gram_pinyin_initials_typo_and_media_filter() {
        let tmp = TempDir::new().unwrap();
        let db_path = build_fixture_archive(tmp.path());
        let idx_dir = tmp.path().join("tantivy_v1");

        let index = TantivySearchIndex::open_or_build(&db_path, &idx_dir).unwrap();

        // 1. 2-char CJK substring "锯人" MUST find BOTH Chainsaw Man ANIME (and exclude manga BOOK)
        let hits = index
            .search("锯人", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        let ids: Vec<&str> = hits.iter().map(|h| h.aks_id.as_str()).collect();
        assert!(
            ids.contains(&"aks_subj_csm_tv"),
            "expected CSM TV, got {ids:?}"
        );
        assert!(
            ids.contains(&"aks_subj_csm_reze"),
            "expected CSM Reze movie, got {ids:?}"
        );
        assert!(
            !ids.contains(&"aks_subj_csm_manga"),
            "BOOK must be filtered out"
        );

        // 2. Traditional Chinese "電鋸人" bridges to Simplified "电锯人"
        let trad_hits = index
            .search("電鋸人", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert!(trad_hits.iter().any(|h| h.aks_id == "aks_subj_csm_tv"));

        // 3. Pinyin full & prefix ("dianjuren", "lianju", "fulilian")
        let py_hits = index
            .search("dianju", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert!(py_hits.iter().any(|h| h.aks_id == "aks_subj_csm_tv"));

        let fll_py = index
            .search("fulilian", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert_eq!(
            fll_py.first().map(|h| h.aks_id.as_str()),
            Some("aks_subj_frieren")
        );

        // 4. Pinyin initials ("djr", "ljr", "fll")
        let init_hits = index
            .search("djr", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert!(init_hits.iter().any(|h| h.aks_id == "aks_subj_csm_tv"));

        let fll_init = index
            .search("fll", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert_eq!(
            fll_init.first().map(|h| h.aks_id.as_str()),
            Some("aks_subj_frieren")
        );

        // 5. Typo tolerance ("fulilin" -> "fulilian", "freiren" -> "frieren")
        let typo_py = index
            .search("fulilin", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert_eq!(
            typo_py.first().map(|h| h.aks_id.as_str()),
            Some("aks_subj_frieren")
        );

        let typo_en = index
            .search("freiren", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert_eq!(
            typo_en.first().map(|h| h.aks_id.as_str()),
            Some("aks_subj_frieren")
        );

        // 6. Person & Character matching alongside ANIME media_type filter
        let person_hits = index
            .search(
                "mappa",
                &["SUBJECT".into(), "PERSON".into()],
                &["ANIME".into()],
                10,
            )
            .unwrap();
        assert!(person_hits.iter().any(|h| h.aks_id == "aks_person_mappa"));

        // 7. Re-opening persisted index from disk succeeds instantly without rebuilding
        let reopened = TantivySearchIndex::open_or_build(&db_path, &idx_dir).unwrap();
        let hits2 = reopened
            .search("锯人", &["SUBJECT".into()], &["ANIME".into()], 10)
            .unwrap();
        assert_eq!(hits2.len(), 2);
    }
}
