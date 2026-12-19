use domain::{DomainError, PriorityLevel};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Adaptive Binance Futures rate-limit scheduler reserving dedicated P0 weight
/// so Hard Stop Loss and emergency exits are NEVER starved by market scanning (PRD Doc 05 Edge Case #5).
/// Also honors two-way `X-MBX-USED-WEIGHT-1M` minute-boundary resets and HTTP 429 `Retry-After` cooldowns
/// so scanning never escalates into an HTTP 418 IP ban.
pub struct AdaptiveRateLimiter {
    max_weight_per_min: u32,
    reserved_p0_weight: u32,
    state: Mutex<RateState>,
}

struct RateState {
    window_start: Instant,
    used_weight: u32,
    cooldown_until: Option<Instant>,
}

impl AdaptiveRateLimiter {
    pub fn new(max_weight_per_min: u32, reserved_p0_weight: u32) -> Self {
        Self {
            max_weight_per_min: max_weight_per_min.max(100),
            reserved_p0_weight: reserved_p0_weight.min(max_weight_per_min / 2),
            state: Mutex::new(RateState {
                window_start: Instant::now(),
                used_weight: 0,
                cooldown_until: None,
            }),
        }
    }

    pub fn try_acquire(&self, weight: u32, priority: PriorityLevel) -> Result<(), DomainError> {
        let mut st = self.state.lock().unwrap();
        let now = Instant::now();

        // Enforce active HTTP 429 Retry-After cooldown for all non-P0 calls so we never trigger HTTP 418 IP ban.
        // P0 (Hard Stop Loss & emergency flatten) always retains emergency bypass priority.
        if let Some(until) = st.cooldown_until {
            if now < until {
                if priority != PriorityLevel::P0 {
                    let rem_ms = until.saturating_duration_since(now).as_millis() as u64;
                    return Err(DomainError::RateLimited {
                        retry_after_ms: rem_ms.max(250),
                    });
                }
            } else {
                st.cooldown_until = None;
            }
        }

        if st.window_start.elapsed() >= Duration::from_secs(60) {
            st.window_start = now;
            st.used_weight = 0;
        }
        let allowed_cap = match priority {
            PriorityLevel::P0 | PriorityLevel::P1 => self.max_weight_per_min,
            _ => self.max_weight_per_min.saturating_sub(self.reserved_p0_weight),
        };
        if st.used_weight + weight <= allowed_cap {
            st.used_weight += weight;
            Ok(())
        } else {
            let remaining_ms = Duration::from_secs(60)
                .saturating_sub(st.window_start.elapsed())
                .as_millis() as u64;
            Err(DomainError::RateLimited {
                retry_after_ms: remaining_ms.max(250),
            })
        }
    }

    /// Two-way sync with authoritative Binance `X-MBX-USED-WEIGHT-1M` response header:
    /// tracks upward pressure AND immediately drops back down when Binance crosses the `:00` UTC minute reset!
    pub fn sync_from_header(&self, server_used_weight: u32) {
        let mut st = self.state.lock().unwrap();
        if server_used_weight + 25 < st.used_weight {
            // Binance crossed its fixed 1-minute UTC boundary and reset the weight window
            st.window_start = Instant::now();
            st.used_weight = server_used_weight;
        } else if server_used_weight > st.used_weight {
            st.used_weight = server_used_weight;
        }
    }

    /// Records a server-mandated HTTP 429/418 backoff (`Retry-After` seconds) so P1–P7 calls
    /// pause cleanly without hammering the endpoint while P0 Hard SL remains unblocked.
    pub fn record_rate_limit_backoff(&self, retry_after_secs: u64) {
        let mut st = self.state.lock().unwrap();
        let wait_secs = retry_after_secs.clamp(5, 120);
        let until = Instant::now() + Duration::from_secs(wait_secs);
        st.cooldown_until = Some(match st.cooldown_until {
            Some(prev) if prev > until => prev,
            _ => until,
        });
        let p3_cap = self.max_weight_per_min.saturating_sub(self.reserved_p0_weight);
        if st.used_weight < p3_cap {
            st.used_weight = p3_cap;
        }
    }

    /// Returns remaining Retry-After cooldown duration in milliseconds if active.
    pub fn cooldown_remaining_ms(&self) -> Option<u64> {
        let mut st = self.state.lock().unwrap();
        if let Some(until) = st.cooldown_until {
            let now = Instant::now();
            if now < until {
                return Some(until.saturating_duration_since(now).as_millis() as u64);
            }
            st.cooldown_until = None;
        }
        None
    }

    pub fn used_weight(&self) -> u32 {
        let mut st = self.state.lock().unwrap();
        if st.window_start.elapsed() >= Duration::from_secs(60) {
            st.window_start = Instant::now();
            st.used_weight = 0;
        }
        st.used_weight
    }

    pub fn max_weight_per_min(&self) -> u32 {
        self.max_weight_per_min
    }

    pub fn utilization_ratio(&self) -> f64 {
        self.used_weight() as f64 / self.max_weight_per_min.max(1) as f64
    }
}
