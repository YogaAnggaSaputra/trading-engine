use domain::{DomainError, PriorityLevel};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Adaptive Binance Futures rate-limit scheduler reserving dedicated P0 weight
/// so Hard Stop Loss and emergency exits are NEVER starved by market scanning (PRD Doc 05 Edge Case #5).
pub struct AdaptiveRateLimiter {
    max_weight_per_min: u32,
    reserved_p0_weight: u32,
    state: Mutex<RateState>,
}

struct RateState {
    window_start: Instant,
    used_weight: u32,
}

impl AdaptiveRateLimiter {
    pub fn new(max_weight_per_min: u32, reserved_p0_weight: u32) -> Self {
        Self {
            max_weight_per_min: max_weight_per_min.max(100),
            reserved_p0_weight: reserved_p0_weight.min(max_weight_per_min / 2),
            state: Mutex::new(RateState {
                window_start: Instant::now(),
                used_weight: 0,
            }),
        }
    }

    pub fn try_acquire(&self, weight: u32, priority: PriorityLevel) -> Result<(), DomainError> {
        let mut st = self.state.lock().unwrap();
        if st.window_start.elapsed() >= Duration::from_secs(60) {
            st.window_start = Instant::now();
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

    /// Syncs local counter with authoritative Binance `X-MBX-USED-WEIGHT-1M` response header.
    pub fn sync_from_header(&self, server_used_weight: u32) {
        let mut st = self.state.lock().unwrap();
        if server_used_weight > st.used_weight {
            st.used_weight = server_used_weight;
        }
    }

    pub fn used_weight(&self) -> u32 {
        let st = self.state.lock().unwrap();
        st.used_weight
    }
}
