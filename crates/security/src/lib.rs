use chrono::Utc;
use domain::DomainError;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Mutex;
use subtle::ConstantTimeEq;
use utoipa::ToSchema;

type HmacSha256 = Hmac<Sha256>;

/// Redacting wrapper for API keys / secrets so they never leak to logs.
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(v: impl Into<String>) -> Self {
        Self(v.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[REDACTED]")
    }
}

/// Exact Muse from Meta & external OpenAPI permission matrix (PRD Doc 06 Sec 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApiScope {
    ReadMarket,
    RunAnalysis,
    RunBacktest,
    PaperTrading,
    ReadPerformance,
    ProposeStrategyChange,
    // Strictly forbidden operations for external OpenAPI/Muse callers:
    LiveOrderExecution,
    ResetKillSwitch,
    SshAccess,
    ReadExchangeSecrets,
    Withdrawal,
}

impl ApiScope {
    /// Hard policy boundary: external connectors like Muse can NEVER be granted these scopes.
    pub fn is_permanently_forbidden_for_external(self) -> bool {
        matches!(
            self,
            ApiScope::LiveOrderExecution
                | ApiScope::ResetKillSwitch
                | ApiScope::SshAccess
                | ApiScope::ReadExchangeSecrets
                | ApiScope::Withdrawal
        )
    }

    pub fn default_muse_scopes() -> HashSet<ApiScope> {
        HashSet::from([
            ApiScope::ReadMarket,
            ApiScope::RunAnalysis,
            ApiScope::RunBacktest,
            ApiScope::PaperTrading,
            ApiScope::ReadPerformance,
            ApiScope::ProposeStrategyChange,
        ])
    }
}

#[derive(Debug, Clone)]
pub struct ScopedToken {
    pub token_id: String,
    pub bearer_token_hash: String,
    pub hmac_secret: SecretString,
    pub scopes: HashSet<ApiScope>,
    pub active: bool,
}

/// Bounded in-memory replay-protection cache (caps at 4096 entries for 4 GB VPS RAM safety).
#[derive(Debug, Default)]
struct ReplayCache {
    seen: HashMap<String, i64>,
}

impl ReplayCache {
    fn check_and_record(&mut self, fingerprint: String, now: i64, window_secs: i64) -> bool {
        // Evict expired signatures first
        self.seen.retain(|_, &mut ts| (now - ts).abs() <= window_secs);
        if self.seen.contains_key(&fingerprint) {
            return false; // Replay detected!
        }
        if self.seen.len() >= 4096 {
            // Bounded memory safety: evict oldest quarter
            let mut entries: Vec<(String, i64)> =
                self.seen.iter().map(|(k, &v)| (k.clone(), v)).collect();
            entries.sort_by_key(|(_, ts)| *ts);
            for (k, _) in entries.into_iter().take(1024) {
                self.seen.remove(&k);
            }
        }
        self.seen.insert(fingerprint, now);
        true
    }
}

/// Bounded per-token sliding-window API rate limiter (enforces `api.rate_limit_rpm`).
#[derive(Debug)]
pub struct ApiRateLimiter {
    max_rpm: u32,
    windows: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl ApiRateLimiter {
    pub fn new(max_rpm: u32) -> Self {
        Self {
            max_rpm: max_rpm.max(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_rate_limit(&self, token_id: &str) -> Result<(), DomainError> {
        let now = Utc::now().timestamp();
        let mut map = self.windows.lock().unwrap();
        let q = map.entry(token_id.to_string()).or_default();
        while let Some(&ts) = q.front() {
            if now - ts >= 60 {
                q.pop_front();
            } else {
                break;
            }
        }
        if (q.len() as u32) >= self.max_rpm {
            return Err(DomainError::RateLimited {
                retry_after_ms: 5000,
            });
        }
        q.push_back(now);
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct AuthRegistry {
    tokens_by_hash: HashMap<String, ScopedToken>,
    replay_cache: Mutex<ReplayCache>,
}

impl AuthRegistry {
    pub fn register_token(
        &mut self,
        token_id: impl Into<String>,
        raw_bearer: &str,
        hmac_secret: impl Into<String>,
        requested_scopes: impl IntoIterator<Item = ApiScope>,
    ) -> Result<(), DomainError> {
        let mut safe_scopes = HashSet::new();
        for scope in requested_scopes {
            if scope.is_permanently_forbidden_for_external() {
                return Err(DomainError::Security(format!(
                    "Scope {:?} is permanently forbidden for external/Muse tokens per security policy",
                    scope
                )));
            }
            safe_scopes.insert(scope);
        }

        let hash = sha256_hex(raw_bearer.as_bytes());
        self.tokens_by_hash.insert(
            hash.clone(),
            ScopedToken {
                token_id: token_id.into(),
                bearer_token_hash: hash,
                hmac_secret: SecretString::new(hmac_secret),
                scopes: safe_scopes,
                active: true,
            },
        );
        Ok(())
    }

    pub fn authorize_bearer(
        &self,
        raw_bearer: &str,
        required_scope: ApiScope,
    ) -> Result<&ScopedToken, DomainError> {
        if required_scope.is_permanently_forbidden_for_external() {
            return Err(DomainError::Security(format!(
                "Operation {:?} is permanently forbidden via external API",
                required_scope
            )));
        }
        let hash = sha256_hex(raw_bearer.as_bytes());
        let token = self
            .tokens_by_hash
            .get(&hash)
            .ok_or_else(|| DomainError::Security("Invalid bearer token".into()))?;
        if !token.active {
            return Err(DomainError::Security("Token revoked".into()));
        }
        if !token.scopes.contains(&required_scope) {
            return Err(DomainError::Security(format!(
                "Token '{}' lacks required scope {:?}",
                token.token_id, required_scope
            )));
        }
        Ok(token)
    }

    /// Verifies HMAC-SHA256 over canonical raw request bytes AND rejects replayed requests within window.
    #[allow(clippy::too_many_arguments)]
    pub fn verify_hmac_request(
        &self,
        token: &ScopedToken,
        timestamp_secs: i64,
        nonce: Option<&str>,
        method: &str,
        path: &str,
        body: &[u8],
        provided_sig_hex: &str,
        max_window_secs: i64,
    ) -> Result<(), DomainError> {
        let now = Utc::now().timestamp();
        if (now - timestamp_secs).abs() > max_window_secs {
            return Err(DomainError::Security(
                "HMAC request timestamp outside allowed window".into(),
            ));
        }
        let expected = compute_request_hmac(
            token.hmac_secret.expose(),
            timestamp_secs,
            method,
            path,
            body,
        );
        if !constant_time_hex_eq(&expected, provided_sig_hex) {
            return Err(DomainError::Security("Invalid HMAC signature".into()));
        }

        // Anti-replay fingerprint: combines token_id, timestamp, optional nonce, and signature
        let fp = format!(
            "{}:{}:{}:{}",
            token.token_id,
            timestamp_secs,
            nonce.unwrap_or(""),
            provided_sig_hex
        );
        let mut cache = self.replay_cache.lock().unwrap();
        if !cache.check_and_record(fp, now, max_window_secs) {
            return Err(DomainError::Security(
                "Replay attack rejected: duplicate signed request within window".into(),
            ));
        }
        Ok(())
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn hmac_sha256_hex(secret: &str, message: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(message);
    hex::encode(mac.finalize().into_bytes())
}

pub fn compute_request_hmac(
    secret: &str,
    timestamp_secs: i64,
    method: &str,
    path: &str,
    body: &[u8],
) -> String {
    let body_hash = sha256_hex(body);
    let canonical = format!(
        "{}\n{}\n{}\n{}",
        timestamp_secs,
        method.to_uppercase(),
        path,
        body_hash
    );
    hmac_sha256_hex(secret, canonical.as_bytes())
}

pub fn constant_time_hex_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    bool::from(a_bytes.ct_eq(b_bytes))
}
