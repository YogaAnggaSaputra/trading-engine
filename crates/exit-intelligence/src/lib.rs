use chrono::{DateTime, Utc};
use derivatives::DerivativesAnalysis;
use domain::{ExitMechanism, OperationalMode, Position, Side, ThesisHealth, TpPlan};
use liquidity::LiquidityAnalysis;
use market_structure::StructureAnalysis;
use order_flow::OrderFlowAnalysis;
use prediction::MultiScenarioPrediction;
use profit_protection::ProtectionUpdate;
use quantitative::{first_passage_tp_before_sl_student_t, SharedQuantFeatures};
use regime::RegimeAssessment;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub enum ExitAction {
    Hold {
        note: String,
    },
    PartialClose {
        close_pct: Decimal,
        mechanism: ExitMechanism,
        label: String,
        continuation_score: f64,
        reversal_score: f64,
        note: String,
    },
    FullClose {
        mechanism: ExitMechanism,
        note: String,
    },
}

/// Predictive Target Engine (PRD Doc 04 Sec 4):
/// Computes dynamic TP1 (40%), TP2 (35%), TP3 (25%) from structure, EWMA/ATR volatility,
/// liquidity zones, and First-Passage Probability to hit TP before Hard SL.
pub fn build_predictive_tp_plan(
    entry: Decimal,
    hard_sl: Decimal,
    side: Side,
    features: &SharedQuantFeatures,
    structure: &StructureAnalysis,
    liquidity: &LiquidityAnalysis,
) -> TpPlan {
    let risk_unit = (entry - hard_sl).abs().max(entry * Decimal::new(3, 3));
    let sign = side.sign();

    // Blend volatility/R multiples with nearest structural & liquidity magnets
    let base_tp1 = entry + sign * risk_unit * Decimal::new(15, 1); // 1.5R
    let base_tp2 = entry + sign * risk_unit * Decimal::new(26, 1); // 2.6R
    let base_tp3 = entry + sign * risk_unit * Decimal::new(40, 1); // 4.0R

    let structural_target = match side {
        Side::Long => structure.nearest_resistance.max(liquidity.volume_profile.vah),
        Side::Short => structure.nearest_support.min(liquidity.volume_profile.val),
    };
    let tp1_price = if (structural_target - entry) * sign > risk_unit * Decimal::new(11, 1)
        && (structural_target - entry) * sign < risk_unit * Decimal::new(20, 1)
    {
        structural_target.round_dp(8)
    } else {
        base_tp1.round_dp(8)
    };
    let tp2_price = base_tp2.round_dp(8);
    let tp3_price = base_tp3.round_dp(8);

    let spot = entry.to_f64().unwrap_or(1.0);
    let sl_f = hard_sl.to_f64().unwrap_or(spot * 0.99);
    let drift = features.kalman_velocity;
    // Use GARCH(1,1) / Yang-Zhang conditional volatility + Student-t fat-tail degrees of freedom
    let vol = features
        .garch_volatility
        .max(features.yang_zhang_volatility)
        .max(features.ewma_volatility)
        .max(0.002);
    let nu = features.student_t_df;

    let p1 = first_passage_tp_before_sl_student_t(spot, tp1_price.to_f64().unwrap_or(spot), sl_f, side, drift, vol, nu);
    let p2 = first_passage_tp_before_sl_student_t(spot, tp2_price.to_f64().unwrap_or(spot), sl_f, side, drift, vol, nu);
    let p3 = first_passage_tp_before_sl_student_t(spot, tp3_price.to_f64().unwrap_or(spot), sl_f, side, drift, vol, nu);

    // Weighted blended R:R (40% TP1 + 35% TP2 + 25% TP3)
    let r1 = ((tp1_price - entry).abs() / risk_unit) * Decimal::new(40, 2);
    let r2 = ((tp2_price - entry).abs() / risk_unit) * Decimal::new(35, 2);
    let r3 = ((tp3_price - entry).abs() / risk_unit) * Decimal::new(25, 2);

    TpPlan {
        tp1_price,
        tp1_close_pct: Decimal::new(40, 0),
        tp1_first_passage_prob: p1,
        tp2_price,
        tp2_close_pct: Decimal::new(35, 0),
        tp2_first_passage_prob: p2,
        tp3_price,
        tp3_close_pct: Decimal::new(25, 0),
        tp3_first_passage_prob: p3,
        expected_rr: (r1 + r2 + r3).round_dp(2),
    }
}

/// Adapts a `TpPlan`'s partial-close schedule automatically to position notional vs contract `min_notional`
/// so micro deposits ($5/$6/$10/$20 -> 2-stage 50/50% or 1-stage 100%) NEVER fail Binance `-4164`!
pub fn adapt_tp_plan_for_notional(
    plan: &mut TpPlan,
    entry: Decimal,
    hard_sl: Decimal,
    position_notional_usdt: Decimal,
    min_notional_usdt: Decimal,
) {
    let min_n = min_notional_usdt.max(Decimal::ONE);
    let risk_unit = (entry - hard_sl).abs().max(entry * Decimal::new(3, 3));
    if position_notional_usdt >= min_n * Decimal::new(42, 1) {
        // Full 3-stage institutional schedule (40% / 35% / 25%)
        plan.tp1_close_pct = Decimal::new(40, 0);
        plan.tp2_close_pct = Decimal::new(35, 0);
        plan.tp3_close_pct = Decimal::new(25, 0);
    } else if position_notional_usdt >= min_n * Decimal::new(21, 1) {
        // Micro 2-stage schedule (50% / 50%) — both legs cleanly exceed Binance min_notional!
        plan.tp1_close_pct = Decimal::new(50, 0);
        plan.tp2_close_pct = Decimal::new(50, 0);
        plan.tp3_close_pct = Decimal::ZERO;
    } else {
        // Ultra-micro 1-stage schedule (100% clean full close, zero dust risk).
        // Avoid cutting Nano winners short at 1.1R-1.5R: lift single-stage target to at least 2.0R
        // (capped at TP2) while Break-Even at 0.7R & Adaptive Trailing at 1.25R guard profits!
        plan.tp1_close_pct = Decimal::new(100, 0);
        plan.tp2_close_pct = Decimal::ZERO;
        plan.tp3_close_pct = Decimal::ZERO;
        let sign = if plan.tp1_price >= entry {
            Decimal::ONE
        } else {
            -Decimal::ONE
        };
        let min_single_target_dist = risk_unit * Decimal::new(20, 1); // 2.0R
        if (plan.tp1_price - entry).abs() < min_single_target_dist {
            let lifted = (entry + sign * min_single_target_dist).max(Decimal::new(1, 8)).round_dp(8);
            plan.tp1_price = lifted;
        }
    }
    let w1 = plan.tp1_close_pct / Decimal::new(100, 0);
    let w2 = plan.tp2_close_pct / Decimal::new(100, 0);
    let w3 = plan.tp3_close_pct / Decimal::new(100, 0);
    let r1 = ((plan.tp1_price - entry).abs() / risk_unit) * w1;
    let r2 = ((plan.tp2_price - entry).abs() / risk_unit) * w2;
    let r3 = ((plan.tp3_price - entry).abs() / risk_unit) * w3;
    plan.expected_rr = (r1 + r2 + r3).round_dp(2);
}

/// Trade Thesis Evaluator (PRD Doc 04 Sec 3): continuously checks if entry thesis is still valid.
pub fn evaluate_trade_thesis(
    pos: &mut Position,
    mark_price: Decimal,
    structure: &StructureAnalysis,
    flow: &OrderFlowAnalysis,
    derivs: &DerivativesAnalysis,
    now: DateTime<Utc>,
) -> ThesisHealth {
    let mut violations = Vec::new();
    match pos.side {
        Side::Long => {
            if structure.choch_bearish {
                violations.push("Bearish CHoCH invalidated bullish structure".into());
            }
            if mark_price < pos.thesis.structural_invalidation_price {
                violations.push("Structural support breached".into());
            }
            if flow.aggression_imbalance < pos.thesis.min_order_flow_alignment {
                violations.push("Order flow turned aggressively bearish".into());
            }
            if derivs.extreme_funding_flag && derivs.funding_rate_bps > 12.0 {
                violations.push("Extreme positive funding eroding long expectancy".into());
            }
        }
        Side::Short => {
            if structure.choch_bullish {
                violations.push("Bullish CHoCH invalidated bearish structure".into());
            }
            if mark_price > pos.thesis.structural_invalidation_price {
                violations.push("Structural resistance breached".into());
            }
            if -flow.aggression_imbalance < pos.thesis.min_order_flow_alignment {
                violations.push("Order flow turned aggressively bullish".into());
            }
            if derivs.extreme_funding_flag && derivs.funding_rate_bps < -12.0 {
                violations.push("Extreme negative funding eroding short expectancy".into());
            }
        }
    }
    if structure.momentum_score < pos.thesis.min_momentum_score && structure.momentum_exhaustion > 65.0 {
        violations.push("Severe momentum decay & exhaustion".into());
    }
    let elapsed = (now - pos.opened_at).num_seconds();
    if elapsed > pos.thesis.max_hold_secs {
        violations.push(format!("Trade duration {}s exceeded max_hold_secs", elapsed));
    }

    let health = if violations.len() >= 2 {
        ThesisHealth::Invalidated
    } else if violations.len() == 1 {
        ThesisHealth::Weakening
    } else {
        ThesisHealth::Intact
    };
    pos.thesis.current_health = health;
    pos.thesis.invalidation_reasons = violations;
    health
}

/// Dynamic Exit Decision Engine supporting ALL 13 Exit Mechanisms (PRD Doc 04 Sec 5).
#[allow(clippy::too_many_arguments)]
pub fn evaluate_dynamic_exit(
    pos: &Position,
    mark_price: Decimal,
    mode: OperationalMode,
    portfolio_risk_breached: bool,
    features: &SharedQuantFeatures,
    structure: &StructureAnalysis,
    flow: &OrderFlowAnalysis,
    derivs: &DerivativesAnalysis,
    liquidity: &LiquidityAnalysis,
    regime: &RegimeAssessment,
    prediction: &MultiScenarioPrediction,
    protection: &ProtectionUpdate,
    now: DateTime<Utc>,
) -> ExitAction {
    // 1. P0 Hard Stop Loss (absolute, never overridden by any prediction!)
    let hard_sl_hit = match pos.side {
        Side::Long => mark_price <= pos.hard_sl,
        Side::Short => mark_price >= pos.hard_sl,
    };
    if hard_sl_hit {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::HardStopLoss,
            note: format!("P0 Hard Stop Loss hit at {mark_price} (Hard SL={})", pos.hard_sl),
        };
    }

    // 2. Asymmetric Emergency Exit (Global Emergency / Flash Crash against Long / Extreme Pump against Short)
    let adverse_extreme_shock = match pos.side {
        Side::Long => regime.flash_crash_detected,
        Side::Short => regime.extreme_pump_detected,
    };
    if mode == OperationalMode::Emergency || adverse_extreme_shock {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::EmergencyExit,
            note: format!(
                "Asymmetric emergency exit triggered (mode={:?}, side={}, shock={:.2} sigma)",
                mode, pos.side, regime.shock_magnitude_sigma
            ),
        };
    }

    // 3. Portfolio Risk Exit
    if portfolio_risk_breached {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::PortfolioRiskExit,
            note: "Portfolio drawdown/exposure circuit breaker requires closing position".into(),
        };
    }

    // 4. Adaptive Trailing Stop Hit (active_sl tighter than hard_sl)
    let active_sl_hit = match pos.side {
        Side::Long => mark_price <= pos.active_sl && pos.active_sl > pos.hard_sl,
        Side::Short => mark_price >= pos.active_sl && pos.active_sl < pos.hard_sl,
    };
    if active_sl_hit {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::AdaptiveTrailing,
            note: format!("Adaptive trailing/break-even stop triggered at {}", pos.active_sl),
        };
    }

    // Position-relative continuation & reversal scores (prevents opposite-side flips looking like "strong continuation")
    let (cont, rev) = prediction.position_continuation_and_reversal(
        pos.side,
        structure.momentum_score,
        structure.momentum_exhaustion,
    );

    // 5. Windfall Spike Harvesting (75% Lock + 25% Ultra-Tight 0.45x ATR Runner) & Volatility Exit
    let favorable_parabolic_spike = match pos.side {
        Side::Long => regime.extreme_pump_detected,
        Side::Short => regime.flash_crash_detected,
    };
    let r_now = pos.unrealized_r(mark_price);
    if favorable_parabolic_spike && r_now >= Decimal::ONE {
        if !pos.windfall_harvested && !pos.tp2_hit {
            // Micro-aware Windfall Harvest split:
            // - 3-stage (tp3 > 0): 75% harvest / 25% ultra-tight runner
            // - 2-stage micro (tp2 > 0, tp3 == 0): 50% harvest / 50% ultra-tight runner (both >= min_notional!)
            // - 1-stage ultra-micro (tp1 >= 100): 100% FullClose cleanly
            if pos.tp_plan.tp1_close_pct >= Decimal::new(100, 0) {
                return ExitAction::FullClose {
                    mechanism: ExitMechanism::VolatilityExit,
                    note: format!(
                        "Parabolic windfall spike ({:.2} sigma, +{:.2}R) on 1-stage micro position: locking 100% profit cleanly",
                        regime.shock_magnitude_sigma, r_now
                    ),
                };
            }
            let harvest_pct = if pos.tp_plan.tp3_close_pct > Decimal::ZERO {
                Decimal::new(75, 0)
            } else {
                Decimal::new(50, 0)
            };
            let runner_pct = Decimal::new(100, 0) - harvest_pct;
            return ExitAction::PartialClose {
                close_pct: harvest_pct,
                mechanism: ExitMechanism::VolatilityExit,
                label: "Windfall Spike Harvest".into(),
                continuation_score: cont,
                reversal_score: rev,
                note: format!(
                    "Parabolic windfall spike ({:.2} sigma, +{:.2}R): harvesting {}% profit immediately & locking {}% runner on ultra-tight 0.45x ATR trailing",
                    regime.shock_magnitude_sigma, r_now, harvest_pct, runner_pct
                ),
            };
        }
        // Remaining runner rides upward under ultra-tight 0.45x ATR trailing & TP3/WTP ceiling!
    } else if regime.shock_detected && !favorable_parabolic_spike && r_now > Decimal::new(5, 1) {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::VolatilityExit,
            note: format!(
                "Volatility shock ({:.2} sigma) — locking profit immediately",
                regime.shock_magnitude_sigma
            ),
        };
    }

    // 6. Profit Giveback Protection + Thesis Invalidation (Predictive / Dynamic Statistical Exit)
    if protection.profit_giveback_breached && rev >= 55.0 {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::DynamicStatistical,
            note: "Profit giveback threshold breached alongside rising reversal probability".into(),
        };
    }
    if pos.thesis.current_health == ThesisHealth::Invalidated {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::PredictiveExit,
            note: format!(
                "Trade thesis invalidated early: {}",
                pos.thesis.invalidation_reasons.join("; ")
            ),
        };
    }

    // 7. Regime Change Exit (entered in Trending, shifted to choppy Sideways with fading momentum)
    if pos.thesis.regime_at_entry == domain::MarketRegime::Trending
        && regime.regime == domain::MarketRegime::Sideways
        && structure.momentum_score < 30.0
    {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::RegimeChangeExit,
            note: "Market shifted from Trending to Sideways with collapsed momentum".into(),
        };
    }

    // 8. Time-Based Exit (trade half-life expired without progress)
    let elapsed_secs = (now - pos.opened_at).num_seconds();
    if elapsed_secs > pos.thesis.max_hold_secs && pos.unrealized_r(mark_price) < Decimal::new(5, 1) {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::TimeBasedExit,
            note: format!("Position exceeded max hold {}s without sufficient follow-through", pos.thesis.max_hold_secs),
        };
    }

    // 9. Momentum Exhaustion Exit
    if structure.momentum_exhaustion >= 78.0
        && rev >= 65.0
        && pos.unrealized_r(mark_price) > Decimal::new(6, 1)
    {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::MomentumExit,
            note: format!(
                "Extreme momentum exhaustion ({:.0}/100) & reversal score {:.0}/100",
                structure.momentum_exhaustion, rev
            ),
        };
    }

    // 10. Liquidity Exit (approaching major opposing liquidity/absorption wall OR 1D Hawkes counter-cascade!)
    let adverse_hawkes_cascade = match pos.side {
        Side::Long => derivs.hawkes_sell_liq_intensity >= 3.0,
        Side::Short => derivs.hawkes_buy_liq_intensity >= 3.0,
    };
    if adverse_hawkes_cascade
        && (pos.unrealized_r(mark_price) > Decimal::new(3, 1)
            || pos.thesis.current_health != ThesisHealth::Intact)
    {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::LiquidityExit,
            note: format!(
                "1D Hawkes opposing liquidation cascade erupting (buy={:.2}, sell={:.2}); exiting ahead of cascade sweep",
                derivs.hawkes_buy_liq_intensity, derivs.hawkes_sell_liq_intensity
            ),
        };
    }
    if flow.absorption_detected && liquidity.liquidity_sweep_detected && pos.unrealized_r(mark_price) > Decimal::ONE {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::LiquidityExit,
            note: "Liquidity sweep + order flow absorption detected in profit; exiting into liquidity".into(),
        };
    }

    // 11. At-TP Dynamic Evaluation (TP1, TP2, TP3) — PRD Doc 04 Sec 5.1

    let tp3_hit = match pos.side {
        Side::Long => mark_price >= pos.tp_plan.tp3_price,
        Side::Short => mark_price <= pos.tp_plan.tp3_price,
    };
    if tp3_hit {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::StaticR,
            note: format!("TP3 target reached at {} — closing remaining position", pos.tp_plan.tp3_price),
        };
    }

    let tp2_hit = !pos.tp2_hit
        && match pos.side {
            Side::Long => mark_price >= pos.tp_plan.tp2_price,
            Side::Short => mark_price <= pos.tp_plan.tp2_price,
        };
    if tp2_hit {
        if pos.tp_plan.tp3_close_pct <= Decimal::ZERO || rev >= 62.0 || cont < 45.0 {
            return ExitAction::FullClose {
                mechanism: if pos.tp_plan.tp3_close_pct <= Decimal::ZERO {
                    ExitMechanism::StaticR
                } else {
                    ExitMechanism::PredictiveExit
                },
                note: if pos.tp_plan.tp3_close_pct <= Decimal::ZERO {
                    format!(
                        "TP2 final target reached on 2-stage micro plan at {} — closing remaining 50%",
                        pos.tp_plan.tp2_price
                    )
                } else {
                    format!(
                        "TP2 reached with high reversal score ({rev:.0}/100); full close preferred over holding for TP3"
                    )
                },
            };
        }
        // Close ~58% of remaining (which is 35% of original when 60% remains)
        return ExitAction::PartialClose {
            close_pct: Decimal::from_f64(58.33).unwrap_or(Decimal::new(50, 0)),
            mechanism: ExitMechanism::PartialExit,
            label: "TP2 Reached".into(),
            continuation_score: cont,
            reversal_score: rev,
            note: format!(
                "TP2 hit with continuation {cont:.0}/100; locking 35% of original size & trailing final 25% to TP3"
            ),
        };
    }

    let tp1_hit = !pos.tp1_hit
        && match pos.side {
            Side::Long => mark_price >= pos.tp_plan.tp1_price,
            Side::Short => mark_price <= pos.tp_plan.tp1_price,
        };
    if tp1_hit {
        if pos.tp_plan.tp1_close_pct >= Decimal::new(100, 0) {
            return ExitAction::FullClose {
                mechanism: ExitMechanism::StaticR,
                note: format!(
                    "TP1 target reached on 1-stage micro plan at {} — closing 100% cleanly",
                    pos.tp_plan.tp1_price
                ),
            };
        }
        let adverse_extreme_funding = match pos.side {
            Side::Long => derivs.funding_rate_bps >= 8.0,
            Side::Short => derivs.funding_rate_bps <= -8.0,
        };
        if rev >= 65.0 || cont < 40.0 || (adverse_extreme_funding && pos.unrealized_r(mark_price) > Decimal::ONE) {
            return ExitAction::FullClose {
                mechanism: ExitMechanism::DynamicStatistical,
                note: format!(
                    "TP1 reached with weak continuation or adverse funding ({cont:.0}/100, rev={rev:.0}/100, funding={:+.1}bps); taking full profit",
                    derivs.funding_rate_bps
                ),
            };
        }
        return ExitAction::PartialClose {
            close_pct: pos.tp_plan.tp1_close_pct, // 50% on 2-stage micro, 40% on 3-stage standard
            mechanism: ExitMechanism::PartialExit,
            label: "TP1 Reached".into(),
            continuation_score: cont,
            reversal_score: rev,
            note: format!(
                "Strong continuation ({cont:.0}/100) & low reversal ({rev:.0}/100); partial close {}% + Adaptive Trailing",
                pos.tp_plan.tp1_close_pct
            ),
        };
    }

    // 12. Funding bleed check (Crisis Scenario #13)
    let adverse_funding = match pos.side {
        Side::Long => derivs.funding_rate_bps >= 15.0,
        Side::Short => derivs.funding_rate_bps <= -15.0,
    };
    if adverse_funding && (features.kalman_velocity.abs() < 0.001 || cont < 65.0) {
        return ExitAction::FullClose {
            mechanism: ExitMechanism::DynamicStatistical,
            note: format!(
                "Extreme adverse funding ({:+.1} bps/8h) with insufficient trend continuation ({cont:.0}/100) erodes net expectancy; closing",
                derivs.funding_rate_bps
            ),
        };
    }

    ExitAction::Hold {
        note: format!(
            "Thesis intact (cont={cont:.0}/100, rev={rev:.0}/100, active_sl={})",
            pos.active_sl
        ),
    }
}
