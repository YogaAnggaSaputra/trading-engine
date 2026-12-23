use chrono::{DateTime, Duration, Utc};
use domain::{MarketRegime, Side, Symbol};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use utoipa::ToSchema;

/// Deterministic fingerprint identifying a recurring setup across scan cycles.
/// Two setups share a fingerprint when direction, strategy, regime, and rounded entry/SL
/// levels (within 15 bps buckets) remain materially unchanged.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SetupFingerprint {
    pub symbol: String,
    pub side: String,
    pub strategy_id: String,
    pub regime: String,
    /// Rounded entry price bucket (units of ~0.15% = 15 bps, log-ish linear bucket).
    pub entry_bucket: i64,
    /// Rounded Hard SL price bucket (units of ~0.15% = 15 bps).
    pub sl_bucket: i64,
}

impl SetupFingerprint {
    pub fn from_setup(
        symbol: &Symbol,
        side: Side,
        strategy_id: &str,
        regime: MarketRegime,
        entry_price: Decimal,
        hard_sl: Decimal,
    ) -> Self {
        let base_strategy = strategy_id.strip_suffix("_pullback").unwrap_or(strategy_id);
        Self {
            symbol: symbol.as_str().to_uppercase(),
            side: side.to_string(),
            strategy_id: base_strategy.to_string(),
            regime: format!("{regime:?}"),
            entry_bucket: price_bucket_15bps(entry_price),
            sl_bucket: price_bucket_15bps(hard_sl),
        }
    }

    pub fn compact_key(&self) -> String {
        format!(
            "{}:{}:{}:{}:e{}:s{}",
            self.symbol, self.side, self.strategy_id, self.regime, self.entry_bucket, self.sl_bucket
        )
    }
}

/// Maps any positive price to an integer ~15 bps logarithmic bucket so identical setups at
/// e.g. `0.10848` vs `0.10850` hash identically, while a real level shift (>15 bps) creates a
/// materially new fingerprint and resets backoff immediately!
fn price_bucket_15bps(px: Decimal) -> i64 {
    let f = px.to_f64().unwrap_or(0.0);
    if f <= 0.0 {
        return 0;
    }
    (f.ln() / 0.0015).round() as i64
}

#[derive(Debug, Clone)]
pub struct SetupCooldownEntry {
    pub fingerprint: SetupFingerprint,
    pub first_seen_at: DateTime<Utc>,
    pub last_abort_at: DateTime<Utc>,
    pub last_summary_log_at: DateTime<Utc>,
    pub abort_count: u32,
    pub sustained_deviation_ticks: u32,
    pub cooldown_until: Option<DateTime<Utc>>,
    pub last_reason: String,
    pub last_deviation: String,
    pub invalidated: bool,
}

/// Outcome of consulting `SetupGuardManager::record_abort(...)`.
#[derive(Debug, Clone)]
pub struct SetupAbortAction {
    pub should_log_now: bool,
    pub is_summary_log: bool,
    pub abort_count: u32,
    pub cooldown_secs: u64,
    pub invalidated: bool,
}

/// Honest observability snapshot for Observatory/Health endpoints (Task B3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct CooldownSummaryItem {
    pub symbol: String,
    pub fingerprint: String,
    pub reason: String,
    pub abort_count: u32,
    pub remaining_secs: i64,
    pub setup_age_secs: i64,
    pub last_deviation: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct SetupGuardTelemetry {
    /// Total stale-signal / pre-send min-notional aborts per symbol in the last 1 hour.
    pub aborts_last_1h_by_symbol: BTreeMap<String, u32>,
    /// Currently active per-setup cooldowns with remaining seconds.
    pub active_cooldowns: Vec<CooldownSummaryItem>,
    /// Age (seconds) of the oldest still-active (non-expired, non-invalidated) tracked setup.
    pub oldest_active_setup_age_secs: i64,
}

/// Deterministic Setup Lifecycle, Exponential Cooldown Backoff & Throttled Logging Guard
/// (Tasks B1, B2, B3):
/// - Applies exponential backoff (`30s -> 60s -> 120s -> 300s` default) ONLY to the aborting
///   `(symbol, SetupFingerprint)` — never delays scanning other symbols or managing open positions.
/// - Enforces explicit maximum setup TTL (`900s` default): once expired, forces fresh re-evaluation.
/// - Invalidates setup after `N` (`3` default) consecutive ticks beyond stale-signal tolerance.
/// - Resets backoff on material setup change, successful entry submission, or max cooldown expiry.
/// - Throttles logs: logs 1st abort immediately, then summarizes at most once per 60 seconds.
#[derive(Debug, Clone)]
pub struct SetupGuardManager {
    backoff_ladder_secs: Vec<u64>,
    max_ttl_secs: i64,
    sustained_invalid_ticks: u32,
    entries: BTreeMap<String, SetupCooldownEntry>,
    aborts_1h: VecDeque<(DateTime<Utc>, String)>,
}

impl Default for SetupGuardManager {
    fn default() -> Self {
        Self::new(vec![30, 60, 120, 300], 900, 3)
    }
}

impl SetupGuardManager {
    pub fn new(backoff_ladder_secs: Vec<u64>, max_ttl_secs: i64, sustained_invalid_ticks: u32) -> Self {
        let ladder = if backoff_ladder_secs.is_empty() {
            vec![30, 60, 120, 300]
        } else {
            backoff_ladder_secs
        };
        Self {
            backoff_ladder_secs: ladder,
            max_ttl_secs: max_ttl_secs.max(60),
            sustained_invalid_ticks: sustained_invalid_ticks.max(1),
            entries: BTreeMap::new(),
            aborts_1h: VecDeque::with_capacity(512),
        }
    }

    pub fn max_cooldown_secs(&self) -> u64 {
        self.backoff_ladder_secs.last().copied().unwrap_or(300)
    }

    /// Checks whether `fp` is currently blocked by an active cooldown or invalidated.
    /// Also handles:
    /// - Material change (`existing.fingerprint != fp`) -> resets prior entry cleanly!
    /// - Max TTL expiry (`now - first_seen_at > max_ttl_secs`) -> evicts expired setup so it is
    ///   re-evaluated cleanly as a brand-new setup!
    /// - Quiet recovery (`max_cooldown_secs` elapsed since `last_abort_at` with no new abort) -> resets!
    fn guard_key(fp: &SetupFingerprint) -> String {
        // Cooldown scope is per symbol/side/setup, never whole-symbol:
        // an opposite-side or different-strategy setup is not blocked.
        format!("{}:{}:{}", fp.symbol, fp.side, fp.strategy_id)
    }

    pub fn check_cooldown(&mut self, fp: &SetupFingerprint, now: DateTime<Utc>) -> Option<(i64, String)> {
        self.prune_1h(now);
        let sym = &Self::guard_key(fp);
        let max_cd = self.max_cooldown_secs() as i64;
        let should_reset = match self.entries.get(sym) {
            None => false,
            Some(e) => {
                // Material setup change resets backoff immediately!
                if e.fingerprint != *fp {
                    true
                } else if (now - e.first_seen_at).num_seconds() > self.max_ttl_secs {
                    // Explicit TTL elapsed -> expire & force fresh evaluation
                    true
                } else if e.cooldown_until
                    .map(|u| now >= u && (now - u).num_seconds() >= max_cd)
                    .unwrap_or(false)
                {
                    // Max cooldown window elapsed cleanly without a new abort -> reset backoff ladder
                    true
                } else {
                    false
                }
            }
        };
        if should_reset {
            self.entries.remove(sym);
            return None;
        }
        let entry = self.entries.get(sym)?;
        // Invalidated setups block only for the intended cooldown
        // window (the backoff ladder), not until max TTL: at/after
        // `cooldown_until` the setup is re-evaluated fresh (and a
        // recurring abort re-escalates/re-invalidates via
        // `record_abort`). The entry is retained past expiry so the
        // ladder stays capped until the quiet-recovery window or TTL
        // resets it. Scope stays per symbol/side/strategy.
        if entry.invalidated {
            if let Some(until) = entry.cooldown_until {
                if now < until {
                    let rem = (until - now).num_seconds().max(1);
                    return Some((rem, format!("invalidated: {}", entry.last_reason)));
                }
            }
            return None;
        }
        if let Some(until) = entry.cooldown_until {
            if now < until {
                let rem = (until - now).num_seconds().max(1);
                return Some((rem, entry.last_reason.clone()));
            }
        }
        None
    }

    /// Records a stale-signal abort or min-notional (`-4164` / pre-send) rejection for `fp`.
    /// Increments exponential backoff ladder ONLY for this `(symbol, fingerprint)`.
    pub fn record_abort(
        &mut self,
        fp: &SetupFingerprint,
        reason: &str,
        deviation_detail: &str,
        is_stale_deviation: bool,
        now: DateTime<Utc>,
    ) -> SetupAbortAction {
        self.prune_1h(now);
        self.aborts_1h.push_back((now, fp.symbol.clone()));
        while self.aborts_1h.len() > 2048 {
            self.aborts_1h.pop_front();
        }

        let max_ttl = self.max_ttl_secs;
        let sustained_lim = self.sustained_invalid_ticks;
        let ladder = &self.backoff_ladder_secs;

        let key = Self::guard_key(fp);
        let entry = match self.entries.get_mut(&key) {
            Some(existing)
                if existing.fingerprint == *fp
                    && (now - existing.first_seen_at).num_seconds() <= max_ttl =>
            {
                existing.abort_count = existing.abort_count.saturating_add(1);
                if is_stale_deviation {
                    existing.sustained_deviation_ticks =
                        existing.sustained_deviation_ticks.saturating_add(1);
                }
                existing.last_abort_at = now;
                existing.last_reason = reason.to_string();
                existing.last_deviation = deviation_detail.to_string();
                existing
            }
            _ => {
                let fresh = SetupCooldownEntry {
                    fingerprint: fp.clone(),
                    first_seen_at: now,
                    last_abort_at: now,
                    last_summary_log_at: now,
                    abort_count: 1,
                    sustained_deviation_ticks: u32::from(is_stale_deviation),
                    cooldown_until: None,
                    last_reason: reason.to_string(),
                    last_deviation: deviation_detail.to_string(),
                    invalidated: false,
                };
                self.entries.insert(key.clone(), fresh);
                self.entries.get_mut(&key).unwrap()
            }
        };

        if entry.sustained_deviation_ticks >= sustained_lim {
            entry.invalidated = true;
        }
        let step_idx = (entry.abort_count.saturating_sub(1) as usize).min(ladder.len() - 1);
        let cd_secs = ladder[step_idx];
        entry.cooldown_until = Some(now + Duration::seconds(cd_secs as i64));

        let is_first = entry.abort_count == 1;
        let summary_due = !is_first && (now - entry.last_summary_log_at).num_seconds() >= 60;
        if summary_due {
            entry.last_summary_log_at = now;
        }

        SetupAbortAction {
            should_log_now: is_first || summary_due,
            is_summary_log: summary_due,
            abort_count: entry.abort_count,
            cooldown_secs: cd_secs,
            invalidated: entry.invalidated,
        }
    }

    /// Resets backoff cleanly when price realigns and an entry order is actually filled/submitted.
    pub fn record_entry_sent(&mut self, symbol: &Symbol) {
        let prefix = format!("{}:", symbol.as_str().to_uppercase());
        self.entries.retain(|k, _| !k.starts_with(&prefix));
    }

    /// Returns honest Observatory telemetry snapshot (`aborts_1h`, `active_cooldowns`, `oldest_age`).
    pub fn telemetry(&mut self, now: DateTime<Utc>) -> SetupGuardTelemetry {
        self.prune_1h(now);
        let mut by_sym: BTreeMap<String, u32> = BTreeMap::new();
        for (_, sym) in &self.aborts_1h {
            *by_sym.entry(sym.clone()).or_insert(0) += 1;
        }
        let mut active_cooldowns = Vec::new();
        let mut oldest_age = 0i64;
        for entry in self.entries.values() {
            let age = (now - entry.first_seen_at).num_seconds().max(0);
            if age <= self.max_ttl_secs && !entry.invalidated && age > oldest_age {
                oldest_age = age;
            }
            if let Some(until) = entry.cooldown_until {
                if now < until {
                    active_cooldowns.push(CooldownSummaryItem {
                        symbol: entry.fingerprint.symbol.clone(),
                        fingerprint: entry.fingerprint.compact_key(),
                        reason: entry.last_reason.clone(),
                        abort_count: entry.abort_count,
                        remaining_secs: (until - now).num_seconds().max(1),
                        setup_age_secs: age,
                        last_deviation: entry.last_deviation.clone(),
                    });
                }
            }
        }
        SetupGuardTelemetry {
            aborts_last_1h_by_symbol: by_sym,
            active_cooldowns,
            oldest_active_setup_age_secs: oldest_age,
        }
    }

    fn prune_1h(&mut self, now: DateTime<Utc>) {
        let cutoff = now - Duration::seconds(3600);
        while self.aborts_1h.front().map(|(t, _)| *t < cutoff).unwrap_or(false) {
            self.aborts_1h.pop_front();
        }
    }
}

/// Shadow-only telemetry record for Task B5 (re-entry frequency within 6 hours).
/// NEVER blocks, delays, or alters entry decisions — purely records data for future Champion-Challenger!
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ReentryShadowRecord {
    pub symbol: String,
    pub reentry_seq_6h: u32,
    pub net_r: f64,
    pub net_pnl_usdt: f64,
    pub exit_reason: String,
    pub closed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct ReentryShadowSummary {
    pub total_entries_tracked: usize,
    pub reentry_2nd_plus_count: usize,
    pub reentry_avg_r: f64,
    pub recent_records: Vec<ReentryShadowRecord>,
}

#[derive(Debug, Default, Clone)]
pub struct ReentryShadowTracker {
    entries_by_symbol: BTreeMap<String, VecDeque<DateTime<Utc>>>,
    closed_outcomes: VecDeque<ReentryShadowRecord>,
}

impl ReentryShadowTracker {
    /// Records an entry and returns its 1-based sequence number in the rolling 6-hour window
    /// (`1` = first entry, `2` = 2nd entry in 6h, `3` = 3rd entry in 6h, ...).
    pub fn record_entry(&mut self, symbol: &Symbol, now: DateTime<Utc>) -> u32 {
        let key = symbol.as_str().to_uppercase();
        let cutoff = now - Duration::hours(6);
        let q = self.entries_by_symbol.entry(key).or_default();
        while q.front().map(|t| *t < cutoff).unwrap_or(false) {
            q.pop_front();
        }
        q.push_back(now);
        q.len() as u32
    }

    pub fn record_outcome(
        &mut self,
        symbol: &Symbol,
        reentry_seq_6h: u32,
        net_r: f64,
        net_pnl_usdt: f64,
        exit_reason: &str,
        closed_at: DateTime<Utc>,
    ) {
        self.closed_outcomes.push_back(ReentryShadowRecord {
            symbol: symbol.as_str().to_uppercase(),
            reentry_seq_6h: reentry_seq_6h.max(1),
            net_r,
            net_pnl_usdt,
            exit_reason: exit_reason.to_string(),
            closed_at,
        });
        while self.closed_outcomes.len() > 200 {
            self.closed_outcomes.pop_front();
        }
    }

    pub fn summary(&self) -> ReentryShadowSummary {
        let total = self.closed_outcomes.len();
        let reentries: Vec<&ReentryShadowRecord> = self
            .closed_outcomes
            .iter()
            .filter(|r| r.reentry_seq_6h >= 2)
            .collect();
        let avg_r = if !reentries.is_empty() {
            reentries.iter().map(|r| r.net_r).sum::<f64>() / (reentries.len() as f64)
        } else {
            0.0
        };
        ReentryShadowSummary {
            total_entries_tracked: total,
            reentry_2nd_plus_count: reentries.len(),
            reentry_avg_r: avg_r,
            recent_records: self.closed_outcomes.iter().rev().take(25).cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    fn fp(side: Side) -> SetupFingerprint {
        SetupFingerprint::from_setup(
            &Symbol::new("BTCUSDT"),
            side,
            "momentum_pullback_v1",
            MarketRegime::Trending,
            Decimal::new(100, 0),
            Decimal::new(98, 0),
        )
    }
    #[test]
    fn cooldown_is_per_side_not_whole_symbol() {
        let mut g = SetupGuardManager::default();
        let now = Utc::now();
        g.record_abort(&fp(Side::Long), "SIZING_REJECTED", "x", false, now);
        assert!(g.check_cooldown(&fp(Side::Long), now).is_some());
        assert!(g.check_cooldown(&fp(Side::Short), now).is_none());
    }
    #[test]
    fn invalidated_setup_blocked_only_within_cooldown_window() {
        let mut g = SetupGuardManager::new(vec![30, 60], 900, 2);
        let now = Utc::now();
        g.record_abort(&fp(Side::Long), "STALE", "x", true, now);
        let a = g.record_abort(&fp(Side::Long), "STALE", "x", true, now);
        assert!(a.invalidated);
        // Within the 60s cooldown window: blocked (per-side scope kept).
        assert!(g
            .check_cooldown(&fp(Side::Long), now + Duration::seconds(30))
            .is_some());
        assert!(g
            .check_cooldown(&fp(Side::Short), now + Duration::seconds(30))
            .is_none());
        // At/after expiry the invalidated flag must not keep blocking
        // until TTL (900s); the setup is re-evaluated fresh.
        assert!(g
            .check_cooldown(&fp(Side::Long), now + Duration::seconds(60))
            .is_none());
        assert!(g
            .check_cooldown(&fp(Side::Long), now + Duration::seconds(300))
            .is_none());
    }
}
