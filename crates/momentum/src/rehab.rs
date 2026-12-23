//! Rehabilitation path for auto-suspended strategies.
//!
//! A suspended strategy keeps emitting shadow signals (recorded, never
//! executed). It becomes *eligible* for reactivation only after enough
//! shadow samples with non-negative net expectancy. Eligibility is not
//! activation: a human (Yoga) still flips the switch.

#[derive(Debug, Clone, Copy, Default)]
pub struct ShadowStats {
    pub signals: u32,
    /// Sum of net R multiples over shadow signals (after modelled costs).
    pub net_r_sum: f64,
    pub first_signal_ms: Option<i64>,
    pub last_signal_ms: Option<i64>,
}

impl ShadowStats {
    pub fn record(&mut self, net_r: f64, now_ms: i64) {
        if !net_r.is_finite() {
            return;
        }
        self.signals += 1;
        self.net_r_sum += net_r;
        if self.first_signal_ms.is_none() {
            self.first_signal_ms = Some(now_ms);
        }
        self.last_signal_ms = Some(now_ms);
    }

    pub fn expectancy_r(&self) -> Option<f64> {
        if self.signals == 0 {
            None
        } else {
            Some(self.net_r_sum / self.signals as f64)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RehabConfig {
    pub min_shadow_signals: u32,
    pub min_shadow_span_ms: i64,
    pub min_expectancy_r: f64,
}

impl Default for RehabConfig {
    fn default() -> Self {
        Self {
            min_shadow_signals: 50,
            min_shadow_span_ms: 7 * 24 * 60 * 60 * 1000,
            min_expectancy_r: 0.0,
        }
    }
}

/// True when the shadow record is long and good enough to *ask* for
/// reactivation. Sample-count OR span alone is not enough: 50 signals in
/// one manic hour proves little, and 7 quiet days with 3 signals proves
/// less.
pub fn eligible_for_reactivation(stats: &ShadowStats, cfg: &RehabConfig) -> bool {
    if stats.signals < cfg.min_shadow_signals {
        return false;
    }
    let span_ok = match (stats.first_signal_ms, stats.last_signal_ms) {
        (Some(first), Some(last)) => last - first >= cfg.min_shadow_span_ms,
        _ => false,
    };
    if !span_ok {
        return false;
    }
    stats
        .expectancy_r()
        .map(|e| e >= cfg.min_expectancy_r)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_samples_span_and_expectancy() {
        let cfg = RehabConfig::default();
        let day = 24 * 60 * 60 * 1000;
        let mut s = ShadowStats::default();
        // 50 good signals but all within one day: not eligible.
        for i in 0..50 {
            s.record(0.2, i * 60_000);
        }
        assert!(!eligible_for_reactivation(&s, &cfg));
        // Extend the span past 7 days with more good signals: eligible.
        for i in 0..10 {
            s.record(0.2, 8 * day + i * 60_000);
        }
        assert!(eligible_for_reactivation(&s, &cfg));
        // Negative expectancy never rehabilitates.
        let mut bad = ShadowStats::default();
        for i in 0..60 {
            bad.record(-0.1, i * day / 6);
        }
        assert!(!eligible_for_reactivation(&bad, &cfg));
    }
}
