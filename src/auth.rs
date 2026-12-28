use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::sync::RwLock;

use crate::config::AuthConfig;
use crate::error::{AksError, AksResult};

const JWKS_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuthTier {
    Read = 1,
    Write = 2,
    Admin = 3,
}

#[derive(Debug, Clone)]
pub struct AuthPrincipal {
    pub tier: AuthTier,
    pub actor: String,
    pub is_oidc: bool,
    pub allow_live_upstream: bool,
}

impl AuthPrincipal {
    pub fn anonymous_local() -> Self {
        Self {
            tier: AuthTier::Admin,
            actor: "anonymous:local".to_string(),
            is_oidc: false,
            allow_live_upstream: true,
        }
    }
}

struct CachedJwks {
    jwks_uri: String,
    keys: JwkSet,
    fetched_at: Instant,
}

pub struct AuthVerifier {
    config: AuthConfig,
    http: reqwest::Client,
    jwks_cache: RwLock<Option<CachedJwks>>,
}

#[derive(Debug, Deserialize)]
struct OidcDiscovery {
    jwks_uri: String,
}

#[derive(Debug, Deserialize)]
struct JwtClaims {
    iss: String,
    sub: String,
    #[allow(dead_code)]
    exp: usize,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    role: Option<Value>,
    #[serde(default)]
    roles: Option<Value>,
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

fn is_allowed_alg(alg: Algorithm) -> bool {
    matches!(alg, Algorithm::EdDSA | Algorithm::RS256 | Algorithm::ES256)
}

fn claim_contains_value(val: Option<&Value>, target: &str) -> bool {
    match val {
        Some(Value::String(s)) => s
            .split(|c: char| c.is_whitespace() || c == ',')
            .any(|part| part.eq_ignore_ascii_case(target)),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .any(|part| part.eq_ignore_ascii_case(target)),
        _ => false,
    }
}

fn identity_matches(allowlist: &[String], issuer: &str, sub: &str) -> bool {
    let composite = format!("{issuer}|{sub}");
    allowlist.iter().any(|entry| {
        if entry.contains('|') {
            entry == &composite
        } else {
            entry == sub
        }
    })
}

impl AuthVerifier {
    pub fn new(config: AuthConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            jwks_cache: RwLock::new(None),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.is_enabled()
    }

    pub async fn verify_bearer(&self, token: &str) -> AksResult<AuthPrincipal> {
        let supplied = token.trim();
        if supplied.is_empty() {
            return Err(AksError::Unauthorized("Missing bearer token".to_string()));
        }

        // 1. Static scoped tokens (constant-time checks)
        if let Some(expected) = self.config.admin_token.as_deref() {
            if ct_eq(supplied, expected) {
                return Ok(AuthPrincipal {
                    tier: AuthTier::Admin,
                    actor: "token:admin".to_string(),
                    is_oidc: false,
                    allow_live_upstream: true,
                });
            }
        }
        if let Some(expected) = self.config.legacy_auth_token.as_deref() {
            if ct_eq(supplied, expected) {
                return Ok(AuthPrincipal {
                    tier: AuthTier::Admin,
                    actor: "token:legacy".to_string(),
                    is_oidc: false,
                    allow_live_upstream: true,
                });
            }
        }
        if let Some(expected) = self.config.write_token.as_deref() {
            if ct_eq(supplied, expected) {
                return Ok(AuthPrincipal {
                    tier: AuthTier::Write,
                    actor: "token:write".to_string(),
                    is_oidc: false,
                    allow_live_upstream: true,
                });
            }
        }
        if let Some(expected) = self.config.read_token.as_deref() {
            if ct_eq(supplied, expected) {
                return Ok(AuthPrincipal {
                    tier: AuthTier::Read,
                    actor: "token:read".to_string(),
                    is_oidc: false,
                    allow_live_upstream: false,
                });
            }
        }

        // 2. Generic OIDC JWT verification via JWKS
        if let Some(issuer) = self.config.oidc_issuer.as_deref() {
            return self.verify_oidc_jwt(supplied, issuer).await;
        }

        Err(AksError::Unauthorized("Invalid bearer token".to_string()))
    }

    async fn resolve_jwks_uri(&self, issuer: &str) -> AksResult<String> {
        if let Some(explicit) = self.config.oidc_jwks_uri.as_deref() {
            return Ok(explicit.to_string());
        }
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let doc: OidcDiscovery = self
            .http
            .get(&discovery_url)
            .send()
            .await
            .map_err(|e| AksError::Unauthorized(format!("OIDC discovery failed: {e}")))?
            .error_for_status()
            .map_err(|e| AksError::Unauthorized(format!("OIDC discovery HTTP error: {e}")))?
            .json()
            .await
            .map_err(|e| AksError::Unauthorized(format!("OIDC discovery JSON invalid: {e}")))?;
        Ok(doc.jwks_uri)
    }

    async fn load_jwks(&self, issuer: &str, force_refresh: bool) -> AksResult<JwkSet> {
        if !force_refresh {
            let guard = self.jwks_cache.read().await;
            if let Some(cached) = guard.as_ref() {
                if cached.fetched_at.elapsed() < JWKS_TTL {
                    return Ok(cached.keys.clone());
                }
            }
        }

        let jwks_uri = {
            let guard = self.jwks_cache.read().await;
            guard.as_ref().map(|c| c.jwks_uri.clone())
        };
        let uri = match jwks_uri {
            Some(existing) if !force_refresh => existing,
            _ => self.resolve_jwks_uri(issuer).await?,
        };

        let keys: JwkSet = self
            .http
            .get(&uri)
            .send()
            .await
            .map_err(|e| AksError::Unauthorized(format!("JWKS fetch failed: {e}")))?
            .error_for_status()
            .map_err(|e| AksError::Unauthorized(format!("JWKS HTTP error: {e}")))?
            .json()
            .await
            .map_err(|e| AksError::Unauthorized(format!("JWKS JSON invalid: {e}")))?;

        let mut guard = self.jwks_cache.write().await;
        *guard = Some(CachedJwks {
            jwks_uri: uri,
            keys: keys.clone(),
            fetched_at: Instant::now(),
        });
        Ok(keys)
    }

    fn select_jwk<'a>(&self, jwks: &'a JwkSet, kid: Option<&str>) -> Option<&'a Jwk> {
        if let Some(k) = kid {
            jwks.find(k)
        } else {
            jwks.keys.first()
        }
    }

    async fn verify_oidc_jwt(
        &self,
        token: &str,
        expected_issuer: &str,
    ) -> AksResult<AuthPrincipal> {
        let header = decode_header(token)
            .map_err(|e| AksError::Unauthorized(format!("Invalid JWT header: {e}")))?;
        if !is_allowed_alg(header.alg) {
            return Err(AksError::Unauthorized(format!(
                "Disallowed JWT algorithm: {:?}",
                header.alg
            )));
        }

        let mut jwks = self.load_jwks(expected_issuer, false).await?;
        let mut jwk = self.select_jwk(&jwks, header.kid.as_deref());
        if jwk.is_none() && header.kid.is_some() {
            // Single forced refresh on unknown kid to support key rotation.
            jwks = self.load_jwks(expected_issuer, true).await?;
            jwk = self.select_jwk(&jwks, header.kid.as_deref());
        }
        let Some(jwk) = jwk else {
            return Err(AksError::Unauthorized(
                "No matching JWK found for token".to_string(),
            ));
        };

        let decoding_key = DecodingKey::from_jwk(jwk)
            .map_err(|e| AksError::Unauthorized(format!("Invalid JWK key: {e}")))?;

        let mut validation = Validation::new(header.alg);
        validation.set_issuer(&[expected_issuer]);
        validation.set_required_spec_claims(&["exp", "iss", "sub"]);
        if let Some(aud) = self.config.oidc_audience.as_deref() {
            validation.set_audience(&[aud]);
        } else {
            validation.validate_aud = false;
        }

        let token_data = decode::<JwtClaims>(token, &decoding_key, &validation)
            .map_err(|e| AksError::Unauthorized(format!("JWT verification failed: {e}")))?;
        let claims = token_data.claims;
        if claims.sub.trim().is_empty() || claims.iss.trim_end_matches('/') != expected_issuer {
            return Err(AksError::Unauthorized(
                "Invalid JWT identity claims".to_string(),
            ));
        }

        let is_admin =
            identity_matches(&self.config.admin_identities, expected_issuer, &claims.sub)
                || claim_contains_value(claims.role.as_ref(), "admin")
                || claim_contains_value(claims.role.as_ref(), "aks:admin")
                || claim_contains_value(claims.roles.as_ref(), "admin")
                || claim_contains_value(claims.roles.as_ref(), "aks:admin");
        let is_curator = identity_matches(
            &self.config.curator_identities,
            expected_issuer,
            &claims.sub,
        ) || claims
            .scope
            .as_deref()
            .map(|s| s.split_whitespace().any(|sc| sc == "aks:write"))
            .unwrap_or(false);

        let tier = if is_admin {
            AuthTier::Admin
        } else if is_curator {
            AuthTier::Write
        } else {
            AuthTier::Read
        };

        Ok(AuthPrincipal {
            allow_live_upstream: tier >= AuthTier::Write,
            tier,
            actor: format!("oidc:{expected_issuer}|{}", claims.sub),
            is_oidc: true,
        })
    }
}

pub async fn require_tier(
    State((verifier, required_tier)): State<(Arc<AuthVerifier>, AuthTier)>,
    mut req: Request,
    next: Next,
) -> Response {
    if !verifier.is_enabled() {
        req.extensions_mut()
            .insert(AuthPrincipal::anonymous_local());
        return next.run(req).await;
    }

    let supplied = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        });

    let Some(token) = supplied else {
        return AksError::Unauthorized("Missing or invalid bearer token".to_string())
            .into_response();
    };

    let principal = match verifier.verify_bearer(token).await {
        Ok(p) => p,
        Err(err) => return err.into_response(),
    };

    if principal.tier < required_tier {
        return AksError::Forbidden(format!(
            "Insufficient permissions: requires {:?}, caller has {:?}",
            required_tier, principal.tier
        ))
        .into_response();
    }

    req.extensions_mut().insert(principal);
    next.run(req).await
}
