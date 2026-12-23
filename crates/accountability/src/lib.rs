use chrono::{DateTime, Utc};
use domain::{MarketRegime, Side, Symbol};
use prediction::MultiScenarioPrediction;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use statistics::{brier_score, reliability_calibration, CalibrationBin};
use std::collections::HashMap;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone)]
struct PendingPrediction {
    prediction_id: Uuid,
    symbol: Symbol,
    regime: MarketRegime,
    predicted_side: Side,
    predicted_prob: f64,
    ref_price: Decimal,
    resolve_after: DateTime<Utc>,
}

/// Serializable `(MarketRegime, Side, [(predicted_prob, hit)])` bucket for persistence.
pub type ContextResolvedBucket = (MarketRegime, Side, Vec<(f64, bool)>);

/// Regime- & Side-specific reliability calibration snapshot (Deep Quant v3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ContextCalibrationSummary {
    pub regime: MarketRegime,
    pub side: Side,
    pub sample_count: usize,
    pub directional_accuracy: f64,
    pub brier_score: f64,
    pub calibration_multiplier: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountabilityReport {
    pub total_logged: usize,
    pub total_resolved: usize,
    pub directional_accuracy: f64,
    pub brier_score: f64,
    pub overconfidence_detected: bool,
    pub calibration_multiplier: f64,
    pub calibration_bins: Vec<CalibrationBin>,
    /// Regime- & Side-segmented reliability calibration (prevents Sideways noise from damping Trending Longs!).
    #[serde(default)]
    pub context_calibrations: Vec<ContextCalibrationSummary>,
}

/// Prediction Accountability Engine (PRD Doc 03 Sec 5 + Deep Quant v3 Regime/Side Calibration):
/// Records every prediction BEFORE its outcome is known, evaluates directional accuracy,
/// Brier Score & Reliability Calibration globally and per `(MarketRegime, Side)`.
#[derive(Debug, Default)]
pub struct PredictionAccountabilityEngine {
    pending: HashMap<Uuid, PendingPrediction>,
    resolved: Vec<(f64, bool)>,
    resolved_by_context: HashMap<(MarketRegime, Side), Vec<(f64, bool)>>,
    total_logged: usize,
}

impl PredictionAccountabilityEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_pre_outcome(&mut self, pred: &MultiScenarioPrediction, ref_price: Decimal) {
        let Some(side) = pred.preferred_side else {
            return;
        };
        let p = match side {
            Side::Long => pred.scenarios.bullish_continuation,
            Side::Short => pred.scenarios.bearish_reversal,
        };
        self.total_logged += 1;
        // Bound pending prediction map to prevent slow memory growth on 24/7 VPS if symbols rotate out
        if self.pending.len() >= 2048 {
            let cutoff = Utc::now() - chrono::Duration::hours(6);
            self.pending.retain(|_, p| p.resolve_after > cutoff);
            if self.pending.len() >= 2048 {
                if let Some(oldest_id) = self
                    .pending
                    .values()
                    .min_by_key(|p| p.resolve_after)
                    .map(|p| p.prediction_id)
                {
                    self.pending.remove(&oldest_id);
                }
            }
        }
        self.pending.insert(
            pred.prediction_id,
            PendingPrediction {
                prediction_id: pred.prediction_id,
                symbol: pred.symbol.clone(),
                regime: pred.regime,
                predicted_side: side,
                predicted_prob: p.clamp(0.01, 0.99),
                ref_price,
                resolve_after: pred.valid_until_utc,
            },
        );
    }

    /// Resolves expired predictions using current realized market price and prunes orphaned stale entries.
    pub fn resolve_due(
        &mut self,
        symbol: &Symbol,
        current_price: Decimal,
        now: DateTime<Utc>,
    ) -> usize {
        self.resolve_due_detailed(symbol, current_price, now).len()
    }

    /// Resolves expired predictions returning `(prediction_id, hit, brier_score)` so callers can
    /// also update persisted SQLite `predictions` rows for the live Observatory feed.
    pub fn resolve_due_detailed(
        &mut self,
        symbol: &Symbol,
        current_price: Decimal,
        now: DateTime<Utc>,
    ) -> Vec<(Uuid, bool, f64)> {
        let stale_cutoff = now - chrono::Duration::hours(6);
        self.pending
            .retain(|_, p| &p.symbol == symbol || p.resolve_after > stale_cutoff);
        let due_ids: Vec<Uuid> = self
            .pending
            .values()
            .filter(|p| &p.symbol == symbol && now >= p.resolve_after)
            .map(|p| p.prediction_id)
            .collect();

        let mut resolved_out = Vec::with_capacity(due_ids.len());
        for id in &due_ids {
            if let Some(p) = self.pending.remove(id) {
                let hit = match p.predicted_side {
                    Side::Long => current_price > p.ref_price,
                    Side::Short => current_price < p.ref_price,
                };
                let y = if hit { 1.0 } else { 0.0 };
                let brier = (p.predicted_prob - y).powi(2);
                self.resolved.push((p.predicted_prob, hit));
                let ctx_vec = self
                    .resolved_by_context
                    .entry((p.regime, p.predicted_side))
                    .or_default();
                ctx_vec.push((p.predicted_prob, hit));
                if ctx_vec.len() > 500 {
                    ctx_vec.drain(0..ctx_vec.len() - 500);
                }
                resolved_out.push((p.prediction_id, hit, brier));
            }
        }
        if self.resolved.len() > 2000 {
            self.resolved.drain(0..self.resolved.len() - 2000);
        }
        resolved_out
    }

    pub fn export_resolved(&self) -> Vec<(f64, bool)> {
        self.resolved.clone()
    }

    pub fn restore_resolved(&mut self, items: Vec<(f64, bool)>) {
        self.resolved = items;
        if self.resolved.len() > 2000 {
            let drain_n = self.resolved.len() - 2000;
            self.resolved.drain(0..drain_n);
        }
        self.total_logged = self.total_logged.max(self.resolved.len());
    }

    /// Exports regime- & side-segmented reliability calibration samples for SQLite persistence.
    pub fn export_context_resolved(&self) -> Vec<ContextResolvedBucket> {
        self.resolved_by_context
            .iter()
            .filter(|(_, samples)| !samples.is_empty())
            .map(|((reg, side), samples)| (*reg, *side, samples.clone()))
            .collect()
    }

    /// Restores regime- & side-segmented reliability calibration samples across restarts.
    pub fn restore_context_resolved(&mut self, items: Vec<ContextResolvedBucket>) {
        self.resolved_by_context.clear();
        for (reg, side, mut samples) in items {
            if samples.len() > 500 {
                let drain_n = samples.len() - 500;
                samples.drain(0..drain_n);
            }
            if !samples.is_empty() {
                self.resolved_by_context.insert((reg, side), samples);
            }
        }
    }

    pub fn export_total_logged(&self) -> usize {
        self.total_logged
    }

    pub fn restore_total_logged(&mut self, total: usize) {
        self.total_logged = self.total_logged.max(total).max(self.resolved.len());
    }

    /// Directly records a resolved observation (for replay/tests/trade close calibration).
    pub fn record_resolved(&mut self, predicted_prob: f64, outcome_hit: bool) {
        self.total_logged += 1;
        self.resolved
            .push((predicted_prob.clamp(0.01, 0.99), outcome_hit));
    }

    /// Directly records a regime- & side-tagged resolved observation.
    pub fn record_resolved_with_context(
        &mut self,
        regime: MarketRegime,
        side: Side,
        predicted_prob: f64,
        outcome_hit: bool,
    ) {
        let p = predicted_prob.clamp(0.01, 0.99);
        self.record_resolved(p, outcome_hit);
        let ctx_vec = self.resolved_by_context.entry((regime, side)).or_default();
        ctx_vec.push((p, outcome_hit));
        if ctx_vec.len() > 500 {
            ctx_vec.drain(0..ctx_vec.len() - 500);
        }
    }

    fn multiplier_from_samples(samples: &[(f64, bool)], min_samples: usize) -> f64 {
        if samples.len() < min_samples {
            return 1.0;
        }
        let bins = reliability_calibration(samples, 5);
        let high_gap: f64 = bins
            .iter()
            .filter(|b| b.bucket_low >= 0.6 && b.count >= 4)
            .map(|b| b.calibration_gap)
            .fold(0.0_f64, f64::max);

        if high_gap > 0.08 {
            (1.0 - high_gap * 1.2).clamp(0.65, 0.95)
        } else {
            1.0
        }
    }

    /// Returns global adaptive calibration damping multiplier in [0.65, 1.0].
    pub fn calibration_multiplier(&self) -> f64 {
        Self::multiplier_from_samples(&self.resolved, 15)
    }

    /// Returns regime- & side-aware calibration multiplier when >= 12 context samples exist,
    /// smoothly falling back to the global multiplier otherwise.
    pub fn calibration_multiplier_for(&self, regime: MarketRegime, side: Option<Side>) -> f64 {
        if let Some(s) = side {
            if let Some(ctx_samples) = self.resolved_by_context.get(&(regime, s)) {
                if ctx_samples.len() >= 12 {
                    return Self::multiplier_from_samples(ctx_samples, 12);
                }
            }
        }
        // Check pooled regime samples across both sides before global fallback
        let mut regime_pool: Vec<(f64, bool)> = Vec::new();
        for s in [Side::Long, Side::Short] {
            if let Some(v) = self.resolved_by_context.get(&(regime, s)) {
                regime_pool.extend_from_slice(v);
            }
        }
        if regime_pool.len() >= 15 {
            return Self::multiplier_from_samples(&regime_pool, 15);
        }
        self.calibration_multiplier()
    }

    /// Record a resolved prediction labelled by realized net R (after
    /// costs), not by any favourable tick: a trade that moved the right
    /// way but lost money net of fees/slippage/funding is a miss
    /// (AUDIT Phase 6 feedback label).
    pub fn record_resolved_net_r(
        &mut self,
        regime: MarketRegime,
        side: Side,
        predicted_prob: f64,
        net_r: f64,
    ) {
        if net_r.is_finite() {
            self.record_resolved_with_context(regime, side, predicted_prob, net_r > 0.0);
        }
    }

    pub fn report(&self) -> AccountabilityReport {
        let resolved_n = self.resolved.len();
        let hits = self.resolved.iter().filter(|(_, y)| *y).count();
        let acc = if resolved_n > 0 {
            hits as f64 / resolved_n as f64
        } else {
            0.0
        };
        let brier = brier_score(&self.resolved);
        let bins = reliability_calibration(&self.resolved, 5);
        let overconf = bins
            .iter()
            .any(|b| b.bucket_low >= 0.6 && b.count >= 5 && b.calibration_gap > 0.08);

        let mut context_calibrations = Vec::new();
        for ((regime, side), samples) in &self.resolved_by_context {
            if samples.is_empty() {
                continue;
            }
            let h = samples.iter().filter(|(_, y)| *y).count();
            context_calibrations.push(ContextCalibrationSummary {
                regime: *regime,
                side: *side,
                sample_count: samples.len(),
                directional_accuracy: h as f64 / samples.len() as f64,
                brier_score: brier_score(samples),
                calibration_multiplier: Self::multiplier_from_samples(samples, 12),
            });
        }
        context_calibrations.sort_by_key(|a| std::cmp::Reverse(a.sample_count));

        AccountabilityReport {
            total_logged: self.total_logged,
            total_resolved: resolved_n,
            directional_accuracy: acc,
            brier_score: brier,
            overconfidence_detected: overconf,
            calibration_multiplier: self.calibration_multiplier(),
            calibration_bins: bins,
            context_calibrations,
        }
    }
}

#[cfg(test)]
mod net_r_label_tests {
    use super::*;

    #[test]
    fn favourable_but_net_negative_is_a_miss() {
        let mut e = PredictionAccountabilityEngine::new();
        // Predicted long with high confidence; price ticked up but net R
        // after costs is negative => miss, calibration must see it.
        e.record_resolved_net_r(MarketRegime::Trending, Side::Long, 0.9, -0.15);
        e.record_resolved_net_r(MarketRegime::Trending, Side::Long, 0.9, 1.2);
        let report = e.report();
        assert_eq!(report.total_resolved, 2);
        assert!((report.directional_accuracy - 0.5).abs() < 1e-9);
    }
}
