use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use chrono::{Duration, Utc};

use crate::bangumi::codetables::is_strong_work_relation;
use crate::config::{AppConfig, SnapshotSourceMode};
use crate::db::registry::{RegistryStore, ScheduleOverlayEntry};
use crate::error::{AksError, AksResult};
use crate::identity::{
    aks_episode_id_from_bgm, aks_subject_id_from_bgm, aks_work_id, decode_legacy_bgm_id,
    encode_legacy_bgm_id,
};
use crate::models::{
    build_external_url, AnimeScheduleRequest, AnimeScheduleResponse, AppliedScheduleFilters,
    BatchSubjectsRequest, BatchSubjectsResponse, Capabilities, Character, EntityCounts, Episode,
    EpisodesResponse, ExternalRef, Freshness, IngestStatusResponse, LocalizedNames, MappingStatus,
    Page, Person, PersonCapabilities, PinCharacterPrimaryWorkRequest,
    PinCharacterPrimaryWorkResponse, ProposeWorksRequest, ProposeWorksResponse, ReadyResponse,
    ResolveExternalRequest, ResolveExternalResponse, ResolvedExternalItem, ResponseMeta,
    ScheduleItem, ScheduleSyncResponse, SearchHit, SearchRequest, SearchResponse, StatusResponse,
    Subject, SubjectSummary, SyncSubjectRequest, SyncSubjectResponse, UpsertMappingRequest,
    UpsertMappingResponse, UpsertWorkRequest, Work, WorkMember, WorkProposal, WorkProposalMember,
    WorkSummary,
};
use crate::providers::bangumi::BangumiLiveClient;
use crate::providers::mal::JikanLiveClient;
use crate::providers::matcher::{match_mal_for_subject, match_tmdb_for_subject};
use crate::providers::tmdb::TmdbLiveClient;
use crate::schedule::{
    compute_broadcast_info, current_season, date_window_for_seasons, is_legacy_year_only_tba,
    matches_schedule_query, next_season, normalize_schedule_query,
    reconcile_broadcast_and_episodes, BroadcastComputeInput,
};
use crate::snapshot::manager::SnapshotManager;

pub struct AksService {
    pub config: AppConfig,
    pub snapshots: Arc<SnapshotManager>,
    pub registry: Arc<dyn RegistryStore>,
    pub bgm: BangumiLiveClient,
    pub tmdb: TmdbLiveClient,
    pub jikan: JikanLiveClient,
}

impl AksService {
    pub fn new(
        config: AppConfig,
        snapshots: Arc<SnapshotManager>,
        registry: Arc<dyn RegistryStore>,
    ) -> Self {
        let bgm = BangumiLiveClient::new(&config.providers);
        let tmdb = TmdbLiveClient::new(&config.providers);
        let jikan = JikanLiveClient::new(&config.providers);
        Self {
            config,
            snapshots,
            registry,
            bgm,
            tmdb,
            jikan,
        }
    }

    pub async fn ready(&self) -> ReadyResponse {
        let active_version = self.snapshots.active_version().await;
        let archive_ok = active_version.is_some();
        let registry_ok = self.registry.health_check().await.unwrap_or(false);
        let mut providers = vec!["bangumi".to_string(), "jikan".to_string()];
        if self.tmdb.is_enabled() {
            providers.push("tmdb".to_string());
        }
        ReadyResponse {
            ready: archive_ok && registry_ok,
            active_version,
            archive_ok,
            registry_ok,
            providers_configured: providers,
        }
    }

    pub async fn status(&self) -> AksResult<StatusResponse> {
        let archive = self.snapshots.current().await;
        let external_refs = self.registry.count_external_refs().await.unwrap_or(0);
        let history = self
            .registry
            .list_ingest_history(1)
            .await
            .unwrap_or_default();
        let last_archive_sync_at = history.first().and_then(|h| {
            h.completed_at
                .clone()
                .or_else(|| Some(h.started_at.clone()))
        });
        let (active_version, counts, pc_avail) = match &archive {
            Some(arc) => (
                Some(arc.version.clone()),
                EntityCounts {
                    works: arc.counts.works,
                    subjects: arc.counts.subjects,
                    episodes: arc.counts.episodes,
                    persons: arc.counts.persons,
                    characters: arc.counts.characters,
                    subject_relations: arc.counts.subject_relations,
                    subject_persons: arc.counts.subject_persons,
                    subject_characters: arc.counts.subject_characters,
                    person_characters: arc.counts.person_characters,
                    community_mappings: arc.counts.community_mappings,
                    external_refs,
                },
                arc.person_characters_available,
            ),
            None => (
                None,
                EntityCounts {
                    external_refs,
                    ..Default::default()
                },
                false,
            ),
        };
        Ok(StatusResponse {
            service: "anime-knowledge-service".to_string(),
            active_version,
            snapshot_source: match self.config.snapshot_source {
                SnapshotSourceMode::Local => "local".to_string(),
                SnapshotSourceMode::R2 => "r2".to_string(),
            },
            registry_backend: self.registry.backend_name().to_string(),
            counts,
            last_archive_sync_at,
            capabilities: Capabilities {
                person_characters_available: pc_avail,
                live_bangumi_enabled: true,
                live_tmdb_enabled: self.tmdb.is_enabled(),
                live_jikan_enabled: true,
                r2_enabled: self.snapshots.r2.is_some(),
            },
        })
    }

    pub async fn ingest_status(&self) -> AksResult<IngestStatusResponse> {
        let active_version = self.snapshots.active_version().await;
        let history = self.registry.list_ingest_history(25).await?;
        Ok(IngestStatusResponse {
            active_version,
            history,
        })
    }

    fn meta(
        &self,
        version: Option<String>,
        freshness: Freshness,
        redirected_from: Option<String>,
        warnings: Vec<String>,
    ) -> ResponseMeta {
        ResponseMeta {
            knowledge_version: version,
            freshness,
            redirected_from,
            warnings,
        }
    }

    async fn resolve_canonical_id(&self, id: &str) -> (String, Option<String>) {
        if let Ok(Some(target)) = self.registry.resolve_redirect(id).await {
            (target, Some(id.to_string()))
        } else {
            (id.to_string(), None)
        }
    }

    /// Merge external refs respecting precedence: MANUAL_PINNED > REJECTED > AUTO_VERIFIED > CANDIDATE.
    fn merge_external_refs(
        mut archive_refs: Vec<ExternalRef>,
        registry_refs: Vec<ExternalRef>,
    ) -> Vec<ExternalRef> {
        let mut by_key: HashMap<(String, String), ExternalRef> = HashMap::new();
        for r in archive_refs.drain(..) {
            by_key.insert((r.provider.clone(), r.entity_type.clone()), r);
        }
        for r in registry_refs {
            let key = (r.provider.clone(), r.entity_type.clone());
            match by_key.get(&key) {
                Some(existing)
                    if existing.mapping_status.precedence() > r.mapping_status.precedence() => {}
                _ => {
                    by_key.insert(key, r);
                }
            }
        }
        let mut out: Vec<ExternalRef> = by_key
            .into_values()
            .filter(|r| r.mapping_status != MappingStatus::Rejected)
            .collect();
        out.sort_by(|a, b| {
            a.provider
                .cmp(&b.provider)
                .then(a.entity_type.cmp(&b.entity_type))
        });
        out
    }

    pub async fn search(&self, req: &SearchRequest) -> AksResult<(ResponseMeta, SearchResponse)> {
        let query = req.query.trim();
        if query.is_empty() {
            return Err(AksError::BadRequest("query must not be empty".to_string()));
        }
        let limit = req.limit.clamp(1, 50);
        let archive = self.snapshots.current().await;
        let tantivy_index = self.snapshots.search_index().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        let mut results: Vec<SearchHit> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut warnings = Vec::new();
        let mut freshness = Freshness::Snapshot;

        if let Some(arc) = &archive {
            let (matches, hit_source) = match &tantivy_index {
                Some(idx) => match idx.search(query, &req.entity_types, &req.media_types, limit) {
                    Ok(m) => (m, "tantivy"),
                    Err(err) => {
                        tracing::warn!("Tantivy search error, falling back to SQLite: {err}");
                        (
                            arc.search(query, &req.entity_types, &req.media_types, limit)?,
                            "local",
                        )
                    }
                },
                None => (
                    arc.search(query, &req.entity_types, &req.media_types, limit)?,
                    "local",
                ),
            };

            let mut deduped = Vec::new();
            let mut subj_ids = Vec::new();
            let mut work_ids = Vec::new();
            for m in matches {
                if !seen.insert(m.aks_id.clone()) {
                    continue;
                }
                if m.entity_type == "SUBJECT" {
                    subj_ids.push(m.aks_id.clone());
                } else if m.entity_type == "WORK" {
                    work_ids.push(m.aks_id.clone());
                }
                deduped.push(m);
            }

            // Fast mode skips remote RegistryStore (Neon Postgres) round-trips for sub-15ms client search.
            let (mut reg_refs_map, mut live_subj_map, work_id_map, work_map) = if req.fast {
                (
                    HashMap::new(),
                    HashMap::new(),
                    HashMap::new(),
                    HashMap::new(),
                )
            } else {
                tokio::try_join!(
                    self.registry.get_external_refs_batch(&subj_ids),
                    self.registry.get_live_subjects_batch(&subj_ids),
                    self.registry.get_work_ids_for_subjects_batch(&subj_ids),
                    self.registry.get_works_batch(&work_ids),
                )?
            };

            let mut matched_people: Vec<(String, i64, f64)> = Vec::new();
            let mut matched_chars: Vec<(String, i64, f64)> = Vec::new();

            for m in deduped {
                match m.entity_type.as_str() {
                    "SUBJECT" => {
                        if let Some(mut summary) = arc.get_subject_summary_by_aks_id(&m.aks_id)? {
                            if !req.fast {
                                let reg_refs = reg_refs_map.remove(&m.aks_id).unwrap_or_default();
                                summary.external_refs =
                                    Self::merge_external_refs(summary.external_refs, reg_refs);
                                if let Some(cached) = live_subj_map.remove(&m.aks_id) {
                                    summary.images = cached.value.images;
                                }
                            }
                            summary.work_id = work_id_map
                                .get(&m.aks_id)
                                .cloned()
                                .or_else(|| arc.get_work_id_for_subject(&m.aks_id).unwrap_or(None));
                            results.push(SearchHit {
                                entity_type: "SUBJECT".to_string(),
                                id: m.aks_id,
                                score: m.score,
                                source: hit_source.to_string(),
                                match_reason: None,
                                subject: Some(summary),
                                person: None,
                                character: None,
                                work: None,
                            });
                        }
                    }
                    "PERSON" => {
                        if let Some((person, _, bgm_id)) = arc.get_person_by_aks_id(&m.aks_id)? {
                            let display_name = person.names.display_name().to_string();
                            matched_people.push((display_name, bgm_id, m.score));
                            results.push(SearchHit {
                                entity_type: "PERSON".to_string(),
                                id: m.aks_id,
                                score: m.score,
                                source: hit_source.to_string(),
                                match_reason: None,
                                subject: None,
                                person: Some(person),
                                character: None,
                                work: None,
                            });
                        }
                    }
                    "CHARACTER" => {
                        if let Some((ch, _, bgm_id)) = arc.get_character_by_aks_id(&m.aks_id)? {
                            let display_name = ch.names.display_name().to_string();
                            matched_chars.push((display_name, bgm_id, m.score));
                            results.push(SearchHit {
                                entity_type: "CHARACTER".to_string(),
                                id: m.aks_id,
                                score: m.score,
                                source: hit_source.to_string(),
                                match_reason: None,
                                subject: None,
                                person: None,
                                character: Some(ch),
                                work: None,
                            });
                        }
                    }
                    "WORK" => {
                        let work_summary = match work_map.get(&m.aks_id) {
                            Some(w) => Some(WorkSummary {
                                id: w.id.clone(),
                                names: w.names.clone(),
                                first_air_year: w.first_air_year,
                                images: w.images.clone(),
                            }),
                            None => arc.get_work_summary_by_aks_id(&m.aks_id)?,
                        };
                        if let Some(ws) = work_summary {
                            results.push(SearchHit {
                                entity_type: "WORK".to_string(),
                                id: m.aks_id,
                                score: m.score,
                                source: hit_source.to_string(),
                                match_reason: None,
                                subject: None,
                                person: None,
                                character: None,
                                work: Some(ws),
                            });
                        }
                    }
                    _ => {}
                }
            }

            // Single-hop local SQLite expansion for PERSON/CHARACTER hits into linked ANIME subjects (<3ms)
            if req.expand_related_anime && (!matched_people.is_empty() || !matched_chars.is_empty())
            {
                let expand_media = if req.media_types.is_empty() {
                    vec!["ANIME".to_string()]
                } else {
                    req.media_types.clone()
                };
                let max_expanded = 40usize;
                let mut expanded_added = 0usize;

                for (p_name, p_bgm_id, base_score) in matched_people.into_iter().take(3) {
                    if expanded_added >= max_expanded {
                        break;
                    }
                    if let Ok((voiced, _)) =
                        arc.get_person_voiced_characters(p_bgm_id, &expand_media, 20, 0)
                    {
                        for vc in voiced {
                            if expanded_added >= max_expanded {
                                break;
                            }
                            if !seen.insert(vc.subject.id.clone()) {
                                continue;
                            }
                            let c_name = vc.character.names.display_name();
                            let reason = if c_name.is_empty() {
                                format!("声优 · {p_name}")
                            } else {
                                format!("声优 · {p_name}（{c_name}）")
                            };
                            results.push(SearchHit {
                                entity_type: "SUBJECT".to_string(),
                                id: vc.subject.id.clone(),
                                score: (base_score * 0.90).clamp(0.1, 0.95),
                                source: format!("{hit_source}_expanded"),
                                match_reason: Some(reason),
                                subject: Some(vc.subject),
                                person: None,
                                character: None,
                                work: None,
                            });
                            expanded_added += 1;
                        }
                    }
                    if let Ok((credits, _)) =
                        arc.get_person_credits(p_bgm_id, &expand_media, &[], 20, 0)
                    {
                        for cr in credits {
                            if expanded_added >= max_expanded {
                                break;
                            }
                            if !seen.insert(cr.subject.id.clone()) {
                                continue;
                            }
                            let role = if !cr.role_label.is_empty() {
                                cr.role_label.as_str()
                            } else if !cr.role_code.is_empty() {
                                cr.role_code.as_str()
                            } else {
                                "制作"
                            };
                            results.push(SearchHit {
                                entity_type: "SUBJECT".to_string(),
                                id: cr.subject.id.clone(),
                                score: (base_score * 0.88).clamp(0.1, 0.94),
                                source: format!("{hit_source}_expanded"),
                                match_reason: Some(format!("{role} · {p_name}")),
                                subject: Some(cr.subject),
                                person: None,
                                character: None,
                                work: None,
                            });
                            expanded_added += 1;
                        }
                    }
                }

                for (c_name, c_bgm_id, base_score) in matched_chars.into_iter().take(4) {
                    if expanded_added >= max_expanded {
                        break;
                    }
                    if let Ok((apps, _)) =
                        arc.get_character_appearances(c_bgm_id, &expand_media, 20, 0)
                    {
                        for app in apps {
                            if expanded_added >= max_expanded {
                                break;
                            }
                            if !seen.insert(app.subject.id.clone()) {
                                continue;
                            }
                            let cv = app
                                .voice_actors
                                .first()
                                .map(|v| v.names.display_name())
                                .unwrap_or("");
                            let reason = if cv.is_empty() {
                                format!("角色 · {c_name}")
                            } else {
                                format!("角色 · {c_name}（CV: {cv}）")
                            };
                            results.push(SearchHit {
                                entity_type: "SUBJECT".to_string(),
                                id: app.subject.id.clone(),
                                score: (base_score * 0.90).clamp(0.1, 0.95),
                                source: format!("{hit_source}_expanded"),
                                match_reason: Some(reason),
                                subject: Some(app.subject),
                                person: None,
                                character: None,
                                work: None,
                            });
                            expanded_added += 1;
                        }
                    }
                }
            }
        } else {
            warnings.push("No active archive snapshot loaded".to_string());
        }

        let want_live = req.fallback.eq_ignore_ascii_case("live")
            && results.len() < limit
            && (req.entity_types.is_empty()
                || req
                    .entity_types
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case("SUBJECT")));

        if want_live {
            let live_items = self
                .bgm
                .search_subjects(
                    query,
                    &req.media_types,
                    limit.saturating_sub(results.len()).max(5),
                )
                .await;
            if !live_items.is_empty() {
                freshness = Freshness::LiveProxy;
            }
            let mut to_cache = Vec::new();
            for subj in live_items {
                if !seen.insert(subj.id.clone()) {
                    continue;
                }
                let summary = SubjectSummary {
                    id: subj.id.clone(),
                    work_id: None,
                    media_type: subj.media_type.clone(),
                    format: subj.format.clone(),
                    names: subj.names.clone(),
                    air_date: subj.air_date.clone(),
                    total_episodes: subj.total_episodes,
                    score: subj.score,
                    rank: subj.rank,
                    images: subj.images.clone(),
                    external_refs: subj.external_refs.clone(),
                    broadcast: subj.broadcast.clone(),
                };
                to_cache.push(subj);
                results.push(SearchHit {
                    entity_type: "SUBJECT".to_string(),
                    id: summary.id.clone(),
                    score: 0.78,
                    source: "live_proxy".to_string(),
                    match_reason: None,
                    subject: Some(summary),
                    person: None,
                    character: None,
                    work: None,
                });
                if results.len() >= limit {
                    break;
                }
            }
            // Write live fallback cache asynchronously so remote Neon Postgres never blocks search responses
            if !to_cache.is_empty() {
                let registry = self.registry.clone();
                let ttl = self.config.providers.live_cache_ttl_secs;
                tokio::spawn(async move {
                    for subj in to_cache {
                        let _ = registry.put_live_subject(&subj, ttl).await;
                        for r in &subj.external_refs {
                            let _ = registry.upsert_external_ref(&subj.id, r, false).await;
                        }
                    }
                });
            }
        }

        Ok((
            self.meta(version, freshness, None, warnings),
            SearchResponse { results },
        ))
    }

    pub async fn get_subject(
        &self,
        raw_id: &str,
        includes: &[String],
        refresh: &str,
    ) -> AksResult<(ResponseMeta, Subject)> {
        let archive = self.snapshots.current().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        let mut warnings = Vec::new();
        let mut freshness = Freshness::Snapshot;

        let include_all = includes.iter().any(|s| s == "*");
        let want =
            |name: &str| include_all || includes.iter().any(|s| s.eq_ignore_ascii_case(name));
        let want_eps = want("episodes");

        // Single parallel round-trip against RegistryStore (critical for remote Postgres).
        let (redirect_res, live_subj_res, work_id_res, reg_refs_res, live_eps_res, overlay_res) = tokio::join!(
            self.registry.resolve_redirect(raw_id),
            self.registry.get_live_subject(raw_id),
            self.registry.get_work_id_for_subject(raw_id),
            self.registry.get_external_refs(raw_id),
            async {
                if want_eps {
                    self.registry.get_live_episodes(raw_id).await
                } else {
                    Ok(None)
                }
            },
            self.registry.get_schedule_overlay(raw_id),
        );

        let (subject_id, redirected_from) = match redirect_res {
            Ok(Some(target)) if target != raw_id => (target, Some(raw_id.to_string())),
            _ => (raw_id.to_string(), None),
        };

        let (cached_live, reg_work_id, reg_refs, cached_eps, cached_overlay) =
            if redirected_from.is_some() {
                let (ls, wid, refs, eps, ov) = tokio::join!(
                    self.registry.get_live_subject(&subject_id),
                    self.registry.get_work_id_for_subject(&subject_id),
                    self.registry.get_external_refs(&subject_id),
                    async {
                        if want_eps {
                            self.registry.get_live_episodes(&subject_id).await
                        } else {
                            Ok(None)
                        }
                    },
                    self.registry.get_schedule_overlay(&subject_id),
                );
                (
                    ls.ok().flatten(),
                    wid.ok().flatten(),
                    refs.unwrap_or_default(),
                    eps.ok().flatten(),
                    ov.ok().flatten(),
                )
            } else {
                (
                    live_subj_res.ok().flatten(),
                    work_id_res.ok().flatten(),
                    reg_refs_res.unwrap_or_default(),
                    live_eps_res.ok().flatten(),
                    overlay_res.ok().flatten(),
                )
            };

        let archive_raw = match &archive {
            Some(arc) => arc.get_subject_by_aks_id(&subject_id)?,
            None => None,
        };

        let (mut subject, bgm_id_opt) = match archive_raw {
            Some(raw) => {
                let archive_refs = archive
                    .as_ref()
                    .map(|a| a.external_refs_for_bgm(raw.bgm_id))
                    .unwrap_or_default();
                let broadcast = if raw.media_type == "ANIME" {
                    archive
                        .as_ref()
                        .and_then(|a| a.get_subject_broadcast(&raw.aks_id).ok().flatten())
                        .or_else(|| {
                            let cutoff = archive
                                .as_ref()
                                .map(|a| a.season_cutoff_day)
                                .unwrap_or(self.config.season_cutoff_day);
                            Some(compute_broadcast_info(
                                &BroadcastComputeInput {
                                    name: &raw.names.original,
                                    name_cn: raw.names.zh.as_deref(),
                                    tags: &raw.tags,
                                    air_date: raw.air_date.as_deref(),
                                    max_episode_air_date: None,
                                    total_episodes: raw.total_episodes,
                                    broadcast_weekday_hint: None,
                                    broadcast_time_hint: None,
                                    tv_station_hint: None,
                                    country_hint: None,
                                },
                                cutoff,
                            ))
                        })
                } else {
                    None
                };
                let work_id = match reg_work_id {
                    Some(wid) => Some(wid),
                    None => archive
                        .as_ref()
                        .and_then(|a| a.get_work_id_for_subject(&raw.aks_id).ok().flatten()),
                };
                let s = Subject {
                    id: raw.aks_id.clone(),
                    work_id,
                    media_type: raw.media_type,
                    format: raw.format,
                    names: raw.names,
                    air_date: raw.air_date,
                    total_episodes: raw.total_episodes,
                    main_episode_count: None,
                    aired_episode_count: None,
                    duration: raw.duration,
                    score: raw.score,
                    rank: raw.rank,
                    nsfw: raw.nsfw,
                    summary: raw.summary,
                    tags: raw.tags,
                    images: cached_live.as_ref().and_then(|c| c.value.images.clone()),
                    official_website: raw.official_website,
                    external_refs: archive_refs,
                    episodes: None,
                    relations: None,
                    staff: None,
                    characters: None,
                    work: None,
                    work_members: None,
                    broadcast,
                };
                if cached_live.is_some() {
                    freshness = Freshness::CachedLive;
                }
                (s, Some(raw.bgm_id))
            }
            None => {
                if let Some(entry) = cached_live {
                    freshness = Freshness::CachedLive;
                    let bgm_id = entry
                        .value
                        .external_refs
                        .iter()
                        .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                        .and_then(|r| r.external_id.parse::<i64>().ok());
                    (entry.value, bgm_id)
                } else if let Some(ov) = cached_overlay.as_ref() {
                    freshness = Freshness::CachedLive;
                    let s = subject_from_schedule_overlay(ov);
                    let bgm_id = s
                        .external_refs
                        .iter()
                        .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                        .and_then(|r| r.external_id.parse::<i64>().ok());
                    (s, bgm_id)
                } else {
                    return Err(AksError::NotFound(format!(
                        "Subject '{subject_id}' not found"
                    )));
                }
            }
        };

        if let Some(ov) = &cached_overlay {
            apply_schedule_overlay_to_subject(&mut subject, ov);
            if matches!(freshness, Freshness::Snapshot) {
                freshness = Freshness::CachedLive;
            }
        }

        // Live refresh images when missing or forced.
        let need_images = subject.images.is_none();
        let do_live = refresh.eq_ignore_ascii_case("live")
            || (refresh.eq_ignore_ascii_case("auto") && need_images);
        if do_live {
            if let Some(bgm_id) = bgm_id_opt {
                let neg_key = format!("bgm:images:{bgm_id}");
                let neg_hit = !refresh.eq_ignore_ascii_case("live")
                    && self
                        .registry
                        .is_negatively_cached(&neg_key)
                        .await
                        .unwrap_or(false);
                if !neg_hit {
                    if let Some(imgs) = self.bgm.get_subject_images_fallback(bgm_id).await {
                        subject.images = Some(imgs);
                        freshness = Freshness::LiveProxy;
                        let _ = self
                            .registry
                            .put_live_subject(&subject, self.config.providers.live_cache_ttl_secs)
                            .await;
                    } else if let Some(live_subj) = self.bgm.get_subject(bgm_id).await {
                        if live_subj.images.is_some() {
                            subject.images = live_subj.images;
                        }
                        if subject.summary.is_none() {
                            subject.summary = live_subj.summary;
                        }
                        freshness = Freshness::LiveProxy;
                        let _ = self
                            .registry
                            .put_live_subject(&subject, self.config.providers.live_cache_ttl_secs)
                            .await;
                    } else {
                        let _ = self
                            .registry
                            .set_negative_cache(
                                &neg_key,
                                "not_found_or_error",
                                self.config.providers.negative_cache_ttl_secs,
                            )
                            .await;
                        warnings.push("Bangumi live image fetch unavailable".to_string());
                    }
                }
            }
        }

        // Merge external refs (registry MANUAL_PINNED wins over community & snapshot).
        subject.external_refs = Self::merge_external_refs(subject.external_refs, reg_refs);

        if want_eps {
            let mut episodes = match &archive {
                Some(arc) => arc.get_episodes_for_subject(&subject_id, &[])?,
                None => Vec::new(),
            };
            // Always prefer unexpired non-empty locally-cached `live_episodes` (even on `refresh=snapshot`
            // and even when episode count shrinks, e.g. 12 placeholder eps corrected to 2 real eps).
            if let Some(entry) = &cached_eps {
                if !entry.is_expired() && !entry.value.is_empty() {
                    episodes = entry.value.clone();
                    if matches!(freshness, Freshness::Snapshot) {
                        freshness = Freshness::CachedLive;
                    }
                }
            }
            let need_live_eps = refresh.eq_ignore_ascii_case("live")
                || (refresh.eq_ignore_ascii_case("auto") && episodes.is_empty());
            if need_live_eps {
                if let Some(bgm_id) = bgm_id_opt {
                    if let Some(live_eps) = self.bgm.get_episodes(bgm_id).await {
                        let _ = self
                            .registry
                            .put_live_episodes(
                                &subject_id,
                                &live_eps,
                                self.config.providers.live_cache_ttl_secs,
                            )
                            .await;
                        episodes = live_eps;
                    }
                }
            }
            subject.episodes = Some(episodes);
        }
        // Authoritatively compute main_episode_count, aired_episode_count, and broadcast.air_status.
        let (main_ep_cnt, aired_ep_cnt) = reconcile_broadcast_and_episodes(
            subject.broadcast.as_mut(),
            &subject.format,
            subject.air_date.as_deref(),
            subject.total_episodes,
            subject.episodes.as_deref(),
            Utc::now().date_naive(),
        );
        subject.main_episode_count = main_ep_cnt;
        subject.aired_episode_count = aired_ep_cnt;
        if let (Some(arc), Some(bgm_id)) = (&archive, bgm_id_opt) {
            if want("relations") {
                subject.relations = Some(arc.get_subject_relations(bgm_id, 30)?);
            }
            if want("staff") {
                subject.staff = Some(arc.get_subject_staff(bgm_id, 50)?);
            }
            if want("characters") {
                subject.characters = Some(arc.get_subject_characters(bgm_id, 50)?);
            }
        }
        let want_work = want("work");
        let want_work_members = want("workMembers");
        if want_work || want_work_members {
            if let Some(work_id) = &subject.work_id {
                let resolved_work = match self.registry.get_work(work_id).await {
                    Ok(Some(w)) => Some(w),
                    _ => archive
                        .as_ref()
                        .and_then(|arc| arc.get_work_by_aks_id(work_id).ok().flatten()),
                };
                if let Some(w) = resolved_work {
                    if want_work {
                        subject.work = Some(WorkSummary {
                            id: w.id,
                            names: w.names,
                            first_air_year: w.first_air_year,
                            images: w.images,
                        });
                    }
                    if want_work_members {
                        subject.work_members = Some(w.members);
                    }
                }
            }
        }

        Ok((
            self.meta(version, freshness, redirected_from, warnings),
            subject,
        ))
    }

    pub async fn batch_subjects(
        &self,
        req: &BatchSubjectsRequest,
    ) -> AksResult<(ResponseMeta, BatchSubjectsResponse)> {
        if req.ids.len() > 200 {
            return Err(AksError::BadRequest("batch ids limit is 200".to_string()));
        }
        let mut unique_ids = Vec::with_capacity(req.ids.len());
        let mut seen = HashSet::new();
        for raw_id in &req.ids {
            if seen.insert(raw_id.clone()) {
                unique_ids.push(raw_id.clone());
            }
        }
        let archive = self.snapshots.current().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        if unique_ids.is_empty() {
            return Ok((
                self.meta(version, Freshness::Snapshot, None, Vec::new()),
                BatchSubjectsResponse {
                    items: HashMap::new(),
                    missing: Vec::new(),
                    redirects: HashMap::new(),
                },
            ));
        }

        // Fall back to per-subject live proxy path only when explicitly requesting live/auto refresh.
        let use_snapshot_fast_path = req.refresh.eq_ignore_ascii_case("snapshot")
            || req.refresh.eq_ignore_ascii_case("none");
        if !use_snapshot_fast_path {
            let mut items = HashMap::new();
            let mut missing = Vec::new();
            let mut redirects = HashMap::new();
            for raw_id in &unique_ids {
                match self.get_subject(raw_id, &req.include, &req.refresh).await {
                    Ok((meta, subj)) => {
                        if let Some(from) = meta.redirected_from {
                            redirects.insert(from, subj.id.clone());
                        }
                        items.insert(subj.id.clone(), subj);
                    }
                    Err(AksError::NotFound(_)) => missing.push(raw_id.clone()),
                    Err(e) => return Err(e),
                }
            }
            return Ok((
                self.meta(version, Freshness::Snapshot, None, Vec::new()),
                BatchSubjectsResponse {
                    items,
                    missing,
                    redirects,
                },
            ));
        }

        let include_all = req.include.iter().any(|s| s == "*");
        let want =
            |name: &str| include_all || req.include.iter().any(|s| s.eq_ignore_ascii_case(name));

        // 1. Resolve all redirects in a single batch query.
        let redirects = self.registry.resolve_redirects_batch(&unique_ids).await?;
        let mut canonical_ids = Vec::with_capacity(unique_ids.len());
        let mut seen_canon = HashSet::new();
        for raw_id in &unique_ids {
            let cid = redirects.get(raw_id).unwrap_or(raw_id).clone();
            if seen_canon.insert(cid.clone()) {
                canonical_ids.push(cid);
            }
        }

        // 2. Fetch all mutable registry overlays in parallel (1 round-trip per table).
        let want_eps = want("episodes");
        let empty_eps: Vec<String> = Vec::new();
        let eps_lookup_ids = if want_eps {
            canonical_ids.as_slice()
        } else {
            empty_eps.as_slice()
        };
        let (
            mut live_subj_map,
            mut work_id_map,
            mut ext_refs_map,
            mut live_eps_map,
            mut overlay_map,
        ) = tokio::try_join!(
            self.registry.get_live_subjects_batch(&canonical_ids),
            self.registry
                .get_work_ids_for_subjects_batch(&canonical_ids),
            self.registry.get_external_refs_batch(&canonical_ids),
            self.registry.get_live_episodes_batch(eps_lookup_ids),
            self.registry.get_schedule_overlay_batch(&canonical_ids),
        )?;

        let mut items: HashMap<String, Subject> = HashMap::with_capacity(canonical_ids.len());
        let mut missing = Vec::new();
        let mut work_ids_needed = Vec::new();
        let mut seen_works = HashSet::new();
        let want_work = want("work");
        let want_work_members = want("workMembers");
        let want_rels = want("relations");
        let want_staff = want("staff");
        let want_chars = want("characters");
        let mut broadcast_map = match &archive {
            Some(arc) => arc
                .get_subject_broadcasts_batch(&canonical_ids)
                .unwrap_or_default(),
            None => HashMap::new(),
        };
        let fallback_cutoff = archive
            .as_ref()
            .map(|a| a.season_cutoff_day)
            .unwrap_or(self.config.season_cutoff_day);

        for subject_id in canonical_ids {
            let cached_live = live_subj_map.remove(&subject_id);
            let cached_overlay = overlay_map.remove(&subject_id);
            let arc_raw = match &archive {
                Some(arc) => arc.get_subject_by_aks_id(&subject_id)?,
                None => None,
            };

            let (mut subject, bgm_id_opt) = match arc_raw {
                Some(raw) => {
                    let archive_refs = archive
                        .as_ref()
                        .map(|a| a.external_refs_for_bgm(raw.bgm_id))
                        .unwrap_or_default();
                    let work_id = work_id_map.remove(&subject_id).or_else(|| {
                        archive
                            .as_ref()
                            .and_then(|a| a.get_work_id_for_subject(&raw.aks_id).ok().flatten())
                    });
                    let broadcast = if raw.media_type == "ANIME" {
                        broadcast_map.remove(&raw.aks_id).or_else(|| {
                            Some(compute_broadcast_info(
                                &BroadcastComputeInput {
                                    name: &raw.names.original,
                                    name_cn: raw.names.zh.as_deref(),
                                    tags: &raw.tags,
                                    air_date: raw.air_date.as_deref(),
                                    max_episode_air_date: None,
                                    total_episodes: raw.total_episodes,
                                    broadcast_weekday_hint: None,
                                    broadcast_time_hint: None,
                                    tv_station_hint: None,
                                    country_hint: None,
                                },
                                fallback_cutoff,
                            ))
                        })
                    } else {
                        None
                    };
                    let s = Subject {
                        id: raw.aks_id,
                        work_id,
                        media_type: raw.media_type,
                        format: raw.format,
                        names: raw.names,
                        air_date: raw.air_date,
                        total_episodes: raw.total_episodes,
                        main_episode_count: None,
                        aired_episode_count: None,
                        duration: raw.duration,
                        score: raw.score,
                        rank: raw.rank,
                        nsfw: raw.nsfw,
                        summary: raw.summary,
                        tags: raw.tags,
                        images: cached_live.as_ref().and_then(|c| c.value.images.clone()),
                        official_website: raw.official_website,
                        external_refs: archive_refs,
                        episodes: None,
                        relations: None,
                        staff: None,
                        characters: None,
                        work: None,
                        work_members: None,
                        broadcast,
                    };
                    (s, Some(raw.bgm_id))
                }
                None => {
                    if let Some(entry) = cached_live {
                        let bgm_id = entry
                            .value
                            .external_refs
                            .iter()
                            .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                            .and_then(|r| r.external_id.parse::<i64>().ok());
                        (entry.value, bgm_id)
                    } else if let Some(ov) = cached_overlay.as_ref() {
                        let s = subject_from_schedule_overlay(ov);
                        let bgm_id = s
                            .external_refs
                            .iter()
                            .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                            .and_then(|r| r.external_id.parse::<i64>().ok());
                        (s, bgm_id)
                    } else {
                        missing.push(subject_id);
                        continue;
                    }
                }
            };

            if let Some(ov) = &cached_overlay {
                apply_schedule_overlay_to_subject(&mut subject, ov);
            }

            let reg_refs = ext_refs_map.remove(&subject_id).unwrap_or_default();
            subject.external_refs = Self::merge_external_refs(subject.external_refs, reg_refs);

            if want_eps {
                let mut eps = match &archive {
                    Some(arc) => arc.get_episodes_for_subject(&subject_id, &[])?,
                    None => Vec::new(),
                };
                if let Some(entry) = live_eps_map.remove(&subject_id) {
                    if !entry.is_expired() && !entry.value.is_empty() {
                        eps = entry.value;
                    }
                }
                subject.episodes = Some(eps);
            }
            let (main_ep_cnt, aired_ep_cnt) = reconcile_broadcast_and_episodes(
                subject.broadcast.as_mut(),
                &subject.format,
                subject.air_date.as_deref(),
                subject.total_episodes,
                subject.episodes.as_deref(),
                Utc::now().date_naive(),
            );
            subject.main_episode_count = main_ep_cnt;
            subject.aired_episode_count = aired_ep_cnt;
            if let (Some(arc), Some(bgm_id)) = (&archive, bgm_id_opt) {
                if want_rels {
                    subject.relations = Some(arc.get_subject_relations(bgm_id, 30)?);
                }
                if want_staff {
                    subject.staff = Some(arc.get_subject_staff(bgm_id, 50)?);
                }
                if want_chars {
                    subject.characters = Some(arc.get_subject_characters(bgm_id, 50)?);
                }
            }
            if want_work || want_work_members {
                if let Some(wid) = &subject.work_id {
                    if seen_works.insert(wid.clone()) {
                        work_ids_needed.push(wid.clone());
                    }
                }
            }
            items.insert(subject.id.clone(), subject);
        }

        // 3. Batch-fetch any Work overrides in a single round-trip.
        if (want_work || want_work_members) && !work_ids_needed.is_empty() {
            let work_map = self.registry.get_works_batch(&work_ids_needed).await?;
            for subj in items.values_mut() {
                if let Some(wid) = &subj.work_id {
                    let resolved = work_map.get(wid).cloned().or_else(|| {
                        archive
                            .as_ref()
                            .and_then(|arc| arc.get_work_by_aks_id(wid).ok().flatten())
                    });
                    if let Some(w) = resolved {
                        if want_work {
                            subj.work = Some(WorkSummary {
                                id: w.id,
                                names: w.names,
                                first_air_year: w.first_air_year,
                                images: w.images,
                            });
                        }
                        if want_work_members {
                            subj.work_members = Some(w.members);
                        }
                    }
                }
            }
        }

        Ok((
            self.meta(version, Freshness::Snapshot, None, Vec::new()),
            BatchSubjectsResponse {
                items,
                missing,
                redirects,
            },
        ))
    }

    pub async fn get_subject_episodes(
        &self,
        raw_subject_id: &str,
        types: &[String],
        refresh: &str,
    ) -> AksResult<(ResponseMeta, EpisodesResponse)> {
        let archive = self.snapshots.current().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        let mut freshness = Freshness::Snapshot;

        let (redirect_res, live_eps_res) = tokio::join!(
            self.registry.resolve_redirect(raw_subject_id),
            self.registry.get_live_episodes(raw_subject_id),
        );
        let (subject_id, redirected_from) = match redirect_res {
            Ok(Some(target)) if target != raw_subject_id => {
                (target, Some(raw_subject_id.to_string()))
            }
            _ => (raw_subject_id.to_string(), None),
        };
        let cached_eps = if redirected_from.is_some() {
            self.registry
                .get_live_episodes(&subject_id)
                .await
                .ok()
                .flatten()
        } else {
            live_eps_res.ok().flatten()
        };

        let mut episodes = match &archive {
            Some(arc) => arc.get_episodes_for_subject(&subject_id, types)?,
            None => Vec::new(),
        };
        if let Some(entry) = &cached_eps {
            if !entry.is_expired() && !entry.value.is_empty() {
                episodes = entry
                    .value
                    .iter()
                    .filter(|e| {
                        types.is_empty()
                            || types
                                .iter()
                                .any(|t| t.eq_ignore_ascii_case(&e.episode_type))
                    })
                    .cloned()
                    .collect();
                freshness = Freshness::CachedLive;
            }
        }

        let need_live = refresh.eq_ignore_ascii_case("live")
            || (refresh.eq_ignore_ascii_case("auto") && episodes.is_empty());
        if need_live {
            let bgm_id_opt = match &archive {
                Some(arc) => arc.get_subject_bgm_id(&subject_id).ok().flatten(),
                None => None,
            }
            .or_else(|| futures_fallback_bgm_id(&self.registry, &subject_id));

            if let Some(bgm_id) = bgm_id_opt {
                if let Some(live_eps) = self.bgm.get_episodes(bgm_id).await {
                    let _ = self
                        .registry
                        .put_live_episodes(
                            &subject_id,
                            &live_eps,
                            self.config.providers.live_cache_ttl_secs,
                        )
                        .await;
                    episodes = live_eps
                        .into_iter()
                        .filter(|e| {
                            types.is_empty()
                                || types
                                    .iter()
                                    .any(|t| t.eq_ignore_ascii_case(&e.episode_type))
                        })
                        .collect();
                    freshness = Freshness::LiveProxy;
                }
            }
        }

        let total = episodes.len();
        Ok((
            self.meta(version, freshness, redirected_from, Vec::new()),
            EpisodesResponse {
                subject_id,
                total,
                episodes,
            },
        ))
    }

    pub async fn get_episode(&self, episode_id: &str) -> AksResult<(ResponseMeta, Episode)> {
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;
        let ep = archive
            .get_episode_by_aks_id(episode_id)?
            .ok_or_else(|| AksError::NotFound(format!("Episode '{episode_id}' not found")))?;
        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            ep,
        ))
    }

    pub async fn get_work(&self, work_id: &str) -> AksResult<(ResponseMeta, Work)> {
        let archive = self.snapshots.current().await;
        let (redirect_res, work_res) = tokio::join!(
            self.registry.resolve_redirect(work_id),
            self.registry.get_work(work_id),
        );
        let (canonical, redirected_from) = match redirect_res {
            Ok(Some(target)) if target != work_id => (target, Some(work_id.to_string())),
            _ => (work_id.to_string(), None),
        };
        let reg_work = if redirected_from.is_some() {
            self.registry.get_work(&canonical).await?
        } else {
            work_res?
        };
        let work = match reg_work {
            Some(w) => w,
            None => archive
                .as_ref()
                .and_then(|a| a.get_work_by_aks_id(&canonical).ok().flatten())
                .ok_or_else(|| AksError::NotFound(format!("Work '{work_id}' not found")))?,
        };
        let version = archive.map(|a| a.version.clone());
        Ok((
            self.meta(version, Freshness::Snapshot, redirected_from, Vec::new()),
            work,
        ))
    }

    pub async fn get_person(
        &self,
        person_id: &str,
        includes: &[String],
        media_types: &[String],
        roles: &[String],
        limit: usize,
        cursor: Option<&str>,
    ) -> AksResult<(ResponseMeta, Person)> {
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;
        let (summary, raw_summary, bgm_id) = archive
            .get_person_by_aks_id(person_id)?
            .ok_or_else(|| AksError::NotFound(format!("Person '{person_id}' not found")))?;
        let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
        let lim = limit.clamp(1, 50);
        let want = |k: &str| includes.iter().any(|s| s.eq_ignore_ascii_case(k));

        let credits = if want("credits") {
            let (items, total) =
                archive.get_person_credits(bgm_id, media_types, roles, lim, offset)?;
            let next_cursor = if (offset + items.len()) < total as usize {
                Some((offset + items.len()).to_string())
            } else {
                None
            };
            Some(Page {
                items,
                total,
                limit: lim,
                next_cursor,
            })
        } else {
            None
        };

        let work_credits = if want("workCredits") {
            let (items, total) = archive.get_person_work_credits(bgm_id, roles, lim, offset)?;
            let next_cursor = if (offset + items.len()) < total as usize {
                Some((offset + items.len()).to_string())
            } else {
                None
            };
            Some(Page {
                items,
                total,
                limit: lim,
                next_cursor,
            })
        } else {
            None
        };

        let voiced_characters = if want("voicedCharacters") {
            let (items, total) =
                archive.get_person_voiced_characters(bgm_id, media_types, lim, offset)?;
            let next_cursor = if (offset + items.len()) < total as usize {
                Some((offset + items.len()).to_string())
            } else {
                None
            };
            Some(Page {
                items,
                total,
                limit: lim,
                next_cursor,
            })
        } else {
            None
        };

        let person = Person {
            id: summary.id,
            kind: summary.kind,
            names: summary.names,
            careers: summary.careers,
            summary: raw_summary,
            images: summary.images,
            external_refs: summary.external_refs,
            credits,
            work_credits,
            voiced_characters,
            capabilities: PersonCapabilities {
                person_characters_available: archive.person_characters_available,
            },
        };
        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            person,
        ))
    }

    pub async fn get_character(
        &self,
        char_id: &str,
        includes: &[String],
        media_types: &[String],
        roles: &[String],
        limit: usize,
        cursor: Option<&str>,
    ) -> AksResult<(ResponseMeta, Character)> {
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;
        let (summary, raw_summary, bgm_id) = archive
            .get_character_by_aks_id(char_id)?
            .ok_or_else(|| AksError::NotFound(format!("Character '{char_id}' not found")))?;
        let offset = cursor.and_then(|c| c.parse::<usize>().ok()).unwrap_or(0);
        let lim = limit.clamp(1, 50);

        // Resolve primary work: MANUAL_PINNED in registry > precomputed default in archive.
        let pin = self
            .registry
            .get_character_work_pin(&summary.id)
            .await
            .ok()
            .flatten();
        let (primary_work, primary_work_source, pinned_work_id) = match pin {
            Some((wid, status)) if status == "MANUAL_PINNED" => {
                let ws = match self.registry.get_work(&wid).await.ok().flatten() {
                    Some(w) => Some(WorkSummary {
                        id: w.id,
                        names: w.names,
                        first_air_year: w.first_air_year,
                        images: w.images,
                    }),
                    None => archive.get_work_summary_by_aks_id(&wid)?,
                };
                (ws, Some("MANUAL_PINNED".to_string()), Some(wid))
            }
            _ => {
                let ws = archive.get_character_default_primary_work(&summary.id)?;
                let src = ws.as_ref().map(|_| "COMPUTED".to_string());
                (ws, src, None)
            }
        };

        let appearances = if includes
            .iter()
            .any(|s| s.eq_ignore_ascii_case("appearances"))
        {
            let (items, total) =
                archive.get_character_appearances(bgm_id, media_types, lim, offset)?;
            let next_cursor = if (offset + items.len()) < total as usize {
                Some((offset + items.len()).to_string())
            } else {
                None
            };
            Some(Page {
                items,
                total,
                limit: lim,
                next_cursor,
            })
        } else {
            None
        };

        let work_appearances = if includes
            .iter()
            .any(|s| s.eq_ignore_ascii_case("workAppearances"))
        {
            let (mut items, total) = archive.get_character_work_appearances(
                &summary.id,
                bgm_id,
                media_types,
                roles,
                lim,
                offset,
            )?;
            if let Some(ref pwid) = pinned_work_id {
                for item in &mut items {
                    item.is_primary_work = item.work.id == *pwid;
                }
            }
            let next_cursor = if (offset + items.len()) < total as usize {
                Some((offset + items.len()).to_string())
            } else {
                None
            };
            Some(Page {
                items,
                total,
                limit: lim,
                next_cursor,
            })
        } else {
            None
        };

        let character = Character {
            id: summary.id,
            names: summary.names,
            gender: summary.gender,
            summary: raw_summary,
            images: summary.images,
            external_refs: summary.external_refs,
            primary_work,
            primary_work_source,
            appearances,
            work_appearances,
        };
        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            character,
        ))
    }

    pub async fn resolve_external(
        &self,
        req: &ResolveExternalRequest,
    ) -> AksResult<(ResponseMeta, ResolveExternalResponse)> {
        let archive = self.snapshots.current().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        let allow_live = req.fallback.eq_ignore_ascii_case("live");
        let mut resolved = Vec::with_capacity(req.refs.len());

        for input in &req.refs {
            let provider = input.provider.trim().to_ascii_lowercase();
            let ext_id = input.external_id.trim();

            let item = match provider.as_str() {
                "legacy_host_subject" => {
                    match ext_id
                        .parse::<u64>()
                        .ok()
                        .and_then(|n| decode_legacy_bgm_id(n).ok())
                    {
                        Some(bgm_id) => {
                            let aks_id = aks_subject_id_from_bgm(bgm_id as i64);
                            let found_in_arc = archive.as_ref().and_then(|a| {
                                a.get_subject_by_bgm_id(bgm_id as i64).ok().flatten()
                            });
                            if let Some(raw) = found_in_arc {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(aks_id),
                                    entity_type: Some("SUBJECT".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(serde_json::json!({
                                        "bgmId": bgm_id,
                                        "name": raw.names.original,
                                        "nameCn": raw.names.zh,
                                    })),
                                }
                            } else if req.auto_create {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(aks_id),
                                    entity_type: Some("SUBJECT".to_string()),
                                    match_status: "DERIVED_UNVERIFIED".to_string(),
                                    summary: Some(serde_json::json!({ "bgmId": bgm_id })),
                                }
                            } else {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: None,
                                    entity_type: None,
                                    match_status: "NOT_FOUND".to_string(),
                                    summary: None,
                                }
                            }
                        }
                        None => ResolvedExternalItem {
                            input: input.clone(),
                            aks_id: None,
                            entity_type: None,
                            match_status: "INVALID_ID".to_string(),
                            summary: None,
                        },
                    }
                }
                "legacy_host_episode" => {
                    // Host AnimeEpisode.js mistakenly called reverseNumericId(rawEpisodeId).
                    // Invert it by calling encode_legacy_bgm_id(storedEpisodeId).
                    match ext_id
                        .parse::<u64>()
                        .ok()
                        .and_then(|n| encode_legacy_bgm_id(n).ok())
                    {
                        Some(raw_ep_id) => {
                            let aks_id = aks_episode_id_from_bgm(raw_ep_id as i64);
                            let found_ep = archive.as_ref().and_then(|a| {
                                a.get_episode_by_bgm_id(raw_ep_id as i64).ok().flatten()
                            });
                            if let Some(ep) = found_ep {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(aks_id),
                                    entity_type: Some("EPISODE".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(serde_json::json!({
                                        "bgmEpisodeId": raw_ep_id,
                                        "subjectId": ep.subject_id,
                                        "sort": ep.sort,
                                    })),
                                }
                            } else if req.auto_create {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(aks_id),
                                    entity_type: Some("EPISODE".to_string()),
                                    match_status: "DERIVED_UNVERIFIED".to_string(),
                                    summary: Some(serde_json::json!({ "bgmEpisodeId": raw_ep_id })),
                                }
                            } else {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: None,
                                    entity_type: None,
                                    match_status: "NOT_FOUND".to_string(),
                                    summary: None,
                                }
                            }
                        }
                        None => ResolvedExternalItem {
                            input: input.clone(),
                            aks_id: None,
                            entity_type: None,
                            match_status: "INVALID_ID".to_string(),
                            summary: None,
                        },
                    }
                }
                "bangumi" => {
                    let et = input
                        .entity_type
                        .as_deref()
                        .unwrap_or("subject")
                        .to_ascii_lowercase();
                    let bgm_id_res = ext_id.parse::<i64>();
                    match (et.as_str(), bgm_id_res) {
                        ("subject", Ok(bgm_id)) if bgm_id > 0 => {
                            let arc_hit = archive
                                .as_ref()
                                .and_then(|a| a.get_subject_by_bgm_id(bgm_id).ok().flatten());
                            if let Some(raw) = arc_hit {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(raw.aks_id),
                                    entity_type: Some("SUBJECT".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(serde_json::json!({
                                        "name": raw.names.original,
                                        "nameCn": raw.names.zh,
                                        "mediaType": raw.media_type,
                                        "format": raw.format,
                                    })),
                                }
                            } else if allow_live {
                                if let Some(live) = self.bgm.get_subject(bgm_id).await {
                                    let _ = self
                                        .registry
                                        .put_live_subject(
                                            &live,
                                            self.config.providers.live_cache_ttl_secs,
                                        )
                                        .await;
                                    ResolvedExternalItem {
                                        input: input.clone(),
                                        aks_id: Some(live.id),
                                        entity_type: Some("SUBJECT".to_string()),
                                        match_status: "MATCHED_LIVE".to_string(),
                                        summary: Some(serde_json::json!({
                                            "name": live.names.original,
                                            "nameCn": live.names.zh,
                                        })),
                                    }
                                } else {
                                    not_found_item(input)
                                }
                            } else if req.auto_create {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(aks_subject_id_from_bgm(bgm_id)),
                                    entity_type: Some("SUBJECT".to_string()),
                                    match_status: "DERIVED_UNVERIFIED".to_string(),
                                    summary: None,
                                }
                            } else {
                                not_found_item(input)
                            }
                        }
                        ("episode", Ok(bgm_id)) if bgm_id > 0 => {
                            let hit = archive
                                .as_ref()
                                .and_then(|a| a.get_episode_by_bgm_id(bgm_id).ok().flatten());
                            if let Some(ep) = hit {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(ep.id),
                                    entity_type: Some("EPISODE".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(
                                        serde_json::json!({ "subjectId": ep.subject_id, "sort": ep.sort }),
                                    ),
                                }
                            } else {
                                not_found_item(input)
                            }
                        }
                        ("person", Ok(bgm_id)) if bgm_id > 0 => {
                            let hit = archive
                                .as_ref()
                                .and_then(|a| a.get_person_by_bgm_id(bgm_id).ok().flatten());
                            if let Some(p) = hit {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(p.id),
                                    entity_type: Some("PERSON".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(
                                        serde_json::json!({ "name": p.names.original, "kind": p.kind }),
                                    ),
                                }
                            } else {
                                not_found_item(input)
                            }
                        }
                        ("character", Ok(bgm_id)) if bgm_id > 0 => {
                            let hit = archive
                                .as_ref()
                                .and_then(|a| a.get_character_by_bgm_id(bgm_id).ok().flatten());
                            if let Some(c) = hit {
                                ResolvedExternalItem {
                                    input: input.clone(),
                                    aks_id: Some(c.id),
                                    entity_type: Some("CHARACTER".to_string()),
                                    match_status: "MATCHED".to_string(),
                                    summary: Some(serde_json::json!({ "name": c.names.original })),
                                }
                            } else {
                                not_found_item(input)
                            }
                        }
                        _ => not_found_item(input),
                    }
                }
                other => {
                    // Check registry first, then archive community_mappings.
                    if let Ok(Some(aks_id)) =
                        self.registry.find_aks_id_by_external(other, ext_id).await
                    {
                        ResolvedExternalItem {
                            input: input.clone(),
                            aks_id: Some(aks_id),
                            entity_type: Some("SUBJECT".to_string()),
                            match_status: "MATCHED".to_string(),
                            summary: None,
                        }
                    } else if let Some(bgm_id) = archive
                        .as_ref()
                        .and_then(|a| a.find_bgm_id_by_community_ref(other, ext_id).ok().flatten())
                    {
                        ResolvedExternalItem {
                            input: input.clone(),
                            aks_id: Some(aks_subject_id_from_bgm(bgm_id)),
                            entity_type: Some("SUBJECT".to_string()),
                            match_status: "MATCHED".to_string(),
                            summary: Some(serde_json::json!({ "bgmId": bgm_id })),
                        }
                    } else {
                        not_found_item(input)
                    }
                }
            };

            resolved.push(item);
        }

        Ok((
            self.meta(version, Freshness::Snapshot, None, Vec::new()),
            ResolveExternalResponse { resolved },
        ))
    }

    pub async fn upsert_subject_mapping(
        &self,
        raw_subject_id: &str,
        req: &UpsertMappingRequest,
    ) -> AksResult<(ResponseMeta, UpsertMappingResponse)> {
        self.upsert_subject_mapping_as(raw_subject_id, req, None)
            .await
    }

    pub async fn upsert_subject_mapping_as(
        &self,
        raw_subject_id: &str,
        req: &UpsertMappingRequest,
        actor: Option<&str>,
    ) -> AksResult<(ResponseMeta, UpsertMappingResponse)> {
        let (subject_id, redirected_from) = self.resolve_canonical_id(raw_subject_id).await;
        let provider = req.provider.trim().to_ascii_lowercase();
        let entity_type = req.entity_type.trim().to_ascii_lowercase();
        let ext_id = req.external_id.trim();
        if provider.is_empty() || entity_type.is_empty() || ext_id.is_empty() {
            return Err(AksError::BadRequest(
                "provider, entityType, and externalId are required".to_string(),
            ));
        }

        // Enrich TMDB metadata when missing and provider is enabled.
        let mut meta = req.meta.clone();
        if provider == "tmdb" && meta.is_none() && self.tmdb.is_enabled() {
            if let Ok(tmdb_num) = ext_id.parse::<i64>() {
                let details = if entity_type == "movie" {
                    self.tmdb.get_movie_details(tmdb_num).await
                } else {
                    self.tmdb.get_tv_details(tmdb_num).await
                };
                if let Some(d) = details {
                    meta = Some(crate::models::ExternalRefMeta {
                        original_name: Some(d.original_name),
                        start_year: d.start_year,
                    });
                }
            }
        }

        let ext_ref = ExternalRef {
            provider: provider.clone(),
            entity_type: entity_type.clone(),
            external_id: ext_id.to_string(),
            url: build_external_url(&provider, &entity_type, ext_id),
            mapping_status: req.status,
            confidence: if req.status == MappingStatus::ManualPinned {
                1.0
            } else {
                0.8
            },
            season_number: req.season_number,
            episode_offset: req.episode_offset,
            meta,
            source: Some(req.status.as_str().to_string()),
        };

        let force = matches!(
            req.status,
            MappingStatus::ManualPinned | MappingStatus::Rejected
        );
        self.registry
            .upsert_external_ref_as(&subject_id, &ext_ref, force, actor)
            .await?;

        let archive = self.snapshots.current().await;
        let archive_refs = match &archive {
            Some(arc) => arc
                .get_subject_bgm_id(&subject_id)
                .ok()
                .flatten()
                .map(|id| arc.external_refs_for_bgm(id))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let reg_refs = self.registry.get_external_refs(&subject_id).await?;
        let merged = Self::merge_external_refs(archive_refs, reg_refs);

        Ok((
            self.meta(
                archive.map(|a| a.version.clone()),
                Freshness::Snapshot,
                redirected_from,
                Vec::new(),
            ),
            UpsertMappingResponse {
                subject_id,
                external_refs: merged,
            },
        ))
    }

    pub async fn sync_subject(
        &self,
        raw_subject_id: &str,
        req: &SyncSubjectRequest,
    ) -> AksResult<(ResponseMeta, SyncSubjectResponse)> {
        let (subject_id, redirected_from) = self.resolve_canonical_id(raw_subject_id).await;
        let archive = self.snapshots.current().await;
        let mut updated_providers = Vec::new();

        let refresh_mode = if req.force_images || req.force_episodes || req.providers.is_empty() {
            "live"
        } else {
            "auto"
        };
        let includes = vec!["episodes".to_string()];
        let (_, mut subj) = self
            .get_subject(&subject_id, &includes, refresh_mode)
            .await?;
        if req.force_images
            || req.force_episodes
            || req
                .providers
                .iter()
                .any(|p| p.eq_ignore_ascii_case("bangumi"))
        {
            updated_providers.push("bangumi".to_string());
        }

        let want_tmdb =
            req.rematch_external || req.providers.iter().any(|p| p.eq_ignore_ascii_case("tmdb"));
        if want_tmdb && self.tmdb.is_enabled() {
            if let Some(tmdb_ref) =
                match_tmdb_for_subject(&subj, archive.as_deref(), &self.tmdb).await
            {
                if self
                    .registry
                    .upsert_external_ref(&subject_id, &tmdb_ref, false)
                    .await
                    .unwrap_or(false)
                {
                    updated_providers.push("tmdb".to_string());
                }
            }
        }

        let want_mal =
            req.rematch_external || req.providers.iter().any(|p| p.eq_ignore_ascii_case("mal"));
        if want_mal {
            if let Some(mal_ref) = match_mal_for_subject(&subj, &self.jikan).await {
                if self
                    .registry
                    .upsert_external_ref(&subject_id, &mal_ref, false)
                    .await
                    .unwrap_or(false)
                {
                    updated_providers.push("mal".to_string());
                }
            }
        }

        let reg_refs = self
            .registry
            .get_external_refs(&subject_id)
            .await
            .unwrap_or_default();
        subj.external_refs = Self::merge_external_refs(subj.external_refs, reg_refs);

        Ok((
            self.meta(
                archive.map(|a| a.version.clone()),
                Freshness::LiveProxy,
                redirected_from,
                Vec::new(),
            ),
            SyncSubjectResponse {
                subject: subj,
                updated_providers,
            },
        ))
    }

    pub async fn propose_works(
        &self,
        req: &ProposeWorksRequest,
    ) -> AksResult<(ResponseMeta, ProposeWorksResponse)> {
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;
        let max_depth = req.max_depth.clamp(1, 2);
        let mut proposals = Vec::new();
        let mut global_seen: HashSet<String> = HashSet::new();

        for seed_id in req.subject_ids.iter().take(20) {
            if global_seen.contains(seed_id) {
                continue;
            }
            let Some(seed_raw) = archive.get_subject_by_aks_id(seed_id)? else {
                continue;
            };
            let mut conflicts = Vec::new();
            if seed_raw.media_type != "ANIME" {
                conflicts.push(format!(
                    "Seed {seed_id} is {} (only ANIME can be grouped)",
                    seed_raw.media_type
                ));
                proposals.push(WorkProposal {
                    provisional_key: aks_work_id(seed_id),
                    members: vec![WorkProposalMember {
                        subject_id: seed_raw.aks_id,
                        media_type: seed_raw.media_type,
                        format: seed_raw.format,
                        names: seed_raw.names,
                        reason_path: vec!["SEED".to_string()],
                    }],
                    conflicts,
                    review_required: true,
                });
                continue;
            }

            let mut queue: VecDeque<(i64, usize, Vec<String>)> = VecDeque::new();
            let mut visited_bgm: HashSet<i64> = HashSet::new();
            visited_bgm.insert(seed_raw.bgm_id);
            queue.push_back((seed_raw.bgm_id, 0, vec!["SEED".to_string()]));
            let mut members: Vec<WorkProposalMember> = Vec::new();
            members.push(WorkProposalMember {
                subject_id: seed_raw.aks_id.clone(),
                media_type: seed_raw.media_type.clone(),
                format: seed_raw.format.clone(),
                names: seed_raw.names.clone(),
                reason_path: vec!["SEED".to_string()],
            });
            global_seen.insert(seed_raw.aks_id.clone());

            while let Some((cur_bgm, depth, path)) = queue.pop_front() {
                if depth >= max_depth {
                    continue;
                }
                let rels = archive.get_subject_relations(cur_bgm, 20)?;
                for rel in rels {
                    if rel.subject.media_type != "ANIME" {
                        continue;
                    }
                    if !is_strong_work_relation(&rel.relation_code) {
                        continue;
                    }
                    let Some(next_bgm) = rel
                        .subject
                        .external_refs
                        .iter()
                        .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                        .and_then(|r| r.external_id.parse::<i64>().ok())
                    else {
                        continue;
                    };
                    if !visited_bgm.insert(next_bgm) {
                        continue;
                    }
                    let mut next_path = path.clone();
                    next_path.push(format!("{} -> {}", rel.relation_code, rel.subject.id));
                    global_seen.insert(rel.subject.id.clone());
                    members.push(WorkProposalMember {
                        subject_id: rel.subject.id.clone(),
                        media_type: rel.subject.media_type.clone(),
                        format: rel.subject.format.clone(),
                        names: rel.subject.names.clone(),
                        reason_path: next_path.clone(),
                    });
                    if members.len() >= 30 {
                        conflicts.push("Proposal truncated at 30 members".to_string());
                        break;
                    }
                    queue.push_back((next_bgm, depth + 1, next_path));
                }
            }

            let mut sorted_ids: Vec<&str> = members.iter().map(|m| m.subject_id.as_str()).collect();
            sorted_ids.sort();
            proposals.push(WorkProposal {
                provisional_key: aks_work_id(&sorted_ids.join("|")),
                members,
                conflicts,
                review_required: true,
            });
        }

        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            ProposeWorksResponse { proposals },
        ))
    }

    pub async fn upsert_work(
        &self,
        work_id: &str,
        req: &UpsertWorkRequest,
    ) -> AksResult<(ResponseMeta, Work)> {
        self.upsert_work_as(work_id, req, None).await
    }

    pub async fn upsert_work_as(
        &self,
        work_id: &str,
        req: &UpsertWorkRequest,
        actor: Option<&str>,
    ) -> AksResult<(ResponseMeta, Work)> {
        if req.member_subject_ids.is_empty() {
            return Err(AksError::BadRequest(
                "memberSubjectIds must not be empty".to_string(),
            ));
        }
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;

        let root_id = req
            .canonical_root_subject_id
            .as_deref()
            .unwrap_or(&req.member_subject_ids[0]);
        let mut members = Vec::with_capacity(req.member_subject_ids.len());
        let mut fallback_names: Option<LocalizedNames> = None;
        let mut fallback_summary: Option<String> = None;
        let mut first_air_year: Option<i64> = req.first_air_year;

        for sid in &req.member_subject_ids {
            let raw = archive
                .get_subject_by_aks_id(sid)?
                .ok_or_else(|| AksError::NotFound(format!("Subject '{sid}' not found")))?;
            if sid == root_id || fallback_names.is_none() {
                fallback_names = Some(raw.names.clone());
                fallback_summary = raw.summary.clone();
            }
            if first_air_year.is_none() {
                if let Some(y) = raw
                    .air_date
                    .as_deref()
                    .and_then(|d| d.get(0..4))
                    .and_then(|y| y.parse::<i64>().ok())
                {
                    first_air_year = Some(y);
                }
            }
            let rel = if sid == root_id {
                "MAIN"
            } else if raw.format == "MOVIE" {
                "MOVIE"
            } else if raw.format == "OVA" {
                "OVA"
            } else {
                "SEQUEL"
            };
            members.push(WorkMember {
                subject_id: raw.aks_id,
                media_type: raw.media_type,
                format: raw.format,
                names: raw.names,
                air_date: raw.air_date,
                relation_to_work: rel.to_string(),
                external_refs: vec![ExternalRef {
                    provider: "bangumi".to_string(),
                    entity_type: "subject".to_string(),
                    external_id: raw.bgm_id.to_string(),
                    url: build_external_url("bangumi", "subject", &raw.bgm_id.to_string()),
                    mapping_status: MappingStatus::AutoVerified,
                    confidence: 1.0,
                    season_number: None,
                    episode_offset: None,
                    meta: None,
                    source: Some("ARCHIVE_SNAPSHOT".to_string()),
                }],
            });
        }

        let work = Work {
            id: work_id.to_string(),
            names: req
                .names
                .clone()
                .unwrap_or_else(|| fallback_names.unwrap_or_default()),
            summary: req.summary.clone().or(fallback_summary),
            first_air_year,
            images: None,
            members,
        };
        self.registry.save_work_as(&work, actor).await?;

        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            work,
        ))
    }

    pub async fn pin_character_primary_work(
        &self,
        char_id: &str,
        req: &PinCharacterPrimaryWorkRequest,
    ) -> AksResult<(ResponseMeta, PinCharacterPrimaryWorkResponse)> {
        self.pin_character_primary_work_as(char_id, req, None).await
    }

    pub async fn pin_character_primary_work_as(
        &self,
        char_id: &str,
        req: &PinCharacterPrimaryWorkRequest,
        actor: Option<&str>,
    ) -> AksResult<(ResponseMeta, PinCharacterPrimaryWorkResponse)> {
        let archive = self
            .snapshots
            .current()
            .await
            .ok_or_else(|| AksError::Unavailable("No active archive snapshot".to_string()))?;
        let (summary, _, _) = archive
            .get_character_by_aks_id(char_id)?
            .ok_or_else(|| AksError::NotFound(format!("Character '{char_id}' not found")))?;

        let status_str = req.status.as_str();
        self.registry
            .upsert_character_work_pin_as(&summary.id, &req.work_id, status_str, actor)
            .await?;

        let primary_work = if req.status == MappingStatus::ManualPinned {
            match self.registry.get_work(&req.work_id).await.ok().flatten() {
                Some(w) => Some(WorkSummary {
                    id: w.id,
                    names: w.names,
                    first_air_year: w.first_air_year,
                    images: w.images,
                }),
                None => archive.get_work_summary_by_aks_id(&req.work_id)?,
            }
        } else {
            archive.get_character_default_primary_work(&summary.id)?
        };

        Ok((
            self.meta(
                Some(archive.version.clone()),
                Freshness::Snapshot,
                None,
                Vec::new(),
            ),
            PinCharacterPrimaryWorkResponse {
                character_id: summary.id,
                primary_work,
                primary_work_source: status_str.to_string(),
            },
        ))
    }

    pub async fn get_anime_schedule(
        &self,
        req: &AnimeScheduleRequest,
    ) -> AksResult<(ResponseMeta, AnimeScheduleResponse)> {
        let archive = self.snapshots.current().await;
        let version = archive.as_ref().map(|a| a.version.clone());
        let cutoff_day = archive
            .as_ref()
            .filter(|a| a.has_schedule_meta)
            .map(|a| a.season_cutoff_day)
            .unwrap_or(self.config.season_cutoff_day);

        let q = normalize_schedule_query(req, cutoff_day);

        // Query local SQLite archive first (~5ms) so we can fetch live_schedule_overlay and
        // external_refs in a single parallel round-trip against remote Postgres.
        let mut by_id: HashMap<String, (SubjectSummary, crate::schedule::ScheduleMatchMeta)> =
            HashMap::new();
        if let Some(arc) = &archive {
            for (summary, _info, match_meta) in arc.query_anime_schedule(&q, cutoff_day)? {
                by_id.insert(summary.id.clone(), (summary, match_meta));
            }
        }
        let archive_ids: Vec<String> = by_id.keys().cloned().collect();
        let (overlay_res, reg_refs_res) = tokio::join!(
            self.registry.list_schedule_overlay(),
            self.registry.get_external_refs_batch(&archive_ids),
        );
        let (overlay_entries, overlay_synced_at) = overlay_res.unwrap_or_default();
        let mut reg_refs_map = reg_refs_res.unwrap_or_default();

        let overlay_ids: Vec<String> = overlay_entries
            .iter()
            .map(|ov| ov.subject.id.clone())
            .collect();
        let archive_origin_map = archive
            .as_ref()
            .and_then(|arc| arc.get_subject_tags_and_origin_batch(&overlay_ids).ok())
            .unwrap_or_default();

        let mut overlay_used = false;
        let mut overlay_only_ids: Vec<String> = Vec::new();
        for mut ov in overlay_entries {
            // Reconcile overlay originCountry with archive.db explicit region tags:
            // - Overlay enriched via Bangumi `meta_tags` (SEARCH_WINDOW / CALENDAR_ENRICHED) is authoritative.
            // - For legacy tagless CALENDAR rows, fall back to archive.db's explicit region tag (or UNKNOWN).
            if let Some((_arc_tags, arc_origin)) = archive_origin_map.get(&ov.subject.id) {
                if (ov.broadcast.origin_country == "UNKNOWN" && arc_origin != "UNKNOWN")
                    || ov.source == "CALENDAR"
                {
                    ov.broadcast.origin_country = arc_origin.clone();
                }
            } else if ov.source == "CALENDAR" {
                ov.broadcast.origin_country = "UNKNOWN".to_string();
            }
            if let Some(match_meta) =
                matches_schedule_query(&ov.broadcast, &ov.subject.format, ov.nsfw, &q)
            {
                overlay_used = true;
                match by_id.get_mut(&ov.subject.id) {
                    Some((existing, existing_meta)) => {
                        // Overlay refreshes mutable live fields (images, broadcastWeekday, airDate, score).
                        if ov.subject.images.is_some() {
                            existing.images = ov.subject.images;
                        }
                        if ov.subject.air_date.is_some() {
                            existing.air_date = ov.subject.air_date;
                        }
                        if ov.subject.total_episodes.is_some() {
                            existing.total_episodes = ov.subject.total_episodes;
                        }
                        if ov.subject.score.is_some() {
                            existing.score = ov.subject.score;
                        }
                        if ov.subject.rank.is_some() {
                            existing.rank = ov.subject.rank;
                        }
                        if existing.names.zh.is_none() && ov.subject.names.zh.is_some() {
                            existing.names.zh = ov.subject.names.zh;
                        }
                        let mut merged_b = ov.broadcast;
                        if let Some(prev_b) = &existing.broadcast {
                            if merged_b.broadcast_time.is_none() {
                                merged_b.broadcast_time = prev_b.broadcast_time.clone();
                            }
                            if merged_b.origin_country == "UNKNOWN"
                                && prev_b.origin_country != "UNKNOWN"
                            {
                                merged_b.origin_country = prev_b.origin_country.clone();
                            }
                        }
                        existing.broadcast = Some(merged_b);
                        *existing_meta = match_meta;
                    }
                    None => {
                        let mut subj = ov.subject;
                        subj.broadcast = Some(ov.broadcast);
                        overlay_only_ids.push(subj.id.clone());
                        by_id.insert(subj.id.clone(), (subj, match_meta));
                    }
                }
            }
        }

        // Only make an extra Postgres call for overlay-only subjects that weren't in the archive snapshot.
        if !overlay_only_ids.is_empty() {
            if let Ok(extra_refs) = self
                .registry
                .get_external_refs_batch(&overlay_only_ids)
                .await
            {
                reg_refs_map.extend(extra_refs);
            }
        }

        let today = Utc::now().date_naive();
        let filter_tba_placeholders = !q.seasons.is_empty();
        let mut all_items: Vec<ScheduleItem> = by_id
            .into_values()
            .filter_map(|(mut subject, match_meta)| {
                if filter_tba_placeholders
                    && is_legacy_year_only_tba(
                        subject.air_date.as_deref(),
                        subject.total_episodes,
                        subject
                            .broadcast
                            .as_ref()
                            .and_then(|b| b.broadcast_time.as_deref()),
                        today,
                    )
                {
                    return None;
                }
                if let Some(reg_refs) = reg_refs_map.remove(&subject.id) {
                    subject.external_refs =
                        Self::merge_external_refs(subject.external_refs, reg_refs);
                }
                reconcile_broadcast_and_episodes(
                    subject.broadcast.as_mut(),
                    &subject.format,
                    subject.air_date.as_deref(),
                    subject.total_episodes,
                    None,
                    today,
                );
                Some(ScheduleItem {
                    subject,
                    is_continuing: match_meta.is_continuing,
                    matched_seasons: match_meta.matched_seasons,
                })
            })
            .collect();

        // Deterministic sort
        match q.sort_by.as_str() {
            "RANK_ASC" => all_items.sort_by(|a, b| {
                a.subject
                    .rank
                    .unwrap_or(i64::MAX)
                    .cmp(&b.subject.rank.unwrap_or(i64::MAX))
                    .then_with(|| {
                        b.subject
                            .score
                            .unwrap_or(0.0)
                            .partial_cmp(&a.subject.score.unwrap_or(0.0))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then_with(|| {
                        a.subject
                            .air_date
                            .as_deref()
                            .unwrap_or("9999-99-99")
                            .cmp(b.subject.air_date.as_deref().unwrap_or("9999-99-99"))
                    })
                    .then_with(|| a.subject.id.cmp(&b.subject.id))
            }),
            "AIR_DATE_DESC" => all_items.sort_by(|a, b| {
                b.subject
                    .air_date
                    .cmp(&a.subject.air_date)
                    .then_with(|| a.subject.id.cmp(&b.subject.id))
            }),
            "SCORE_DESC" => all_items.sort_by(|a, b| {
                b.subject
                    .score
                    .unwrap_or(0.0)
                    .partial_cmp(&a.subject.score.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.subject.id.cmp(&b.subject.id))
            }),
            _ => all_items.sort_by(|a, b| {
                a.subject
                    .air_date
                    .as_deref()
                    .unwrap_or("9999-99-99")
                    .cmp(b.subject.air_date.as_deref().unwrap_or("9999-99-99"))
                    .then_with(|| a.subject.id.cmp(&b.subject.id))
            }),
        }

        let total = all_items.len();
        let items: Vec<ScheduleItem> = all_items.into_iter().skip(q.offset).take(q.limit).collect();

        let by_weekday = if q.group_by == "WEEKDAY" {
            let mut map: BTreeMap<String, Vec<ScheduleItem>> = BTreeMap::new();
            for d in 1..=7 {
                map.insert(d.to_string(), Vec::new());
            }
            map.insert("unknown".to_string(), Vec::new());
            for item in &items {
                let key = item
                    .subject
                    .broadcast
                    .as_ref()
                    .and_then(|b| b.broadcast_weekday)
                    .filter(|d| (1..=7).contains(d))
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "unknown".to_string());
                map.entry(key).or_default().push(item.clone());
            }
            Some(map)
        } else {
            None
        };

        let by_season = if q.group_by == "SEASON" {
            let mut map: BTreeMap<String, Vec<ScheduleItem>> = BTreeMap::new();
            for item in &items {
                let target_keys = if !item.matched_seasons.is_empty() {
                    item.matched_seasons.clone()
                } else {
                    vec!["unknown".to_string()]
                };
                for k in target_keys {
                    map.entry(k).or_default().push(item.clone());
                }
            }
            Some(map)
        } else {
            None
        };

        let mut years_vec: Vec<i32> = q.years.into_iter().collect();
        years_vec.sort();
        let mut months_vec: Vec<String> = q.premiere_months.into_iter().collect();
        months_vec.sort();
        let mut formats_vec: Vec<String> = if q.formats.is_empty() {
            vec!["ALL".to_string()]
        } else {
            q.formats.into_iter().collect()
        };
        formats_vec.sort();
        let mut countries_vec: Vec<String> = if q.origin_countries.is_empty() {
            vec!["ALL".to_string()]
        } else {
            q.origin_countries.into_iter().collect()
        };
        countries_vec.sort();
        let mut wd_vec: Vec<u8> = q.weekdays.into_iter().collect();
        wd_vec.sort();

        let freshness = if overlay_used {
            Freshness::CachedLive
        } else {
            Freshness::Snapshot
        };

        Ok((
            self.meta(version, freshness, None, Vec::new()),
            AnimeScheduleResponse {
                season_cutoff_day: cutoff_day,
                overlay_synced_at,
                applied_filters: AppliedScheduleFilters {
                    years: years_vec,
                    seasons: q.seasons,
                    premiere_months: months_vec,
                    season_mode: q.season_mode,
                    include_long_running: q.include_long_running,
                    formats: formats_vec,
                    origin_countries: countries_vec,
                    weekdays: wd_vec,
                    include_nsfw: q.include_nsfw,
                },
                total,
                items,
                by_weekday,
                by_season,
            },
        ))
    }

    /// Sync current & upcoming season anime from Bangumi `/calendar` and `/v0/search/subjects`
    /// into `registry.live_schedule_overlay` (typically 2-3 HTTP calls total, ~2s).
    pub async fn sync_schedule_overlay(&self, force: bool) -> AksResult<ScheduleSyncResponse> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let cutoff = self.config.season_cutoff_day;
        let cur_season = current_season(cutoff);
        let nxt_season = next_season(&cur_season).unwrap_or_else(|| cur_season.clone());
        let (window_start, window_end) = date_window_for_seasons(&cur_season, &nxt_season, cutoff);

        if !force && self.config.schedule_sync_interval_seconds > 0 {
            if let Ok(Some(last)) = self.registry.get_schedule_overlay_last_sync().await {
                if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&last) {
                    let age = (now - dt.with_timezone(&Utc)).num_seconds();
                    if age >= 0 && (age as u64) < self.config.schedule_sync_interval_seconds {
                        return Ok(ScheduleSyncResponse {
                            skipped: true,
                            calendar_count: 0,
                            search_window_count: 0,
                            upserted: 0,
                            episodes_refreshed: 0,
                            window_start,
                            window_end,
                            synced_at: last,
                        });
                    }
                }
            }
        }

        let calendar_items = self.bgm.get_calendar().await;
        // Paginate Bangumi `/v0/search/subjects` (`sort=match`, 20/page, up to 240 items)
        // so current + next season anime carry authoritative Bangumi `meta_tags`.
        let mut search_items: Vec<Subject> = Vec::new();
        let page_size: usize = 20;
        let max_search_items: usize = 240;
        let mut offset: usize = 0;
        loop {
            let (page, total) = self
                .bgm
                .search_anime_by_air_date(&window_start, &window_end, page_size, offset)
                .await;
            let got = page.len();
            search_items.extend(page);
            offset += got;
            if got < page_size || offset >= total || offset >= max_search_items {
                break;
            }
        }

        let calendar_count = calendar_items.len();
        let search_window_count = search_items.len();
        let expires_at = (now + Duration::days(14)).to_rfc3339();

        let mut merged: HashMap<String, (Subject, Option<u8>, &'static str)> = HashMap::new();
        for (subj, weekday) in calendar_items {
            merged.insert(subj.id.clone(), (subj, weekday, "CALENDAR"));
        }
        for subj in search_items {
            match merged.get_mut(&subj.id) {
                Some((existing, _wd, src)) => {
                    if existing.air_date.is_none() {
                        existing.air_date = subj.air_date;
                    }
                    if existing.total_episodes.is_none() {
                        existing.total_episodes = subj.total_episodes;
                    }
                    if existing.images.is_none() {
                        existing.images = subj.images;
                    }
                    if existing.score.is_none() {
                        existing.score = subj.score;
                    }
                    if existing.names.zh.is_none() {
                        existing.names.zh = subj.names.zh;
                    }
                    if existing.tags.is_empty() && !subj.tags.is_empty() {
                        existing.tags = subj.tags;
                        *src = "CALENDAR_ENRICHED";
                    }
                    if existing.format == "OTHER" && subj.format != "OTHER" {
                        existing.format = subj.format;
                    }
                }
                None => {
                    merged.insert(subj.id.clone(), (subj, None, "SEARCH_WINDOW"));
                }
            }
        }

        // Enrich remaining tagless `/calendar` entries from archive.db tags first,
        // then fetch Bangumi `/v0/subjects/{id}` `meta_tags` for the few still missing region tags.
        let archive = self.snapshots.current().await;
        let merged_ids: Vec<String> = merged.keys().cloned().collect();
        let archive_tags_map = archive
            .as_ref()
            .and_then(|arc| arc.get_subject_tags_and_origin_batch(&merged_ids).ok())
            .unwrap_or_default();

        let mut needs_live_meta: Vec<(String, i64)> = Vec::new();
        for (id, (subj, _wd, src)) in merged.iter_mut() {
            if let Some((arc_tags, arc_origin)) = archive_tags_map.get(id) {
                if subj.tags.is_empty() && !arc_tags.is_empty() {
                    subj.tags = arc_tags.clone();
                }
                if arc_origin != "UNKNOWN" && *src == "CALENDAR" {
                    *src = "CALENDAR_ENRICHED";
                }
            }
            let current_origin = crate::schedule::infer_origin_country(
                &subj.names.original,
                subj.names.zh.as_deref(),
                &subj.tags,
                None,
                None,
                false,
            );
            if current_origin == "UNKNOWN" && needs_live_meta.len() < 40 {
                if let Some(bgm_id) = subj
                    .external_refs
                    .iter()
                    .find(|r| r.provider == "bangumi")
                    .and_then(|r| r.external_id.parse::<i64>().ok())
                {
                    needs_live_meta.push((id.clone(), bgm_id));
                }
            }
        }

        for (id, bgm_id) in needs_live_meta {
            if let Some(full) = self.bgm.get_subject(bgm_id).await {
                if let Some((existing, _wd, src)) = merged.get_mut(&id) {
                    if !full.tags.is_empty() {
                        existing.tags = full.tags;
                        if *src == "CALENDAR" {
                            *src = "CALENDAR_ENRICHED";
                        }
                    }
                    if existing.total_episodes.is_none() {
                        existing.total_episodes = full.total_episodes;
                    }
                    if existing.format == "OTHER" && full.format != "OTHER" {
                        existing.format = full.format;
                    }
                }
            }
        }

        let entries: Vec<ScheduleOverlayEntry> = merged
            .into_values()
            .map(|(subj, weekday_hint, src)| {
                let broadcast = compute_broadcast_info(
                    &BroadcastComputeInput {
                        name: &subj.names.original,
                        name_cn: subj.names.zh.as_deref(),
                        tags: &subj.tags,
                        air_date: subj.air_date.as_deref(),
                        max_episode_air_date: None,
                        total_episodes: subj.total_episodes,
                        broadcast_weekday_hint: weekday_hint,
                        broadcast_time_hint: None,
                        tv_station_hint: None,
                        country_hint: None,
                    },
                    cutoff,
                );
                let summary = SubjectSummary {
                    id: subj.id,
                    work_id: None,
                    media_type: subj.media_type,
                    format: subj.format,
                    names: subj.names,
                    air_date: subj.air_date,
                    total_episodes: subj.total_episodes,
                    score: subj.score,
                    rank: subj.rank,
                    images: subj.images,
                    external_refs: subj.external_refs,
                    broadcast: Some(broadcast.clone()),
                };
                ScheduleOverlayEntry {
                    subject: summary,
                    broadcast,
                    nsfw: subj.nsfw,
                    source: src.to_string(),
                    synced_at: now_str.clone(),
                    expires_at: expires_at.clone(),
                }
            })
            .collect();

        let upserted = self
            .registry
            .upsert_schedule_overlay_batch(&entries)
            .await?;

        // Daily (24h-throttled) background refresh of `/v0/episodes` into `live_episodes`
        // (48h TTL, persisted to Neon + local SQLite mirror) for current + upcoming season anime
        // so episode counts, titles, and schedule changes stay fresh between weekly snapshots.
        const DAILY_EPISODE_REFRESH_SECS: i64 = 86_400;
        const LIVE_EPISODES_TTL_SECS: i64 = 48 * 3_600;
        const MAX_EPISODE_REFRESH_PER_RUN: usize = 200;

        let overlay_subject_ids: Vec<String> =
            entries.iter().map(|e| e.subject.id.clone()).collect();
        let existing_eps_map = self
            .registry
            .get_live_episodes_batch(&overlay_subject_ids)
            .await
            .unwrap_or_default();

        let mut ep_refresh_targets: Vec<(String, i64)> = Vec::new();
        for entry in &entries {
            if ep_refresh_targets.len() >= MAX_EPISODE_REFRESH_PER_RUN {
                break;
            }
            let Some(bgm_id) = entry
                .subject
                .external_refs
                .iter()
                .find(|r| r.provider == "bangumi" && r.entity_type == "subject")
                .and_then(|r| r.external_id.parse::<i64>().ok())
            else {
                continue;
            };
            let fresh_within_24h = existing_eps_map
                .get(&entry.subject.id)
                .map(|cached| {
                    if cached.is_expired() || cached.value.is_empty() {
                        return false;
                    }
                    let age_ok = chrono::DateTime::parse_from_rfc3339(&cached.fetched_at)
                        .map(|dt| {
                            (now - dt.with_timezone(&Utc)).num_seconds()
                                < DAILY_EPISODE_REFRESH_SECS
                        })
                        .unwrap_or(false);
                    // Even within 24h, refresh immediately if overlay totalEpisodes changed.
                    let count_matches = match entry.subject.total_episodes {
                        Some(exp) if exp > 0 => {
                            let main_cnt = cached
                                .value
                                .iter()
                                .filter(|e| e.episode_type.eq_ignore_ascii_case("MAIN"))
                                .count() as i64;
                            main_cnt == exp
                        }
                        _ => true,
                    };
                    age_ok && count_matches
                })
                .unwrap_or(false);

            if !fresh_within_24h {
                ep_refresh_targets.push((entry.subject.id.clone(), bgm_id));
            }
        }

        let mut episodes_refreshed = 0usize;
        for (aks_id, bgm_id) in ep_refresh_targets {
            if let Some(live_eps) = self.bgm.get_episodes(bgm_id).await {
                if !live_eps.is_empty()
                    && self
                        .registry
                        .put_live_episodes(&aks_id, &live_eps, LIVE_EPISODES_TTL_SECS)
                        .await
                        .is_ok()
                {
                    episodes_refreshed += 1;
                }
            }
        }

        Ok(ScheduleSyncResponse {
            skipped: false,
            calendar_count,
            search_window_count,
            upserted,
            episodes_refreshed,
            window_start,
            window_end,
            synced_at: now_str,
        })
    }
}

fn subject_from_schedule_overlay(ov: &ScheduleOverlayEntry) -> Subject {
    Subject {
        id: ov.subject.id.clone(),
        work_id: ov.subject.work_id.clone(),
        media_type: ov.subject.media_type.clone(),
        format: ov.subject.format.clone(),
        names: ov.subject.names.clone(),
        air_date: ov.subject.air_date.clone(),
        total_episodes: ov.subject.total_episodes,
        main_episode_count: None,
        aired_episode_count: None,
        duration: None,
        score: ov.subject.score,
        rank: ov.subject.rank,
        nsfw: ov.nsfw,
        summary: None,
        tags: Vec::new(),
        images: ov.subject.images.clone(),
        official_website: None,
        external_refs: ov.subject.external_refs.clone(),
        episodes: None,
        relations: None,
        staff: None,
        characters: None,
        work: None,
        work_members: None,
        broadcast: Some(ov.broadcast.clone()),
    }
}

fn apply_schedule_overlay_to_subject(subject: &mut Subject, ov: &ScheduleOverlayEntry) {
    if ov.subject.total_episodes.is_some() {
        subject.total_episodes = ov.subject.total_episodes;
    }
    if ov.subject.air_date.is_some() {
        subject.air_date = ov.subject.air_date.clone();
    }
    if ov.subject.score.is_some() {
        subject.score = ov.subject.score;
    }
    if ov.subject.rank.is_some() {
        subject.rank = ov.subject.rank;
    }
    if subject.images.is_none() && ov.subject.images.is_some() {
        subject.images = ov.subject.images.clone();
    }
    if subject.names.zh.is_none() && ov.subject.names.zh.is_some() {
        subject.names.zh = ov.subject.names.zh.clone();
    }
    match subject.broadcast.as_mut() {
        Some(existing_b) => {
            if ov.broadcast.origin_country != "UNKNOWN" {
                existing_b.origin_country = ov.broadcast.origin_country.clone();
            }
            if ov.broadcast.broadcast_weekday.is_some() {
                existing_b.broadcast_weekday = ov.broadcast.broadcast_weekday;
            }
            if ov.broadcast.debut_season.is_some() {
                existing_b.debut_season = ov.broadcast.debut_season.clone();
            }
            if ov.broadcast.premiere_month.is_some() {
                existing_b.premiere_month = ov.broadcast.premiere_month.clone();
            }
            if ov.broadcast.end_date.is_some() {
                existing_b.end_date = ov.broadcast.end_date.clone();
            }
            if ov.broadcast.end_season.is_some() {
                existing_b.end_season = ov.broadcast.end_season.clone();
            }
            if ov.broadcast.run_type != "UNKNOWN" {
                existing_b.run_type = ov.broadcast.run_type.clone();
            }
            if !ov.broadcast.airing_seasons.is_empty() {
                existing_b.airing_seasons = ov.broadcast.airing_seasons.clone();
                existing_b.airing_seasons_truncated = ov.broadcast.airing_seasons_truncated;
            }
            if ov.broadcast.cour_count.is_some() {
                existing_b.cour_count = ov.broadcast.cour_count;
            }
        }
        None => {
            subject.broadcast = Some(ov.broadcast.clone());
        }
    }
}

fn not_found_item(input: &crate::models::ResolveExternalRefInput) -> ResolvedExternalItem {
    ResolvedExternalItem {
        input: input.clone(),
        aks_id: None,
        entity_type: None,
        match_status: "NOT_FOUND".to_string(),
        summary: None,
    }
}

fn futures_fallback_bgm_id(_registry: &Arc<dyn RegistryStore>, _subject_id: &str) -> Option<i64> {
    None
}
