use chrono::{DateTime, Utc};
use domain::{Side, Symbol};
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
    predicted_side: Side,
    predicted_prob: f64,
    ref_price: Decimal,
    resolve_after: DateTime<Utc>,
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
}

/// Prediction Accountability Engine (PRD Doc 03 Sec 5):
/// Records every prediction BEFORE its outcome is known, evaluates directional accuracy,
/// Brier Score & Reliability Calibration, and automatically dampens confidence if overconfident!
#[derive(Debug, Default)]
pub struct PredictionAccountabilityEngine {
    pending: HashMap<Uuid, PendingPrediction>,
    resolved: Vec<(f64, bool)>,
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
                predicted_side: side,
                predicted_prob: p.clamp(0.01, 0.99),
                ref_price,
                resolve_after: pred.valid_until_utc,
            },
        );
    }

    /// Resolves expired predictions using current realized market price and prunes orphaned stale entries.
    pub fn resolve_due(&mut self, symbol: &Symbol, current_price: Decimal, now: DateTime<Utc>) -> usize {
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

    /// Directly records a resolved observation (for replay/tests/trade close calibration).
    pub fn record_resolved(&mut self, predicted_prob: f64, outcome_hit: bool) {
        self.total_logged += 1;
        self.resolved.push((predicted_prob.clamp(0.01, 0.99), outcome_hit));
    }

    /// Returns adaptive calibration damping multiplier in [0.65, 1.0].
    /// If high-probability predictions (e.g. 80-90%) only materialize ~70%, dampens probabilities!
    pub fn calibration_multiplier(&self) -> f64 {
        if self.resolved.len() < 15 {
            return 1.0;
        }
        let bins = reliability_calibration(&self.resolved, 5);
        let high_gap: f64 = bins
            .iter()
            .filter(|b| b.bucket_low >= 0.6 && b.count >= 5)
            .map(|b| b.calibration_gap)
            .fold(0.0_f64, f64::max);

        if high_gap > 0.08 {
            (1.0 - high_gap * 1.2).clamp(0.65, 0.95)
        } else {
            1.0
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
        AccountabilityReport {
            total_logged: self.total_logged,
            total_resolved: resolved_n,
            directional_accuracy: acc,
            brier_score: brier,
            overconfidence_detected: overconf,
            calibration_multiplier: self.calibration_multiplier(),
            calibration_bins: bins,
        }
    }
}
