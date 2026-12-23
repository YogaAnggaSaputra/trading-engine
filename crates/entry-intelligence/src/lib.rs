use chrono::{DateTime, Utc};
use domain::{Candle, MarketRegime, Side, Symbol, ThesisHealth, TradeThesis};
use market_structure::StructureAnalysis;
use order_flow::OrderFlowAnalysis;
use quantitative::SharedQuantFeatures;
use regime::RegimeAssessment;
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use strategy::{SetupGrade, StrategySignal, GRADE_A_CONFLUENCE_MIN};
use utoipa::ToSchema;

/// Adaptive-momentum entry guards (Phase 4): signal dedup, cooldown
/// scoped per (symbol, side, setup) with impulse re-arm, per-setup
/// sizing-feasibility pre-check, and shadow-rehabilitation eligibility
/// for auto-suspended strategies. Rehabilitation *eligibility* only —
/// adaptive-learning (other owner) records shadow stats and a human
/// reactivates; nothing here auto-activates a strategy.
pub mod momentum_entry {
    pub use momentum::entry::{
        setups_for_stage, stage_allows_setup, CooldownConfig, Cooldowns, EntrySignal,
        SetupKind, SignalDedup,
    };
    pub use momentum::rehab::{eligible_for_reactivation, RehabConfig, ShadowStats};
    pub use momentum::sizing::{
        check_sizing, should_recheck, BindingConstraint, InfeasibleCacheEntry, SizingFeasible,
        SizingInput,
    };
    pub use momentum::NoTradeReason;
}
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryTimingVerdict {
    ExecuteNow,
    WaitForPullback,
    RejectFomoOverextended,
    RejectSignalExpired,
    RejectTrapOrShock,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntryTimingAssessment {
    pub verdict: EntryTimingVerdict,
    pub ideal_entry_price: Decimal,
    pub overextension_z: f64,
    pub reason: String,
    pub thesis: Option<TradeThesis>,
}

/// A deferred high-quality setup awaiting a clean closed-bar pullback / Session VWAP retest
/// before its signal half-life TTL expires (pullback-trading & vwap-trading skills).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PendingPullbackSetup {
    pub setup_id: Uuid,
    pub symbol: Symbol,
    pub side: Side,
    pub strategy_id: String,
    pub regime: MarketRegime,
    pub trigger_price: Decimal,
    pub hard_sl: Decimal,
    pub confidence_0_100: f64,
    pub max_hold_secs: i64,
    pub max_z_overextension: f64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub rationale: String,
    #[serde(default)]
    pub setup_grade: SetupGrade,
    #[serde(default = "default_pb_confluence")]
    pub confluence_score_0_100: f64,
}

fn default_pb_confluence() -> f64 {
    GRADE_A_CONFLUENCE_MIN
}

/// Strictly bounded Stateful Pullback Trigger Queue (max 16 symbols -> O(1) RAM on 2-core VPS).
/// Converts `WaitForPullback` verdicts into actual closed-bar confirmed retest entries instead of discarding them.
#[derive(Debug, Clone)]
pub struct PullbackWatchlist {
    max_entries: usize,
    pending: HashMap<Symbol, PendingPullbackSetup>,
}

impl Default for PullbackWatchlist {
    fn default() -> Self {
        Self::new(16)
    }
}

impl PullbackWatchlist {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.clamp(4, 64),
            pending: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn list(&self) -> Vec<PendingPullbackSetup> {
        self.pending.values().cloned().collect()
    }

    /// Restores persisted non-expired pullback setups after daemon restart (bounded by `max_entries`).
    pub fn restore(&mut self, items: Vec<PendingPullbackSetup>, now: DateTime<Utc>) {
        self.pending.clear();
        let mut valid: Vec<PendingPullbackSetup> = items
            .into_iter()
            .filter(|s| now <= s.expires_at)
            .collect();
        valid.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        for s in valid.into_iter().take(self.max_entries) {
            self.pending.insert(s.symbol.clone(), s);
        }
    }

    pub fn prune_expired(&mut self, now: DateTime<Utc>) {
        self.pending.retain(|_, s| now <= s.expires_at);
    }

    /// Enqueues (or refreshes) a setup returned with `EntryTimingVerdict::WaitForPullback`.
    pub fn enqueue_from_wait(
        &mut self,
        signal: &StrategySignal,
        assessment: &EntryTimingAssessment,
        now: DateTime<Utc>,
    ) {
        if assessment.verdict != EntryTimingVerdict::WaitForPullback || now >= signal.signal_expires_at {
            return;
        }
        self.prune_expired(now);
        if !self.pending.contains_key(&signal.symbol) && self.pending.len() >= self.max_entries {
            if let Some(oldest_sym) = self
                .pending
                .values()
                .min_by_key(|s| s.created_at)
                .map(|s| s.symbol.clone())
            {
                self.pending.remove(&oldest_sym);
            }
        }
        self.pending.insert(
            signal.symbol.clone(),
            PendingPullbackSetup {
                setup_id: Uuid::new_v4(),
                symbol: signal.symbol.clone(),
                side: signal.side,
                strategy_id: signal.strategy_id.clone(),
                regime: signal.regime,
                trigger_price: assessment.ideal_entry_price,
                hard_sl: signal.suggested_hard_sl,
                confidence_0_100: signal.confidence_0_100,
                max_hold_secs: signal.max_hold_secs,
                max_z_overextension: signal.max_z_overextension,
                created_at: now,
                expires_at: signal.signal_expires_at,
                rationale: signal.rationale.clone(),
                setup_grade: signal.setup_grade,
                confluence_score_0_100: signal.confluence_score_0_100,
            },
        );
    }

    /// Evaluates whether a pending pullback setup on `symbol` has been invalidated or confirmed
    /// by a closed-bar retest + directional resumption + healthy RVOL (`pullback-trading` skill).
    #[allow(clippy::too_many_arguments)]
    pub fn try_trigger_for_symbol(
        &mut self,
        symbol: &Symbol,
        candles: &[Candle],
        features: &SharedQuantFeatures,
        structure: &StructureAnalysis,
        flow: &OrderFlowAnalysis,
        regime: &RegimeAssessment,
        now: DateTime<Utc>,
    ) -> Option<StrategySignal> {
        let setup = self.pending.get(symbol)?.clone();

        // 1. Evict on TTL expiry, shock, or opposing trap
        if now > setup.expires_at
            || regime.flash_crash_detected
            || regime.extreme_pump_detected
            || (setup.side == Side::Long && structure.bull_trap_detected)
            || (setup.side == Side::Short && structure.bear_trap_detected)
        {
            self.pending.remove(symbol);
            return None;
        }

        // Evaluate strictly on the latest CLOSED candle to avoid intrabar fakeouts
        let closed_bar = if candles.len() >= 2 && !candles.last().unwrap().is_closed {
            &candles[candles.len() - 2]
        } else {
            candles.last()?
        };

        // 2. Evict if Hard SL was already breached during pullback
        let sl_breached = match setup.side {
            Side::Long => closed_bar.low <= setup.hard_sl || closed_bar.close <= setup.hard_sl,
            Side::Short => closed_bar.high >= setup.hard_sl || closed_bar.close >= setup.hard_sl,
        };
        if sl_breached {
            self.pending.remove(symbol);
            return None;
        }

        // 3. Check closed-bar pullback tap into trigger zone + directional resumption + RVOL
        let zone_tol_up = setup.trigger_price * Decimal::new(1002, 3); // +0.2%
        let zone_tol_dn = setup.trigger_price * Decimal::new(998, 3);  // -0.2%
        let aligned_flow = match setup.side {
            Side::Long => flow.aggression_imbalance,
            Side::Short => -flow.aggression_imbalance,
        };
        let signed_z = match setup.side {
            Side::Long => features.z_score_from_kalman,
            Side::Short => -features.z_score_from_kalman,
        };

        let tapped_and_resumed = match setup.side {
            Side::Long => {
                closed_bar.low <= zone_tol_up
                    && closed_bar.close > setup.hard_sl
                    && (closed_bar.close >= closed_bar.open || aligned_flow > 0.05)
            }
            Side::Short => {
                closed_bar.high >= zone_tol_dn
                    && closed_bar.close < setup.hard_sl
                    && (closed_bar.close <= closed_bar.open || aligned_flow > 0.05)
            }
        };

        if tapped_and_resumed
            && features.relative_volume_rvol >= 0.75
            && signed_z <= setup.max_z_overextension * 0.72
        {
            self.pending.remove(symbol);
            // Confirmed retest bounce adds +4 confluence points (can promote GradeB -> GradeA!)
            let boosted_conf = (setup.confluence_score_0_100 + 4.0).clamp(0.0, 100.0);
            let final_grade = if boosted_conf >= GRADE_A_CONFLUENCE_MIN {
                SetupGrade::GradeA
            } else {
                setup.setup_grade
            };
            return Some(StrategySignal {
                strategy_id: format!("{}_pullback", setup.strategy_id),
                symbol: setup.symbol,
                side: setup.side,
                regime: regime.regime,
                entry_price: closed_bar.close.round_dp(8),
                suggested_hard_sl: setup.hard_sl,
                confidence_0_100: setup.confidence_0_100,
                signal_expires_at: setup.expires_at,
                max_hold_secs: setup.max_hold_secs,
                max_z_overextension: setup.max_z_overextension,
                rationale: format!(
                    "Confirmed closed-bar pullback/VWAP retest near {} (RVOL {:.2}x, flow {:+.2}) | origin: {}",
                    setup.trigger_price, features.relative_volume_rvol, aligned_flow, setup.rationale
                ),
                setup_grade: final_grade,
                confluence_score_0_100: boosted_conf,
                confluence_factors: vec!["Confirmed closed-bar pullback/VWAP retest (+4)".into()],
                consensus_count: 1,
            });
        }

        None
    }
}

/// Entry Timing Intelligence (PRD Doc 04 Sec 2 & 3 + pullback-trading & vwap-trading skills).
/// Enforces Anti-FOMO, Signal Half-Life (TTL), Trap rejection, VWAP-anchored pullback targets,
/// and structured Trade Thesis creation.
pub fn evaluate_entry_timing(
    signal: &StrategySignal,
    features: &SharedQuantFeatures,
    structure: &StructureAnalysis,
    flow: &OrderFlowAnalysis,
    regime: &RegimeAssessment,
    now: DateTime<Utc>,
    max_z_overextension: f64,
) -> EntryTimingAssessment {
    // 1. Signal Half-Life (TTL) check
    if now > signal.signal_expires_at {
        return EntryTimingAssessment {
            verdict: EntryTimingVerdict::RejectSignalExpired,
            ideal_entry_price: signal.entry_price,
            overextension_z: features.z_score_from_kalman,
            reason: "Signal exceeded half-life TTL without confirmation; auto-cancelled".into(),
            thesis: None,
        };
    }

    // 2. Market shock / extreme pump / flash crash & trap protection (Crisis Scenario #2)
    if regime.flash_crash_detected || regime.extreme_pump_detected {
        return EntryTimingAssessment {
            verdict: EntryTimingVerdict::RejectTrapOrShock,
            ideal_entry_price: signal.entry_price,
            overextension_z: features.z_score_from_kalman,
            reason: format!(
                "Anti-FOMO / Market Shock filter blocked entry (shock {:.2} sigma)",
                regime.shock_magnitude_sigma
            ),
            thesis: None,
        };
    }
    if (signal.side == Side::Long && structure.bull_trap_detected)
        || (signal.side == Side::Short && structure.bear_trap_detected)
    {
        return EntryTimingAssessment {
            verdict: EntryTimingVerdict::RejectTrapOrShock,
            ideal_entry_price: signal.entry_price,
            overextension_z: features.z_score_from_kalman,
            reason: "Fake breakout / trap detected; refusing entry".into(),
            thesis: None,
        };
    }

    // 3. Anti-FOMO Overextension check (do not chase price far above/below Kalman mean)
    let signed_z = match signal.side {
        Side::Long => features.z_score_from_kalman,
        Side::Short => -features.z_score_from_kalman,
    };
    if signed_z > max_z_overextension {
        let ideal = match signal.side {
            Side::Long => structure.nearest_support,
            Side::Short => structure.nearest_resistance,
        };
        return EntryTimingAssessment {
            verdict: EntryTimingVerdict::RejectFomoOverextended,
            ideal_entry_price: ideal,
            overextension_z: signed_z,
            reason: format!(
                "Anti-FOMO triggered: price overextended ({:+.2} ATR from Kalman level > {:.2})",
                signed_z, max_z_overextension
            ),
            thesis: None,
        };
    }

    // 4. Wait for pullback if moderately extended and order flow is not strongly aligned with trade direction.
    // Anchor pullback target to Session VWAP when VWAP sits cleanly inside the retracement zone!
    let aligned_flow = match signal.side {
        Side::Long => flow.aggression_imbalance,
        Side::Short => -flow.aggression_imbalance,
    };
    if signed_z > max_z_overextension * 0.72 && aligned_flow < 0.25 {
        let mid_struct = match signal.side {
            Side::Long => (signal.entry_price + structure.nearest_support) / Decimal::TWO,
            Side::Short => (signal.entry_price + structure.nearest_resistance) / Decimal::TWO,
        };
        let vwap_dec = Decimal::from_f64(features.session_vwap);
        let pullback_target = match (signal.side, vwap_dec) {
            (Side::Long, Some(vw))
                if vw > structure.nearest_support && vw < signal.entry_price =>
            {
                (mid_struct + vw) / Decimal::TWO
            }
            (Side::Short, Some(vw))
                if vw < structure.nearest_resistance && vw > signal.entry_price =>
            {
                (mid_struct + vw) / Decimal::TWO
            }
            _ => mid_struct,
        };
        return EntryTimingAssessment {
            verdict: EntryTimingVerdict::WaitForPullback,
            ideal_entry_price: pullback_target.round_dp(8),
            overextension_z: signed_z,
            reason: format!(
                "Direction valid but entry timing suboptimal (Z={:+.2}, flow={:+.2}); queued pullback/VWAP target near {}",
                signed_z,
                aligned_flow,
                pullback_target.round_dp(8)
            ),
            thesis: None,
        };
    }

    // 5. Generate formal Trade Thesis with explicit invalidation criteria (PRD Doc 04 Sec 3).
    // Guarantee structural invalidation lies strictly on the protective side of entry (between entry & Hard SL).
    let structural_invalidation_price = match signal.side {
        Side::Long => {
            if structure.nearest_support < signal.entry_price {
                structure.nearest_support.max(signal.suggested_hard_sl)
            } else {
                signal.suggested_hard_sl
            }
        }
        Side::Short => {
            if structure.nearest_resistance > signal.entry_price {
                structure.nearest_resistance.min(signal.suggested_hard_sl)
            } else {
                signal.suggested_hard_sl
            }
        }
    };
    let thesis = TradeThesis {
        thesis_id: Uuid::new_v4(),
        strategy_id: signal.strategy_id.clone(),
        regime_at_entry: signal.regime,
        rationale: signal.rationale.clone(),
        structural_invalidation_price,
        min_momentum_score: 25.0,
        min_order_flow_alignment: -0.25,
        max_hold_secs: signal.max_hold_secs,
        created_at: now,
        current_health: ThesisHealth::Intact,
        invalidation_reasons: Vec::new(),
    };

    EntryTimingAssessment {
        verdict: EntryTimingVerdict::ExecuteNow,
        ideal_entry_price: signal.entry_price,
        overextension_z: signed_z,
        reason: "Entry timing validated with acceptable distance from structure & live thesis".into(),
        thesis: Some(thesis),
    }
}
