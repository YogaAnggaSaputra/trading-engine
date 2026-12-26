use thiserror::Error;

#[derive(Debug, Error)]
pub enum DomainError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("risk violation: {0}")]
    RiskViolation(String),
    #[error("hard stop loss invariant violated: {0}")]
    HardSlViolation(String),
    #[error("invalid state transition: {from} -> {to}")]
    InvalidTransition { from: String, to: String },
    #[error("exchange error: {0}")]
    Exchange(String),
    #[error("exchange rate limited, retry after {retry_after_ms}ms")]
    RateLimited { retry_after_ms: u64 },
    #[error("stop loss rejected by exchange: {0}")]
    StopLossRejected(String),
    #[error("stale or corrupt market data: {0}")]
    StaleData(String),
    #[error("duplicate order rejected: {0}")]
    DuplicateOrder(String),
    #[error("persistence error: {0}")]
    Persistence(String),
    #[error("security/authorization error: {0}")]
    Security(String),
    #[error("resource exhausted: {0}")]
    ResourceExhausted(String),
    #[error("validation failed: {0}")]
    Validation(String),
}

impl DomainError {
    /// Worth waiting for at startup: no connection, a busy server, or a spent
    /// request budget. An HTTP 4xx answer (wrong key, wrong account mode) or a
    /// local problem does not go away by itself.
    pub fn is_temporary(&self) -> bool {
        match self {
            DomainError::RateLimited { .. } => true,
            // -1021: request timestamp; the clock offset is synced again before each try.
            DomainError::Exchange(m) => !m.contains("HTTP 4") || m.contains("-1021"),
            _ => false,
        }
    }
}
