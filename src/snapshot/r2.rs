use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::R2Config;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotManifest {
    pub version: String,
    pub built_at: String,
    pub object_key: String,
    pub sha256: String,
    pub compressed_bytes: u64,
    pub uncompressed_bytes: u64,
    pub schema_version: String,
}

/// Minimal AWS SigV4 client for Cloudflare R2 (PUT / GET / HEAD).
#[derive(Clone)]
pub struct R2Client {
    config: R2Config,
    http: reqwest::Client,
}

impl R2Client {
    pub fn new(config: R2Config) -> Result<Self> {
        let http = reqwest::Client::builder()
            .build()
            .context("Failed to create R2 HTTP client")?;
        Ok(Self { config, http })
    }

    pub fn key(&self, relative: &str) -> String {
        let rel = relative.trim_start_matches('/');
        if self.config.prefix.is_empty() {
            rel.to_string()
        } else {
            format!("{}/{rel}", self.config.prefix)
        }
    }

    pub fn manifest_key(&self) -> String {
        self.key("manifest.json")
    }

    fn object_url(&self, key: &str) -> String {
        format!(
            "{}/{}/{}",
            self.config.endpoint,
            self.config.bucket,
            key.trim_start_matches('/')
        )
    }

    fn sign_headers(
        &self,
        method: &str,
        url_str: &str,
        payload_hash: &str,
        content_type: Option<&str>,
    ) -> Result<HeaderMap> {
        let parsed = url::Url::parse(url_str)?;
        let host = parsed.host_str().context("R2 URL missing host")?;
        let host_header = match parsed.port() {
            Some(p) => format!("{host}:{p}"),
            None => host.to_string(),
        };
        let canonical_uri = parsed.path();
        let canonical_query = parsed.query().unwrap_or("");

        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let mut canonical_headers = format!(
            "host:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
        );
        let mut signed_headers = "host;x-amz-content-sha256;x-amz-date".to_string();
        if let Some(ct) = content_type {
            canonical_headers = format!(
                "content-type:{ct}\nhost:{host_header}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n"
            );
            signed_headers = "content-type;host;x-amz-content-sha256;x-amz-date".to_string();
        }

        let canonical_request = format!(
            "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        let req_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.config.region);
        let string_to_sign =
            format!("AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{req_hash}");

        let k_date = hmac_sha256(
            format!("AWS4{}", self.config.secret_access_key).as_bytes(),
            date_stamp.as_bytes(),
        )?;
        let k_region = hmac_sha256(&k_date, self.config.region.as_bytes())?;
        let k_service = hmac_sha256(&k_region, b"s3")?;
        let k_signing = hmac_sha256(&k_service, b"aws4_request")?;
        let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes())?);

        let auth_value = format!(
            "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
            self.config.access_key_id
        );

        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_str(&auth_value)?);
        headers.insert(
            HeaderName::from_static("x-amz-date"),
            HeaderValue::from_str(&amz_date)?,
        );
        headers.insert(
            HeaderName::from_static("x-amz-content-sha256"),
            HeaderValue::from_str(payload_hash)?,
        );
        if let Some(ct) = content_type {
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(ct)?);
        }
        Ok(headers)
    }

    pub async fn put_bytes(&self, key: &str, bytes: Vec<u8>, content_type: &str) -> Result<()> {
        let url = self.object_url(key);
        let payload_hash = hex::encode(Sha256::digest(&bytes));
        let headers = self.sign_headers("PUT", &url, &payload_hash, Some(content_type))?;
        let resp = self
            .http
            .put(&url)
            .headers(headers)
            .body(bytes)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 PUT {key} failed with {status}: {text}");
        }
        Ok(())
    }

    pub async fn put_file(&self, key: &str, path: &Path, content_type: &str) -> Result<String> {
        let bytes = std::fs::read(path)?;
        let sha = hex::encode(Sha256::digest(&bytes));
        self.put_bytes(key, bytes, content_type).await?;
        Ok(sha)
    }

    pub async fn get_bytes(&self, key: &str) -> Result<Vec<u8>> {
        let url = self.object_url(key);
        let payload_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("GET", &url, &payload_hash, None)?;
        let resp = self.http.get(&url).headers(headers).send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("R2 GET {key} failed with {status}: {text}");
        }
        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn head_exists(&self, key: &str) -> Result<bool> {
        let url = self.object_url(key);
        let payload_hash = hex::encode(Sha256::digest(b""));
        let headers = self.sign_headers("HEAD", &url, &payload_hash, None)?;
        let resp = self.http.head(&url).headers(headers).send().await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(false);
        }
        Ok(resp.status().is_success())
    }

    pub async fn fetch_manifest(&self) -> Result<SnapshotManifest> {
        let bytes = self.get_bytes(&self.manifest_key()).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub async fn upload_snapshot(
        &self,
        version: &str,
        db_path: &Path,
        zst_temp_path: &Path,
    ) -> Result<SnapshotManifest> {
        let (uncompressed_bytes, compressed_bytes, sha256) =
            compress_zstd_with_sha256(db_path, zst_temp_path, 3)?;
        let object_key = self.key(&format!("snapshots/{version}/archive.db.zst"));
        self.put_file(&object_key, zst_temp_path, "application/zstd")
            .await?;
        let manifest = SnapshotManifest {
            version: version.to_string(),
            built_at: Utc::now().to_rfc3339(),
            object_key,
            sha256,
            compressed_bytes,
            uncompressed_bytes,
            schema_version: crate::db::archive::ARCHIVE_SCHEMA_VERSION.to_string(),
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        self.put_bytes(&self.manifest_key(), manifest_bytes, "application/json")
            .await?;
        Ok(manifest)
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(key).context("Invalid HMAC key")?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

pub fn compress_zstd_with_sha256(src: &Path, dst: &Path, level: i32) -> Result<(u64, u64, String)> {
    let uncompressed_bytes = std::fs::metadata(src)?.len();
    let mut input = File::open(src)?;
    let out_file = File::create(dst)?;
    let mut encoder = zstd::stream::Encoder::new(out_file, level)?;
    std::io::copy(&mut input, &mut encoder)?;
    let mut out_file = encoder.finish()?;
    out_file.flush()?;
    drop(out_file);

    let (compressed_bytes, sha256) = file_size_and_sha256(dst)?;
    Ok((uncompressed_bytes, compressed_bytes, sha256))
}

pub fn decompress_zstd_verified(src: &Path, dst: &Path, expected_sha256: &str) -> Result<()> {
    let (_, actual_sha) = file_size_and_sha256(src)?;
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        bail!("Snapshot SHA256 mismatch: expected {expected_sha256}, got {actual_sha}");
    }
    let input = File::open(src)?;
    let mut decoder = zstd::stream::Decoder::new(input)?;
    let mut out = File::create(dst)?;
    std::io::copy(&mut decoder, &mut out)?;
    out.flush()?;
    Ok(())
}

pub fn file_size_and_sha256(path: &Path) -> Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    Ok((total, hex::encode(hasher.finalize())))
}
