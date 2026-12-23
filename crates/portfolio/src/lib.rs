use chrono::{DateTime, Datelike, Utc};
use domain::{Position, Side, Symbol, TradeRecord};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use statistics::{portfolio_volatility, ShrinkageCovarianceMatrix};
use std::collections::HashMap;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PortfolioRiskSnapshot {
    pub equity_usdt: Decimal,
    pub available_margin_usdt: Decimal,
    pub peak_equity_usdt: Decimal,
    pub total_unrealized_pnl: Decimal,
    pub total_notional_exposure_usdt: Decimal,
    pub exposure_pct_of_equity: Decimal,
    pub open_positions_count: usize,
    pub daily_drawdown_pct: Decimal,
    pub weekly_drawdown_pct: Decimal,
    pub total_drawdown_pct: Decimal,
    /// Effective streak after time decay (what risk/sizing must use).
    pub consecutive_losses: u32,
    /// Stored streak before decay at capture time (audit/history).
    #[serde(default)]
    pub consecutive_losses_raw: u32,
    #[serde(default)]
    pub streak_decay_total_steps: u64,
    pub trades_today: u32,
    pub long_exposure_usdt: Decimal,
    pub short_exposure_usdt: Decimal,
    /// Current Ledoit-Wolf EWMA covariance portfolio return volatility per bar (sqrt(w^T Sigma w), in %).
    #[serde(default)]
    pub portfolio_vol_bar_pct: f64,
    pub captured_at: DateTime<Utc>,
}

/// Serializable risk-anchor snapshot persisted in SQLite `system_state` so VPS/daemon restarts
/// NEVER wipe `trades_today`, `consecutive_losses`, or daily/weekly/peak drawdown anchors!
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedRiskState {
    pub equity_usdt: Decimal,
    pub peak_equity_usdt: Decimal,
    pub day_start_equity_usdt: Decimal,
    pub week_start_equity_usdt: Decimal,
    pub last_day_ordinal: u32,
    pub last_iso_week: u32,
    pub consecutive_losses: u32,
    pub trades_today: u32,
    /// Last closed-trade time; decay anchor for anti-lockout. Old state
    /// files without it restore as None and get anchored at restore time
    /// (no retroactive decay credit for unknown idle time).
    #[serde(default)]
    pub last_closed_trade_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub streak_decay_anchor_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub streak_decay_total_steps: u64,
    #[serde(default)]
    pub last_streak_decay_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_streak_before_decay: Option<u32>,
}

/// Live portfolio ledger tracking equity, drawdowns, exposure, correlation clusters,
/// Ledoit-Wolf EWMA covariance matrix, & losing streaks.
#[derive(Debug, Clone)]
pub struct PortfolioBook {
    pub equity_usdt: Decimal,
    pub peak_equity_usdt: Decimal,
    pub day_start_equity_usdt: Decimal,
    pub week_start_equity_usdt: Decimal,
    pub last_day_ordinal: u32,
    pub last_iso_week: u32,
    pub consecutive_losses: u32,
    pub trades_today: u32,
    pub last_closed_trade_at: Option<DateTime<Utc>>,
    pub streak_decay_anchor_at: Option<DateTime<Utc>>,
    pub streak_decay_total_steps: u64,
    pub last_streak_decay_at: Option<DateTime<Utc>>,
    pub last_streak_before_decay: Option<u32>,
    /// Configured decay period (seconds per effective-streak step).
    pub losing_streak_decay_secs: i64,
    pub losing_streak_decay_floor: u32,
    pub open_positions: HashMap<Symbol, Position>,
    pub correlations: HashMap<(Symbol, Symbol), f64>,
    pub shrinkage_cov: Option<ShrinkageCovarianceMatrix>,
}

/// One materialized anti-lockout decay (for log/state audit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreakDecayEvent {
    pub before: u32,
    pub after: u32,
    pub steps: u32,
    pub at: DateTime<Utc>,
}

impl PortfolioBook {
    pub fn new(initial_equity: Decimal) -> Self {
        let now = Utc::now();
        Self {
            equity_usdt: initial_equity,
            peak_equity_usdt: initial_equity,
            day_start_equity_usdt: initial_equity,
            week_start_equity_usdt: initial_equity,
            last_day_ordinal: now.ordinal(),
            last_iso_week: now.iso_week().week(),
            consecutive_losses: 0,
            trades_today: 0,
            last_closed_trade_at: None,
            streak_decay_anchor_at: None,
            streak_decay_total_steps: 0,
            last_streak_decay_at: None,
            last_streak_before_decay: None,
            losing_streak_decay_secs: 86_400,
            losing_streak_decay_floor: 0,
            open_positions: HashMap::new(),
            correlations: HashMap::new(),
            shrinkage_cov: None,
        }
    }

    pub fn set_shrinkage_covariance(&mut self, cov: ShrinkageCovarianceMatrix) {
        self.shrinkage_cov = Some(cov);
    }

    pub fn to_persisted_state(&self) -> PersistedRiskState {
        PersistedRiskState {
            equity_usdt: self.equity_usdt,
            peak_equity_usdt: self.peak_equity_usdt,
            day_start_equity_usdt: self.day_start_equity_usdt,
            week_start_equity_usdt: self.week_start_equity_usdt,
            last_day_ordinal: self.last_day_ordinal,
            last_iso_week: self.last_iso_week,
            // Stored streak + anchor: effective streak is recomputed
            // after restore, so persisting effective would double-decay.
            consecutive_losses: self.consecutive_losses,
            trades_today: self.trades_today,
            last_closed_trade_at: self.last_closed_trade_at,
            streak_decay_anchor_at: self.streak_decay_anchor_at,
            streak_decay_total_steps: self.streak_decay_total_steps,
            last_streak_decay_at: self.last_streak_decay_at,
            last_streak_before_decay: self.last_streak_before_decay,
        }
    }

    pub fn restore_persisted_state(&mut self, state: &PersistedRiskState, now: DateTime<Utc>) {
        if state.equity_usdt > Decimal::ZERO {
            self.equity_usdt = state.equity_usdt;
        }
        if state.peak_equity_usdt > Decimal::ZERO {
            self.peak_equity_usdt = state.peak_equity_usdt.max(self.equity_usdt);
        }
        if state.day_start_equity_usdt > Decimal::ZERO {
            self.day_start_equity_usdt = state.day_start_equity_usdt;
        }
        if state.week_start_equity_usdt > Decimal::ZERO {
            self.week_start_equity_usdt = state.week_start_equity_usdt;
        }
        self.last_day_ordinal = state.last_day_ordinal;
        self.last_iso_week = state.last_iso_week;
        self.consecutive_losses = state.consecutive_losses;
        self.trades_today = state.trades_today;
        self.last_closed_trade_at = state.last_closed_trade_at;
        // Unknown idle time in old state files earns no decay credit:
        // anchor at restore time when no anchor was persisted.
        self.streak_decay_anchor_at = state.streak_decay_anchor_at.or(Some(now));
        self.streak_decay_total_steps = state.streak_decay_total_steps;
        self.last_streak_decay_at = state.last_streak_decay_at;
        self.last_streak_before_decay = state.last_streak_before_decay;
        self.rollover_periods(now);
    }

    pub fn set_streak_decay_policy(&mut self, decay_secs: i64, floor: u32) {
        if decay_secs > 0 {
            self.losing_streak_decay_secs = decay_secs;
        }
        self.losing_streak_decay_floor = floor;
    }

    /// Deterministic effective streak at `now`: one step decays per full
    /// `losing_streak_decay_secs` since the anchor, only while flat.
    /// Pure (no mutation); history fields are never erased by decay.
    pub fn effective_consecutive_losses_at(&self, now: DateTime<Utc>) -> u32 {
        self.effective_consecutive_losses_inner(now, self.open_positions.is_empty())
    }

    /// `flat` is explicit so a closing trade can materialize decay that
    /// was earned while flat *before it opened*, even though the closing
    /// position itself is still in the map at record time. A backwards
    /// clock (`now` before the anchor) yields negative elapsed and can
    /// never accelerate decay.
    fn effective_consecutive_losses_inner(&self, now: DateTime<Utc>, flat: bool) -> u32 {
        if self.consecutive_losses <= self.losing_streak_decay_floor
            || !flat
            || self.losing_streak_decay_secs <= 0
        {
            return self.consecutive_losses;
        }
        let Some(anchor) = self.streak_decay_anchor_at else {
            return self.consecutive_losses;
        };
        let elapsed = (now - anchor).num_seconds();
        if elapsed < self.losing_streak_decay_secs {
            return self.consecutive_losses;
        }
        let steps = (elapsed / self.losing_streak_decay_secs).min(u32::MAX as i64) as u32;
        self.consecutive_losses
            .saturating_sub(steps)
            .max(self.losing_streak_decay_floor)
    }

    /// Materializes decay into stored state (audit fields + anchor advance
    /// by whole periods only, preserving remainder). Returns the event to
    /// log/persist, or None when no full period elapsed / not flat.
    pub fn apply_streak_decay(&mut self, now: DateTime<Utc>) -> Option<StreakDecayEvent> {
        self.apply_streak_decay_inner(now, self.open_positions.is_empty())
    }

    fn apply_streak_decay_inner(
        &mut self,
        now: DateTime<Utc>,
        flat: bool,
    ) -> Option<StreakDecayEvent> {
        let after = self.effective_consecutive_losses_inner(now, flat);
        if after >= self.consecutive_losses {
            return None;
        }
        let before = self.consecutive_losses;
        let steps = before - after;
        self.consecutive_losses = after;
        self.streak_decay_total_steps = self.streak_decay_total_steps.saturating_add(steps as u64);
        self.last_streak_decay_at = Some(now);
        self.last_streak_before_decay = Some(before);
        if let Some(anchor) = self.streak_decay_anchor_at {
            self.streak_decay_anchor_at =
                Some(anchor + chrono::Duration::seconds(steps as i64 * self.losing_streak_decay_secs));
        }
        Some(StreakDecayEvent { before, after, steps, at: now })
    }

    /// Detects an external capital deposit (e.g. topping up from $6 -> $20 -> $300 -> $1,000 -> $10,000)
    /// when no positions are open, updating equity & drawdown anchors seamlessly without restart!
    pub fn sync_external_deposit(&mut self, authoritative_wallet_balance: Decimal) -> Option<Decimal> {
        self.sync_external_balance_change(authoritative_wallet_balance, false)
    }

    /// Synchronizes external capital transfers (deposits AND withdrawals when `allow_withdrawal` is true)
    /// while flat so withdrawing profit NEVER triggers a false Daily/Total Drawdown breach or Kill Switch!
    pub fn sync_external_balance_change(
        &mut self,
        authoritative_wallet_balance: Decimal,
        allow_withdrawal: bool,
    ) -> Option<Decimal> {
        if !self.open_positions.is_empty() || authoritative_wallet_balance <= Decimal::ZERO {
            return None;
        }
        let delta = authoritative_wallet_balance - self.equity_usdt;
        if delta > Decimal::new(5, 1) {
            self.equity_usdt = authoritative_wallet_balance;
            self.peak_equity_usdt = self.peak_equity_usdt.max(authoritative_wallet_balance);
            self.day_start_equity_usdt += delta;
            self.week_start_equity_usdt += delta;
            Some(delta)
        } else if allow_withdrawal && delta < -Decimal::new(5, 1) {
            let withdrawn = -delta;
            self.equity_usdt = authoritative_wallet_balance;
            self.day_start_equity_usdt = (self.day_start_equity_usdt - withdrawn).max(authoritative_wallet_balance);
            self.week_start_equity_usdt = (self.week_start_equity_usdt - withdrawn).max(authoritative_wallet_balance);
            self.peak_equity_usdt = (self.peak_equity_usdt - withdrawn).max(authoritative_wallet_balance);
            Some(delta)
        } else {
            None
        }
    }

    /// Synchronizes authoritative exchange wallet balance after an exchange-side close (e.g. Hard SL
    /// or Windfall TP Ceiling triggered on Binance) without distorting daily/weekly drawdown anchors!
    pub fn sync_reconciled_wallet_balance(
        &mut self,
        authoritative_wallet_balance: Decimal,
        update_loss_streak: bool,
    ) -> Decimal {
        if authoritative_wallet_balance <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let delta = authoritative_wallet_balance - self.equity_usdt;
        self.equity_usdt = authoritative_wallet_balance;
        if self.equity_usdt > self.peak_equity_usdt {
            self.peak_equity_usdt = self.equity_usdt;
        }
        if update_loss_streak {
            if delta < -Decimal::new(1, 2) {
                self.consecutive_losses = self.consecutive_losses.saturating_add(1);
            } else if delta > Decimal::new(1, 2) {
                self.consecutive_losses = 0;
            }
            // Exchange-side close is trade activity: decay clock restarts.
            let now = Utc::now();
            self.last_closed_trade_at = Some(now);
            self.streak_decay_anchor_at = Some(now);
        }
        delta
    }

    /// Computes exact Ledoit-Wolf EWMA portfolio return volatility `sqrt(w^T Sigma w)` (per bar)
    /// for current open positions plus an optional prospective trade `(candidate, side, notional)`.
    pub fn projected_portfolio_volatility(
        &self,
        prospective: Option<(&Symbol, Side, Decimal)>,
        mark_prices: &HashMap<Symbol, Decimal>,
    ) -> Option<f64> {
        let cov = self.shrinkage_cov.as_ref()?;
        if cov.assets.is_empty() || self.equity_usdt <= Decimal::ZERO {
            return None;
        }
        let eq = self.equity_usdt.to_f64()?.max(1.0);
        let mut weights = vec![0.0_f64; cov.assets.len()];

        for (i, asset) in cov.assets.iter().enumerate() {
            let sym = Symbol::new(asset);
            if let Some(pos) = self.open_positions.get(&sym) {
                let px = *mark_prices.get(&sym).unwrap_or(&pos.entry_price);
                let signed_notional = pos.notional_remaining(px) * pos.side.sign();
                weights[i] += signed_notional.to_f64().unwrap_or(0.0) / eq;
            }
            if let Some((cand_sym, cand_side, cand_notional)) = prospective {
                if cand_sym == &sym {
                    let signed_n = cand_notional * cand_side.sign();
                    weights[i] += signed_n.to_f64().unwrap_or(0.0) / eq;
                }
            }
        }
        Some(portfolio_volatility(&weights, &cov.matrix))
    }

    pub fn rollover_periods(&mut self, now: DateTime<Utc>) {
        if now.ordinal() != self.last_day_ordinal {
            self.day_start_equity_usdt = self.equity_usdt;
            self.trades_today = 0;
            self.last_day_ordinal = now.ordinal();
        }
        if now.iso_week().week() != self.last_iso_week {
            self.week_start_equity_usdt = self.equity_usdt;
            self.last_iso_week = now.iso_week().week();
        }
    }

    pub fn record_closed_trade(&mut self, trade: &TradeRecord) {
        // Decay earned while flat before this trade opened counts even
        // when the position entered the book without register_open_position
        // (adoption / direct insert): materialize as of opened_at when
        // this was the only position. Holding time itself never decays.
        if self.open_positions.keys().all(|s| s == &trade.symbol) {
            let _ = self.apply_streak_decay_inner(trade.opened_at, true);
        }
        self.rollover_periods(trade.closed_at);
        self.equity_usdt = (self.equity_usdt + trade.net_pnl).max(Decimal::ZERO);
        if self.equity_usdt > self.peak_equity_usdt {
            self.peak_equity_usdt = self.equity_usdt;
        }
        if trade.net_pnl < Decimal::ZERO {
            self.consecutive_losses = self.consecutive_losses.saturating_add(1);
        } else if trade.net_pnl > Decimal::ZERO {
            self.consecutive_losses = 0;
        }
        self.last_closed_trade_at = Some(trade.closed_at);
        self.streak_decay_anchor_at = Some(trade.closed_at);
        self.open_positions.remove(&trade.symbol);
    }

    pub fn register_open_position(&mut self, pos: Position) {
        // Decay earned while flat materializes before this trade; the
        // decay clock then restarts at open (holding time is not idle).
        let _ = self.apply_streak_decay(pos.opened_at);
        self.streak_decay_anchor_at = Some(pos.opened_at);
        self.rollover_periods(pos.opened_at);
        self.trades_today = self.trades_today.saturating_add(1);
        self.open_positions.insert(pos.symbol.clone(), pos);
    }

    /// Registers a position adopted from the exchange (orphan after
    /// restart/mismatch), as opposed to a fresh engine entry: decay
    /// earned while flat before adoption materializes, the decay clock
    /// restarts at adoption so holding time is not idle time, and
    /// `trades_today` is not incremented for a trade the engine did not
    /// open. The anchor never moves backwards (clock skew).
    pub fn register_adopted_position(&mut self, pos: Position) {
        if self.open_positions.is_empty() {
            let _ = self.apply_streak_decay(pos.opened_at);
        }
        self.streak_decay_anchor_at = Some(match self.streak_decay_anchor_at {
            Some(anchor) => anchor.max(pos.opened_at),
            None => pos.opened_at,
        });
        self.open_positions.insert(pos.symbol.clone(), pos);
    }

    pub fn set_correlation(&mut self, a: Symbol, b: Symbol, corr: f64) {
        let c = corr.clamp(-1.0, 1.0);
        self.correlations.insert((a.clone(), b.clone()), c);
        self.correlations.insert((b, a), c);
    }

    /// Computes total notional exposure of open positions in the same direction that correlate >= threshold.
    pub fn correlated_same_side_exposure(
        &self,
        candidate: &Symbol,
        side: Side,
        mark_prices: &HashMap<Symbol, Decimal>,
        corr_threshold: f64,
    ) -> Decimal {
        let mut total = Decimal::ZERO;
        for (sym, pos) in &self.open_positions {
            if pos.side != side {
                continue;
            }
            let corr = if sym == candidate {
                1.0
            } else {
                *self
                    .correlations
                    .get(&(candidate.clone(), sym.clone()))
                    .unwrap_or(&0.0)
            };
            if corr >= corr_threshold {
                let px = *mark_prices.get(sym).unwrap_or(&pos.entry_price);
                total += pos.notional_remaining(px);
            }
        }
        total
    }

    pub fn max_correlation_with_open(&self, candidate: &Symbol) -> f64 {
        self.open_positions
            .keys()
            .map(|sym| {
                if sym == candidate {
                    1.0
                } else {
                    self.correlations
                        .get(&(candidate.clone(), sym.clone()))
                        .copied()
                        .unwrap_or(0.0)
                        .abs()
                }
            })
            .fold(0.0_f64, f64::max)
    }

    pub fn snapshot(&self, mark_prices: &HashMap<Symbol, Decimal>) -> PortfolioRiskSnapshot {
        let mut total_upnl = Decimal::ZERO;
        let mut total_notional = Decimal::ZERO;
        let mut used_margin = Decimal::ZERO;
        let mut long_exp = Decimal::ZERO;
        let mut short_exp = Decimal::ZERO;

        for (sym, pos) in &self.open_positions {
            let px = *mark_prices.get(sym).unwrap_or(&pos.entry_price);
            let notional = pos.notional_remaining(px);
            total_upnl += pos.unrealized_pnl(px);
            total_notional += notional;
            used_margin += if pos.leverage > Decimal::ZERO {
                notional / pos.leverage
            } else {
                notional
            };
            match pos.side {
                Side::Long => long_exp += notional,
                Side::Short => short_exp += notional,
            }
        }

        let live_equity = (self.equity_usdt + total_upnl).max(Decimal::ZERO);
        let dd_pct = |ref_eq: Decimal| -> Decimal {
            if ref_eq <= Decimal::ZERO || live_equity >= ref_eq {
                Decimal::ZERO
            } else {
                (((ref_eq - live_equity) / ref_eq) * Decimal::new(100, 0)).round_dp(2)
            }
        };
        let exp_pct = if live_equity > Decimal::ZERO {
            ((total_notional / live_equity) * Decimal::new(100, 0)).round_dp(2)
        } else {
            Decimal::ZERO
        };

        let port_vol_pct = self
            .projected_portfolio_volatility(None, mark_prices)
            .unwrap_or(0.0)
            * 100.0;

        PortfolioRiskSnapshot {
            equity_usdt: live_equity.round_dp(4),
            available_margin_usdt: (live_equity - used_margin).max(Decimal::ZERO).round_dp(4),
            peak_equity_usdt: self.peak_equity_usdt.max(live_equity).round_dp(4),
            total_unrealized_pnl: total_upnl.round_dp(4),
            total_notional_exposure_usdt: total_notional.round_dp(4),
            exposure_pct_of_equity: exp_pct,
            open_positions_count: self.open_positions.len(),
            daily_drawdown_pct: dd_pct(self.day_start_equity_usdt),
            weekly_drawdown_pct: dd_pct(self.week_start_equity_usdt),
            total_drawdown_pct: dd_pct(self.peak_equity_usdt),
            consecutive_losses: self.effective_consecutive_losses_at(Utc::now()),
            consecutive_losses_raw: self.consecutive_losses,
            streak_decay_total_steps: self.streak_decay_total_steps,
            trades_today: self.trades_today,
            long_exposure_usdt: long_exp.round_dp(4),
            short_exposure_usdt: short_exp.round_dp(4),
            portfolio_vol_bar_pct: port_vol_pct,
            captured_at: Utc::now(),
        }
    }
}

#[cfg(test)]
mod streak_decay_tests {
    use super::*;
    use chrono::TimeZone;
    use domain::{
        ExitMechanism, LifecycleStage, MarketRegime, ThesisHealth, TpPlan, TradeThesis,
    };

    fn position(symbol: &str, opened_at: DateTime<Utc>) -> Position {
        Position {
            position_id: uuid::Uuid::new_v4(),
            symbol: Symbol::new(symbol),
            side: Side::Long,
            stage: LifecycleStage::PostEntry,
            strategy_id: "test".into(),
            entry_price: Decimal::new(100, 0),
            quantity: Decimal::ONE,
            remaining_quantity: Decimal::ONE,
            leverage: Decimal::new(5, 0),
            hard_sl: Decimal::new(99, 0),
            active_sl: Decimal::new(99, 0),
            tp_plan: TpPlan {
                tp1_price: Decimal::new(102, 0),
                tp1_close_pct: Decimal::new(40, 0),
                tp1_first_passage_prob: 0.5,
                tp2_price: Decimal::new(104, 0),
                tp2_close_pct: Decimal::new(35, 0),
                tp2_first_passage_prob: 0.35,
                tp3_price: Decimal::new(106, 0),
                tp3_close_pct: Decimal::new(25, 0),
                tp3_first_passage_prob: 0.2,
                expected_rr: Decimal::new(2, 0),
            },
            tp1_hit: false,
            tp2_hit: false,
            windfall_harvested: false,
            peak_unrealized_pnl: Decimal::ZERO,
            mfe_r: Decimal::ZERO,
            mae_r: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
            fees_paid: Decimal::ZERO,
            funding_paid: Decimal::ZERO,
            exchange_sl_order_id: None,
            exchange_tp1_order_id: None,
            tp_unprotected: false,
            tp1_exchange_status: None,
            reentry_seq_6h: 1,
            exchange_tp_ceiling_order_id: None,
            thesis: TradeThesis {
                thesis_id: uuid::Uuid::new_v4(),
                strategy_id: "test".into(),
                regime_at_entry: MarketRegime::Trending,
                rationale: "test".into(),
                structural_invalidation_price: Decimal::new(99, 0),
                min_momentum_score: 0.0,
                min_order_flow_alignment: 0.0,
                max_hold_secs: 3600,
                created_at: opened_at,
                current_health: ThesisHealth::Intact,
                invalidation_reasons: Vec::new(),
            },
            opened_at,
            updated_at: opened_at,
            closed_at: None,
        }
    }

    fn closed_trade(
        symbol: &str,
        net_pnl: Decimal,
        opened_at: DateTime<Utc>,
        closed_at: DateTime<Utc>,
    ) -> TradeRecord {
        TradeRecord {
            trade_id: uuid::Uuid::new_v4(),
            position_id: uuid::Uuid::new_v4(),
            symbol: Symbol::new(symbol),
            side: Side::Long,
            strategy_id: "test".into(),
            regime: MarketRegime::Trending,
            entry_price: Decimal::new(100, 0),
            final_exit_price: Decimal::new(99, 0),
            quantity: Decimal::ONE,
            leverage: Decimal::new(5, 0),
            tp_source: "test".into(),
            exit_reason: ExitMechanism::HardStopLoss,
            gross_pnl: net_pnl,
            fees: Decimal::ZERO,
            funding: Decimal::ZERO,
            slippage_cost: Decimal::ZERO,
            net_pnl,
            net_pnl_pct: Decimal::ZERO,
            r_multiple: Decimal::ZERO,
            mfe_r: Decimal::ZERO,
            mae_r: Decimal::ZERO,
            duration_secs: (closed_at - opened_at).num_seconds(),
            partial_summary: String::new(),
            attribution: serde_json::json!({}),
            opened_at,
            closed_at,
        }
    }

    fn restore(book: &PortfolioBook, now: DateTime<Utc>) -> PortfolioBook {
        let json = serde_json::to_string(&book.to_persisted_state()).unwrap();
        let state: PersistedRiskState = serde_json::from_str(&json).unwrap();
        let mut restored = PortfolioBook::new(Decimal::new(5, 0));
        restored.restore_persisted_state(&state, now);
        restored
    }

    fn book(streak: u32, anchor: DateTime<Utc>) -> PortfolioBook {
        let mut b = PortfolioBook::new(Decimal::new(5, 0));
        b.consecutive_losses = streak;
        b.streak_decay_anchor_at = Some(anchor);
        b.last_closed_trade_at = Some(anchor);
        b
    }

    #[test]
    fn decay_one_step_per_24h_flat_floor_zero() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let b = book(3, t0);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(23)), 3);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)), 2);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(48)), 1);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(72)), 0);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::days(30)), 0);
    }

    #[test]
    fn materialize_keeps_audit_and_remainder() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        let ev = b.apply_streak_decay(t0 + chrono::Duration::hours(30)).unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (3, 2, 1));
        assert_eq!(b.consecutive_losses, 2);
        assert_eq!(b.streak_decay_total_steps, 1);
        assert_eq!(b.last_streak_before_decay, Some(3));
        // Anchor advanced by exactly one period: remainder 6h preserved.
        assert_eq!(b.streak_decay_anchor_at, Some(t0 + chrono::Duration::hours(24)));
        assert!(b.apply_streak_decay(t0 + chrono::Duration::hours(47)).is_none());
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(48)), 1);
    }

    #[test]
    fn no_anchor_no_retroactive_credit_and_floor_respected() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = PortfolioBook::new(Decimal::new(5, 0));
        b.consecutive_losses = 3;
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::days(90)), 3);
        b.streak_decay_anchor_at = Some(t0);
        b.set_streak_decay_policy(86_400, 1);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::days(90)), 1);
    }

    #[test]
    fn persisted_roundtrip_and_old_state_compatible() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        let _ = b.apply_streak_decay(t0 + chrono::Duration::hours(24));
        let json = serde_json::to_string(&b.to_persisted_state()).unwrap();
        let restored_state: PersistedRiskState = serde_json::from_str(&json).unwrap();
        let mut restored = PortfolioBook::new(Decimal::new(5, 0));
        restored.restore_persisted_state(&restored_state, t0 + chrono::Duration::hours(24));
        assert_eq!(restored.consecutive_losses, 2);
        assert_eq!(restored.streak_decay_total_steps, 1);
        assert_eq!(restored.last_streak_before_decay, Some(3));
        // Old state JSON without decay fields still parses; anchor=restore.
        let old = r#"{"equity_usdt":"5","peak_equity_usdt":"5","day_start_equity_usdt":"5","week_start_equity_usdt":"5","last_day_ordinal":354,"last_iso_week":51,"consecutive_losses":3,"trades_today":0}"#;
        let old_state: PersistedRiskState = serde_json::from_str(old).unwrap();
        let mut old_book = PortfolioBook::new(Decimal::new(5, 0));
        old_book.restore_persisted_state(&old_state, t0);
        assert_eq!(old_book.effective_consecutive_losses_at(t0 + chrono::Duration::hours(23)), 3);
        assert_eq!(old_book.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)), 2);
    }

    #[test]
    fn boundary_2359_no_decay_2400_one_step() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        let just_before = t0 + chrono::Duration::hours(23) + chrono::Duration::minutes(59);
        assert_eq!(b.effective_consecutive_losses_at(just_before), 3);
        assert_eq!(
            b.effective_consecutive_losses_at(just_before + chrono::Duration::seconds(59)),
            3
        );
        assert!(b.apply_streak_decay(just_before).is_none());
        assert_eq!(b.consecutive_losses, 3);
        assert_eq!(b.streak_decay_total_steps, 0);
        let ev = b.apply_streak_decay(t0 + chrono::Duration::hours(24)).unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (3, 2, 1));
        // Same instant again: no second step from one period.
        assert!(b.apply_streak_decay(t0 + chrono::Duration::hours(24)).is_none());
    }

    #[test]
    fn restart_neither_repeats_nor_loses_decay() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        // Unmaterialized decay survives restart exactly once: raw streak
        // and anchor persist, effective streak recomputes identically.
        let b = book(3, t0);
        let at30 = t0 + chrono::Duration::hours(30);
        assert_eq!(b.effective_consecutive_losses_at(at30), 2);
        let mut restored = restore(&b, at30);
        assert_eq!(restored.consecutive_losses, 3);
        assert_eq!(restored.effective_consecutive_losses_at(at30), 2);
        let ev = restored.apply_streak_decay(at30).unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (3, 2, 1));
        // Materialized decay also survives restart without repeating.
        let mut restored2 = restore(&restored, at30);
        assert_eq!(restored2.consecutive_losses, 2);
        assert_eq!(restored2.streak_decay_total_steps, 1);
        assert!(restored2.apply_streak_decay(at30).is_none());
        assert_eq!(
            restored2.effective_consecutive_losses_at(t0 + chrono::Duration::hours(47)),
            2
        );
        assert_eq!(
            restored2.effective_consecutive_losses_at(t0 + chrono::Duration::hours(48)),
            1
        );
        // Restart before the boundary does not lose the partial period.
        let early = restore(&b, t0 + chrono::Duration::hours(12));
        assert_eq!(
            early.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)),
            2
        );
    }

    #[test]
    fn clock_backwards_never_accelerates_decay() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        // Now before the anchor: no decay, no anchor movement.
        assert_eq!(b.effective_consecutive_losses_at(t0 - chrono::Duration::hours(1)), 3);
        assert_eq!(b.effective_consecutive_losses_at(t0 - chrono::Duration::days(30)), 3);
        assert!(b.apply_streak_decay(t0 - chrono::Duration::days(30)).is_none());
        assert_eq!(b.streak_decay_anchor_at, Some(t0));
        // After one materialized step, a backwards jump neither undoes
        // it nor earns the next step early when time returns.
        let _ = b.apply_streak_decay(t0 + chrono::Duration::hours(24));
        assert_eq!(b.consecutive_losses, 2);
        assert_eq!(b.effective_consecutive_losses_at(t0), 2);
        assert!(b.apply_streak_decay(t0).is_none());
        assert_eq!(
            b.effective_consecutive_losses_at(
                t0 + chrono::Duration::hours(47) + chrono::Duration::minutes(59)
            ),
            2
        );
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(48)), 1);
        // Persisted anchor in the future (clock skew at save time):
        // restore earns nothing until anchor + one full period.
        let skewed = book(3, t0 + chrono::Duration::hours(12));
        let restored = restore(&skewed, t0);
        assert_eq!(restored.effective_consecutive_losses_at(t0), 3);
        assert_eq!(
            restored.effective_consecutive_losses_at(t0 + chrono::Duration::hours(35)),
            3
        );
        assert_eq!(
            restored.effective_consecutive_losses_at(t0 + chrono::Duration::hours(36)),
            2
        );
    }

    #[test]
    fn open_position_stops_decay_and_close_restarts_clock() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        // Opens before any decay is earned; holding time is not idle.
        b.register_open_position(position("SOLUSDT", t0 + chrono::Duration::hours(12)));
        assert_eq!(b.consecutive_losses, 3);
        let later = t0 + chrono::Duration::hours(200);
        assert_eq!(b.effective_consecutive_losses_at(later), 3);
        assert!(b.apply_streak_decay(later).is_none());
        // Losing close: streak increments, clock restarts at close.
        b.record_closed_trade(&closed_trade(
            "SOLUSDT",
            Decimal::new(-1, 0),
            t0 + chrono::Duration::hours(12),
            later,
        ));
        assert_eq!(b.consecutive_losses, 4);
        assert_eq!(b.streak_decay_anchor_at, Some(later));
        assert_eq!(
            b.effective_consecutive_losses_at(
                later + chrono::Duration::hours(23) + chrono::Duration::minutes(59)
            ),
            4
        );
        assert_eq!(b.effective_consecutive_losses_at(later + chrono::Duration::hours(24)), 3);
    }

    #[test]
    fn adopted_position_materializes_earned_decay_then_stops_clock() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        let mut b = book(3, t0);
        // 30h flat before adoption: one step earned and materialized,
        // trades_today untouched (engine did not open this trade).
        b.register_adopted_position(position("SOLUSDT", t0 + chrono::Duration::hours(30)));
        assert_eq!(b.consecutive_losses, 2);
        assert_eq!(b.streak_decay_total_steps, 1);
        assert_eq!(b.trades_today, 0);
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(200)), 2);
        assert!(b.apply_streak_decay(t0 + chrono::Duration::hours(200)).is_none());
    }

    #[test]
    fn new_loss_resets_timer_and_earned_decay_is_not_double_counted() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        // Loss 20h after the anchor: no decay earned yet, streak grows
        // and the 24h timer restarts from this close, not the old anchor.
        let mut b = book(2, t0);
        let close = t0 + chrono::Duration::hours(20);
        b.record_closed_trade(&closed_trade(
            "SOLUSDT",
            Decimal::new(-1, 0),
            t0 + chrono::Duration::hours(19),
            close,
        ));
        assert_eq!(b.consecutive_losses, 3);
        assert_eq!(b.streak_decay_anchor_at, Some(close));
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)), 3);
        assert_eq!(b.effective_consecutive_losses_at(close + chrono::Duration::hours(24)), 2);
        // Position that bypassed register_open_position (direct insert)
        // after 30h flat: earned step materializes at open, so the new
        // loss goes 3 -> (decay) 2 -> 3, never raw 3 -> 4.
        let mut c = book(3, t0);
        let opened = t0 + chrono::Duration::hours(30);
        let pos = position("SOLUSDT", opened);
        c.open_positions.insert(pos.symbol.clone(), pos);
        c.record_closed_trade(&closed_trade(
            "SOLUSDT",
            Decimal::new(-1, 0),
            opened,
            opened + chrono::Duration::hours(1),
        ));
        assert_eq!(c.consecutive_losses, 3);
        assert_eq!(c.streak_decay_total_steps, 1);
        assert_eq!(c.last_streak_before_decay, Some(3));
    }

    #[test]
    fn long_downtime_catchup_is_bounded_and_audited() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        // Bounded by full periods elapsed: 47:59 earns exactly one step.
        let mut b = book(5, t0);
        let ev = b
            .apply_streak_decay(
                t0 + chrono::Duration::hours(47) + chrono::Duration::minutes(59),
            )
            .unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (5, 4, 1));
        // 90 days down: catch-up stops at the floor, never below, and
        // every step is in the audit fields; a second apply is a no-op.
        let mut c = book(5, t0);
        let ev = c.apply_streak_decay(t0 + chrono::Duration::days(90)).unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (5, 0, 5));
        assert_eq!(c.streak_decay_total_steps, 5);
        assert_eq!(c.last_streak_before_decay, Some(5));
        assert_eq!(c.last_streak_decay_at, Some(t0 + chrono::Duration::days(90)));
        assert_eq!(c.streak_decay_anchor_at, Some(t0 + chrono::Duration::days(5)));
        assert!(c.apply_streak_decay(t0 + chrono::Duration::days(90)).is_none());
        assert_eq!(c.effective_consecutive_losses_at(t0 + chrono::Duration::days(365)), 0);
        // Floor bounds catch-up too.
        let mut d = book(5, t0);
        d.set_streak_decay_policy(86_400, 2);
        let ev = d.apply_streak_decay(t0 + chrono::Duration::days(90)).unwrap();
        assert_eq!((ev.before, ev.after, ev.steps), (5, 2, 3));
        assert_eq!(d.streak_decay_total_steps, 3);
    }

    #[test]
    fn legacy_state_migration_never_decays_retroactively_at_deploy() {
        let t0 = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
        // Pre-decay state file: no anchor fields at all. Restore anchors
        // at deploy/restore time, so the streak does not drop instantly
        // no matter how long the engine was off before the upgrade.
        let old = r#"{"equity_usdt":"5","peak_equity_usdt":"5","day_start_equity_usdt":"5","week_start_equity_usdt":"5","last_day_ordinal":354,"last_iso_week":51,"consecutive_losses":3,"trades_today":0}"#;
        let old_state: PersistedRiskState = serde_json::from_str(old).unwrap();
        let mut b = PortfolioBook::new(Decimal::new(5, 0));
        b.restore_persisted_state(&old_state, t0);
        assert_eq!(b.consecutive_losses, 3);
        assert_eq!(b.effective_consecutive_losses_at(t0), 3);
        assert!(b.clone().apply_streak_decay(t0).is_none());
        assert_eq!(
            b.effective_consecutive_losses_at(
                t0 + chrono::Duration::hours(23) + chrono::Duration::minutes(59)
            ),
            3
        );
        assert_eq!(b.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)), 2);
        // Partial state: last close long ago but no decay anchor ever
        // persisted. Unknown idle time still earns no credit.
        let mut partial = book(3, t0 - chrono::Duration::days(30));
        partial.streak_decay_anchor_at = None;
        let restored = restore(&partial, t0);
        assert_eq!(restored.effective_consecutive_losses_at(t0), 3);
        assert_eq!(restored.effective_consecutive_losses_at(t0 + chrono::Duration::hours(24)), 2);
    }
}
