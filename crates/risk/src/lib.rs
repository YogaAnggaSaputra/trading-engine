use capital_management::{
    compute_position_sizing_with_kelly, resolve_capital_profile, KellyVolContext, SizingPlan,
};
use domain::{ContractSpec, DomainError, OperationalMode, RiskHardLimits, Side, Symbol};
use portfolio::{PortfolioBook, PortfolioRiskSnapshot};
use profit_protection::assert_monotonic_stop;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RiskApproval {
    pub approved: bool,
    pub mode: OperationalMode,
    pub sizing: Option<SizingPlan>,
    pub rejection_reason: Option<String>,
}

/// Independent Mandatory Risk Gateway (PRD Doc 01 Sec 6 & Doc 05).
/// Hard invariants enforced unconditionally:
/// 1. Engine CANNOT raise `limits` above immutable startup bounds.
/// 2. Engine CANNOT bypass Emergency Kill Switch.
/// 3. Hard Stop Loss can NEVER be widened.
/// 4. 7-Mode Operational FSM transitions automatically under stress/drawdown/losing streaks.
pub struct RiskGateway {
    limits: RiskHardLimits,
    mode: OperationalMode,
    kill_switch_active: bool,
    emergency_reason: Option<String>,
}

impl RiskGateway {
    pub fn new(limits: RiskHardLimits) -> Self {
        let kill = limits.kill_switch_enabled;
        Self {
            limits,
            mode: if kill {
                OperationalMode::Emergency
            } else {
                OperationalMode::Opportunity
            },
            kill_switch_active: kill,
            emergency_reason: if kill {
                Some("Kill switch enabled in configuration".into())
            } else {
                None
            },
        }
    }

    pub fn limits(&self) -> &RiskHardLimits {
        &self.limits
    }

    pub fn mode(&self) -> OperationalMode {
        self.mode
    }

    pub fn is_kill_switch_active(&self) -> bool {
        self.kill_switch_active
    }

    pub fn emergency_reason(&self) -> Option<&str> {
        self.emergency_reason.as_deref()
    }

    /// Triggers Emergency Kill Switch (can be activated automatically on crisis;
    /// CANNOT be bypassed or reset by Muse/external API!).
    pub fn trigger_emergency(&mut self, reason: impl Into<String>) {
        self.kill_switch_active = true;
        self.mode = OperationalMode::Emergency;
        self.emergency_reason = Some(reason.into());
    }

    /// Only operator CLI with local privileges may reset kill switch after recovery verification.
    pub fn operator_reset_to_recovery(&mut self) {
        self.kill_switch_active = false;
        self.emergency_reason = None;
        self.mode = OperationalMode::Recovery;
    }

    /// Attempts to tighten limits (allowed) while strictly forbidding raising hard caps!
    pub fn tighten_max_risk_per_trade(&mut self, new_pct: Decimal) -> Result<(), DomainError> {
        if new_pct > self.limits.max_risk_per_trade_pct {
            return Err(DomainError::RiskViolation(format!(
                "AUTONOMY BOUNDARY VIOLATION: Engine is forbidden from raising max_risk_per_trade_pct ({} > {})",
                new_pct, self.limits.max_risk_per_trade_pct
            )));
        }
        if new_pct <= Decimal::ZERO {
            return Err(DomainError::RiskViolation("risk pct must be positive".into()));
        }
        self.limits.max_risk_per_trade_pct = new_pct;
        Ok(())
    }

    /// Evaluates the 7-Mode Operational FSM based on portfolio drawdown, losing streaks,
    /// market shock, and system health (PRD Doc 05 Sec 2).
    pub fn evaluate_operational_mode(
        &mut self,
        snap: &PortfolioRiskSnapshot,
        market_shock: bool,
        system_healthy: bool,
        reconciled: bool,
    ) -> OperationalMode {
        if self.kill_switch_active {
            self.mode = OperationalMode::Emergency;
            return self.mode;
        }
        if market_shock {
            self.mode = OperationalMode::Emergency;
            self.emergency_reason = Some("Market shock / flash crash detected".into());
            return self.mode;
        }
        if !system_healthy || !reconciled {
            self.mode = OperationalMode::Recovery;
            return self.mode;
        }
        if snap.daily_drawdown_pct >= self.limits.max_daily_drawdown_pct
            || snap.weekly_drawdown_pct >= self.limits.max_weekly_drawdown_pct
            || snap.total_drawdown_pct >= self.limits.max_total_drawdown_pct
            || snap.consecutive_losses >= self.limits.losing_streak_preservation_threshold
        {
            self.mode = OperationalMode::CapitalPreservation;
            return self.mode;
        }
        if snap.consecutive_losses >= self.limits.losing_streak_defensive_threshold
            || snap.daily_drawdown_pct >= self.limits.max_daily_drawdown_pct * Decimal::new(65, 2)
        {
            self.mode = OperationalMode::Defensive;
            return self.mode;
        }
        if snap.daily_drawdown_pct >= self.limits.max_daily_drawdown_pct * Decimal::new(35, 2)
            || snap.consecutive_losses >= 2
        {
            self.mode = OperationalMode::Selective;
            return self.mode;
        }
        self.mode = OperationalMode::Opportunity;
        self.mode
    }

    pub fn is_portfolio_circuit_breaker_tripped(&self, snap: &PortfolioRiskSnapshot) -> bool {
        self.kill_switch_active
            || snap.total_drawdown_pct >= self.limits.max_total_drawdown_pct
            || snap.daily_drawdown_pct >= self.limits.max_daily_drawdown_pct * Decimal::new(12, 1)
    }

    /// Enforces Hard SL immutability invariant (PRD Doc 01 Sec 4 & Doc 07 Sec 1).
    pub fn validate_sl_modification(
        &self,
        side: Side,
        hard_sl: Decimal,
        current_active_sl: Decimal,
        proposed_sl: Decimal,
    ) -> Result<Decimal, DomainError> {
        assert_monotonic_stop(side, hard_sl, current_active_sl, proposed_sl)
    }

    /// Mandatory pre-trade Risk Gateway evaluation (cannot be bypassed by any strategy).
    #[allow(clippy::too_many_arguments)]
    pub fn approve_entry(
        &self,
        symbol: &Symbol,
        side: Side,
        entry_price: Decimal,
        hard_sl: Decimal,
        atr_pct: f64,
        spec: &ContractSpec,
        book: &PortfolioBook,
        mark_prices: &HashMap<Symbol, Decimal>,
    ) -> RiskApproval {
        self.approve_entry_with_kelly(
            symbol,
            side,
            entry_price,
            hard_sl,
            atr_pct,
            spec,
            book,
            mark_prices,
            None,
        )
    }

    /// Extended pre-trade Risk Gateway evaluation incorporating Quarter-Kelly + Continuous Volatility Targeting
    /// AND Ledoit-Wolf EWMA Shrinkage Covariance portfolio volatility check (`sqrt(w^T Sigma w)`).
    #[allow(clippy::too_many_arguments)]
    pub fn approve_entry_with_kelly(
        &self,
        symbol: &Symbol,
        side: Side,
        entry_price: Decimal,
        hard_sl: Decimal,
        atr_pct: f64,
        spec: &ContractSpec,
        book: &PortfolioBook,
        mark_prices: &HashMap<Symbol, Decimal>,
        kelly_ctx: Option<KellyVolContext>,
    ) -> RiskApproval {
        let reject = |msg: String| RiskApproval {
            approved: false,
            mode: self.mode,
            sizing: None,
            rejection_reason: Some(msg),
        };

        if self.kill_switch_active || !self.mode.allows_new_entries() {
            return reject(format!(
                "Blocked by Risk Gateway: mode={:?}, kill_switch={}",
                self.mode, self.kill_switch_active
            ));
        }

        let snap = book.snapshot(mark_prices);
        let cap_profile = resolve_capital_profile(snap.equity_usdt, &self.limits);

        // 1. Drawdown checks
        if snap.daily_drawdown_pct >= self.limits.max_daily_drawdown_pct {
            return reject(format!(
                "Daily drawdown limit reached ({:.2}% >= {:.2}%)",
                snap.daily_drawdown_pct, self.limits.max_daily_drawdown_pct
            ));
        }
        if snap.weekly_drawdown_pct >= self.limits.max_weekly_drawdown_pct {
            return reject(format!(
                "Weekly drawdown limit reached ({:.2}% >= {:.2}%)",
                snap.weekly_drawdown_pct, self.limits.max_weekly_drawdown_pct
            ));
        }
        if snap.total_drawdown_pct >= self.limits.max_total_drawdown_pct {
            return reject(format!(
                "Total drawdown limit reached ({:.2}% >= {:.2}%)",
                snap.total_drawdown_pct, self.limits.max_total_drawdown_pct
            ));
        }

        // 2. Anti-Overtrading & Tier-Adaptive Max Concurrent Positions
        if snap.trades_today >= self.limits.max_trades_per_day {
            return reject(format!(
                "Anti-Overtrading limit: {} trades today >= max {}",
                snap.trades_today, self.limits.max_trades_per_day
            ));
        }
        if snap.open_positions_count >= cap_profile.effective_max_open_positions {
            return reject(format!(
                "Max open positions reached for {:?} tier ({}/{})",
                cap_profile.tier,
                snap.open_positions_count,
                cap_profile.effective_max_open_positions
            ));
        }
        if book.open_positions.contains_key(symbol) {
            return reject(format!("Position already open on {symbol}"));
        }

        // 3. Validate SL side orientation
        let sl_valid_dir = match side {
            Side::Long => hard_sl < entry_price,
            Side::Short => hard_sl > entry_price,
        };
        if !sl_valid_dir {
            return reject(format!(
                "Invalid Hard SL {hard_sl} for {side} entry at {entry_price}"
            ));
        }

        // 4. Compute Dynamic Position Sizing (with Quarter-Kelly + Continuous Vol Targeting) & Adaptive Leverage
        let sizing = match compute_position_sizing_with_kelly(
            snap.equity_usdt,
            snap.available_margin_usdt,
            entry_price,
            hard_sl,
            atr_pct,
            self.mode,
            snap.consecutive_losses,
            &self.limits,
            spec,
            kelly_ctx,
        ) {
            Ok(s) => s,
            Err(e) => return reject(e.to_string()),
        };

        // 5. Tier-Adaptive Total Portfolio Exposure cap (bounded by Hard Limits)
        let projected_exposure = snap.total_notional_exposure_usdt + sizing.notional_usdt;
        let max_exposure = snap.equity_usdt
            * cap_profile.effective_max_portfolio_exposure_pct
            / Decimal::new(100, 0);
        if projected_exposure > max_exposure {
            return reject(format!(
                "Projected portfolio exposure {} exceeds {:?} tier limit {}",
                projected_exposure.round_dp(2),
                cap_profile.tier,
                max_exposure.round_dp(2)
            ));
        }

        // 6. Anti-Correlation Risk cap: blocks stacking correlated same-side exposure across
        //    multiple open positions (standalone single-position exposure is already governed by Step 5).
        let existing_corr = book.correlated_same_side_exposure(
            symbol,
            side,
            mark_prices,
            self.limits.correlation_threshold,
        );
        if existing_corr > Decimal::ZERO {
            let projected_corr = existing_corr + sizing.notional_usdt;
            let max_corr =
                snap.equity_usdt * self.limits.max_correlated_exposure_pct / Decimal::new(100, 0);
            if projected_corr > max_corr {
                return reject(format!(
                    "Anti-Correlation cap breached: correlated {} exposure {} > max {}",
                    side,
                    projected_corr.round_dp(2),
                    max_corr.round_dp(2)
                ));
            }
        }

        // 7. Ledoit-Wolf EWMA Shrinkage Covariance Portfolio Volatility Cap (sigma_p = sqrt(w^T Sigma w))
        if let Some(proj_vol) =
            book.projected_portfolio_volatility(Some((symbol, side, sizing.notional_usdt)), mark_prices)
        {
            if proj_vol > 0.035 {
                return reject(format!(
                    "Shrinkage covariance portfolio volatility {:.2}%/bar exceeds safe ceiling 3.50%/bar",
                    proj_vol * 100.0
                ));
            }
        }

        RiskApproval {
            approved: true,
            mode: self.mode,
            sizing: Some(sizing),
            rejection_reason: None,
        }
    }
}
