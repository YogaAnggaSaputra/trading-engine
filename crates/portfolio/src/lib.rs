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
    pub consecutive_losses: u32,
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
    pub open_positions: HashMap<Symbol, Position>,
    pub correlations: HashMap<(Symbol, Symbol), f64>,
    pub shrinkage_cov: Option<ShrinkageCovarianceMatrix>,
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
            consecutive_losses: self.consecutive_losses,
            trades_today: self.trades_today,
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
        self.rollover_periods(now);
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
        self.open_positions.remove(&trade.symbol);
    }

    pub fn register_open_position(&mut self, pos: Position) {
        self.rollover_periods(pos.opened_at);
        self.trades_today = self.trades_today.saturating_add(1);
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
            consecutive_losses: self.consecutive_losses,
            trades_today: self.trades_today,
            long_exposure_usdt: long_exp.round_dp(4),
            short_exposure_usdt: short_exp.round_dp(4),
            portfolio_vol_bar_pct: port_vol_pct,
            captured_at: Utc::now(),
        }
    }
}
