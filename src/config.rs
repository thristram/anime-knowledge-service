use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{bail, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotSourceMode {
    Local,
    R2,
}

impl FromStr for SnapshotSourceMode {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "local" | "" => Ok(Self::Local),
            "r2" => Ok(Self::R2),
            other => bail!("Invalid SNAPSHOT_SOURCE '{other}': expected 'local' or 'r2'"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct R2Config {
    pub endpoint: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub prefix: String,
    pub region: String,
}

impl R2Config {
    pub fn from_env() -> Option<Self> {
        let endpoint = env_non_empty("R2_ENDPOINT")?;
        let bucket = env_non_empty("R2_BUCKET")?;
        let access_key_id = env_non_empty("R2_ACCESS_KEY_ID")?;
        let secret_access_key = env_non_empty("R2_SECRET_ACCESS_KEY")?;
        let prefix = env_or("R2_PREFIX", "aks").trim_matches('/').to_string();
        let region = env_or("R2_REGION", "auto");
        let (normalized_endpoint, stripped_bucket) = normalize_r2_endpoint(&endpoint, &bucket);
        if stripped_bucket {
            tracing::warn!(
                "R2_ENDPOINT included trailing '/{bucket}' suffix; stripping it to avoid double bucket path"
            );
        }
        Some(Self {
            endpoint: normalized_endpoint,
            bucket,
            access_key_id,
            secret_access_key,
            prefix,
            region,
        })
    }
}

pub fn normalize_r2_endpoint(endpoint: &str, bucket: &str) -> (String, bool) {
    let trimmed = endpoint.trim().trim_end_matches('/');
    let bucket_trimmed = bucket.trim().trim_matches('/');
    if !bucket_trimmed.is_empty() {
        let suffix = format!("/{bucket_trimmed}");
        if let Some(stripped) = trimmed.strip_suffix(&suffix) {
            return (stripped.trim_end_matches('/').to_string(), true);
        }
    }
    (trimmed.to_string(), false)
}

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub bgm_api_base: String,
    pub bgm_next_api_base: String,
    pub bgm_access_token: Option<String>,
    pub bgm_user_agent: String,
    pub tmdb_api_base: String,
    pub tmdb_access_token: Option<String>,
    pub jikan_api_base: String,
    pub timeout_ms: u64,
    pub negative_cache_ttl_secs: i64,
    pub live_cache_ttl_secs: i64,
    pub failure_threshold: u32,
    pub open_seconds: u64,
}

impl ProviderConfig {
    pub fn from_env() -> Self {
        Self {
            bgm_api_base: env_or("BGM_API_BASE", "https://api.bgm.tv")
                .trim_end_matches('/')
                .to_string(),
            bgm_next_api_base: env_or("BGM_NEXT_API_BASE", "https://next.bgm.tv/p1")
                .trim_end_matches('/')
                .to_string(),
            bgm_access_token: env_non_empty("BGM_ACCESS_TOKEN"),
            bgm_user_agent: env_or(
                "BGM_USER_AGENT",
                "anime-knowledge-service/0.1 (https://github.com/thristram/anime-knowledge-service)",
            ),
            tmdb_api_base: env_or("TMDB_API_BASE", "https://api.themoviedb.org/3")
                .trim_end_matches('/')
                .to_string(),
            tmdb_access_token: env_non_empty("TMDB_ACCESS_TOKEN"),
            jikan_api_base: env_or("JIKAN_API_BASE", "https://api.jikan.moe/v4")
                .trim_end_matches('/')
                .to_string(),
            timeout_ms: env_parse("PROVIDER_TIMEOUT_MS", 8_000),
            negative_cache_ttl_secs: env_parse("PROVIDER_NEGATIVE_CACHE_TTL_SECONDS", 1_800),
            live_cache_ttl_secs: env_parse("PROVIDER_LIVE_CACHE_TTL_SECONDS", 86_400),
            failure_threshold: env_parse("PROVIDER_FAILURE_THRESHOLD", 5),
            open_seconds: env_parse("PROVIDER_OPEN_SECONDS", 60),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AuthConfig {
    pub legacy_auth_token: Option<String>,
    pub read_token: Option<String>,
    pub write_token: Option<String>,
    pub admin_token: Option<String>,
    pub oidc_issuer: Option<String>,
    pub oidc_jwks_uri: Option<String>,
    pub oidc_audience: Option<String>,
    pub curator_identities: Vec<String>,
    pub admin_identities: Vec<String>,
}

impl AuthConfig {
    pub fn from_env() -> Self {
        Self {
            legacy_auth_token: env_non_empty("AKS_AUTH_TOKEN"),
            read_token: env_non_empty("AKS_READ_TOKEN"),
            write_token: env_non_empty("AKS_WRITE_TOKEN"),
            admin_token: env_non_empty("AKS_ADMIN_TOKEN"),
            oidc_issuer: env_non_empty("OIDC_ISSUER").map(|s| s.trim_end_matches('/').to_string()),
            oidc_jwks_uri: env_non_empty("OIDC_JWKS_URI"),
            oidc_audience: env_non_empty("OIDC_AUDIENCE"),
            curator_identities: env_csv("AKS_CURATOR_SUBS"),
            admin_identities: env_csv("AKS_ADMIN_SUBS"),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.legacy_auth_token.is_some()
            || self.read_token.is_some()
            || self.write_token.is_some()
            || self.admin_token.is_some()
            || self.oidc_issuer.is_some()
    }

    pub fn has_strong_static_token(&self) -> bool {
        [
            &self.legacy_auth_token,
            &self.read_token,
            &self.write_token,
            &self.admin_token,
        ]
        .iter()
        .any(|opt| opt.as_deref().map(|t| t.len() >= 32).unwrap_or(false))
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub auth_token: Option<String>,
    pub auth: AuthConfig,
    pub data_root: PathBuf,
    pub registry_db_url: Option<String>,
    pub registry_mirror_enabled: bool,
    pub registry_mirror_sync_seconds: u64,
    pub max_body_bytes: usize,
    pub snapshot_source: SnapshotSourceMode,
    pub snapshot_poll_seconds: u64,
    pub season_cutoff_day: u32,
    pub schedule_sync_interval_seconds: u64,
    pub bangumi_archive_release_url: String,
    pub fribb_anime_lists_url: String,
    pub r2: Option<R2Config>,
    pub providers: ProviderConfig,
}

impl AppConfig {
    pub fn from_env() -> Result<Self> {
        let host = env_or("AKS_HOST", "127.0.0.1");
        let port = env_parse("AKS_PORT", 4320u16);
        let auth = AuthConfig::from_env();
        let auth_token = auth.legacy_auth_token.clone();
        let data_root = PathBuf::from(env_or("AKS_DATA_ROOT", "./data"));
        let registry_db_url = env_non_empty("REGISTRY_DB_URL");
        let registry_mirror_enabled = env_parse("REGISTRY_MIRROR_ENABLED", true);
        let registry_mirror_sync_seconds = env_parse("REGISTRY_MIRROR_SYNC_SECONDS", 600u64);
        let max_body_bytes = env_parse("AKS_MAX_BODY_BYTES", 2 * 1024 * 1024usize);
        let snapshot_source = SnapshotSourceMode::from_str(&env_or("SNAPSHOT_SOURCE", "local"))?;
        let snapshot_poll_seconds = env_parse("SNAPSHOT_POLL_SECONDS", 0u64);
        let season_cutoff_day = env_parse(
            "AKS_SEASON_CUTOFF_DAY",
            crate::schedule::DEFAULT_SEASON_CUTOFF_DAY,
        )
        .clamp(1, 25);
        let schedule_sync_interval_seconds = env_parse("SCHEDULE_SYNC_INTERVAL_SECONDS", 0u64);
        let bangumi_archive_release_url = env_or(
            "BANGUMI_ARCHIVE_RELEASE_URL",
            "https://api.github.com/repos/bangumi/Archive/releases/latest",
        );
        let fribb_anime_lists_url = env_non_empty("COMMUNITY_MAPPINGS_URL").unwrap_or_else(|| {
            env_or(
                "FRIBB_ANIME_LISTS_URL",
                "https://rhilip.github.io/BangumiExtLinker/data/anime_map.json",
            )
        });
        let r2 = R2Config::from_env();
        let providers = ProviderConfig::from_env();

        Ok(Self {
            host,
            port,
            auth_token,
            auth,
            data_root,
            registry_db_url,
            registry_mirror_enabled,
            registry_mirror_sync_seconds,
            max_body_bytes,
            snapshot_source,
            snapshot_poll_seconds,
            season_cutoff_day,
            schedule_sync_interval_seconds,
            bangumi_archive_release_url,
            fribb_anime_lists_url,
            r2,
            providers,
        })
    }

    pub fn validate_for_serve(&self) -> Result<()> {
        if !is_loopback_host(&self.host) {
            let has_oidc = self.auth.oidc_issuer.is_some();
            let has_legacy = self
                .auth_token
                .as_deref()
                .map(|t| t.len() >= 32)
                .unwrap_or(false);
            if !has_oidc && !has_legacy && !self.auth.has_strong_static_token() {
                bail!(
                    "Non-loopback host '{}' requires OIDC_ISSUER or at least one static token (AKS_AUTH_TOKEN / AKS_READ_TOKEN / AKS_WRITE_TOKEN / AKS_ADMIN_TOKEN, min 32 chars)",
                    self.host
                );
            }
        }
        if self.snapshot_source == SnapshotSourceMode::R2 && self.r2.is_none() {
            bail!("SNAPSHOT_SOURCE=r2 requires R2_ENDPOINT, R2_BUCKET, R2_ACCESS_KEY_ID, and R2_SECRET_ACCESS_KEY");
        }
        Ok(())
    }

    pub fn imports_dir(&self) -> PathBuf {
        self.data_root.join("imports")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.data_root.join("snapshots")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.data_root.join("staging")
    }

    pub fn active_file(&self) -> PathBuf {
        self.data_root.join("active.json")
    }

    pub fn registry_db_path(&self) -> PathBuf {
        self.data_root.join("registry.db")
    }

    pub fn registry_mirror_db_path(&self) -> PathBuf {
        self.data_root.join("registry_mirror.db")
    }
}

pub fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn env_csv(key: &str) -> Vec<String> {
    env_non_empty(key)
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn env_or(key: &str, default: &str) -> String {
    env_non_empty(key).unwrap_or_else(|| default.to_string())
}

fn env_parse<T: FromStr>(key: &str, default: T) -> T {
    env_non_empty(key)
        .and_then(|v| v.parse::<T>().ok())
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::normalize_r2_endpoint;

    #[test]
    fn test_normalize_r2_endpoint_strips_bucket_suffix() {
        assert_eq!(
            normalize_r2_endpoint("https://abc123.r2.cloudflarestorage.com", "aks-snapshots"),
            ("https://abc123.r2.cloudflarestorage.com".to_string(), false)
        );
        assert_eq!(
            normalize_r2_endpoint("https://abc123.r2.cloudflarestorage.com/", "aks-snapshots"),
            ("https://abc123.r2.cloudflarestorage.com".to_string(), false)
        );
        assert_eq!(
            normalize_r2_endpoint(
                "https://abc123.r2.cloudflarestorage.com/aks-snapshots",
                "aks-snapshots"
            ),
            ("https://abc123.r2.cloudflarestorage.com".to_string(), true)
        );
        assert_eq!(
            normalize_r2_endpoint(
                "https://abc123.r2.cloudflarestorage.com/aks-snapshots/",
                "aks-snapshots"
            ),
            ("https://abc123.r2.cloudflarestorage.com".to_string(), true)
        );
    }
}
