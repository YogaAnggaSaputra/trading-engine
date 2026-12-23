//! Explicit no-trade reasons.
//!
//! Every rejection in this crate returns one of these instead of a bare
//! `None`/`false`, so the funnel can always answer "why did nothing trade?"
//! (liveness requirement: continuous scan + explicit no-trade reason).
//! `as_str()` values are stable snake_case for logs/metrics; do not rename
//! without a log-schema migration.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoTradeReason {
    // --- data / tradability (hard vetoes) ---
    StaleData,
    NotTradable,
    InsufficientHistory,
    // --- execution feasibility vs the small-equity cap (hard vetoes) ---
    SpreadTooWide,
    InsufficientLiquidity,
    SlippageTooHigh,
    QuoteVolumeTooLow,
    MinNotionalAboveCap,
    RiskSizeBelowMinNotional,
    LeverageCapBinding,
    // --- momentum state ---
    NoMomentum,
    Chop,
    ExhaustedNoChase,
    // --- entry structure ---
    NoTrigger,
    ChaseTooFar,
    DuplicateSignal,
    SignalExpired,
    SetupCooldown,
    Invalidated,
    PullbackTooDeep,
    BoxTooWide,
    // --- economics (cost counted exactly once, inside net target) ---
    NetTargetNonPositive,
    RrTooLow,
    SlTooWide,
    // --- selection / risk (owned by Alfi's layer; listed so the funnel
    //     taxonomy is complete in one place) ---
    NotSelectedRanking,
    RiskBudgetFull,
    DailyLossLimit,
    MaxDrawdown,
    ProtectionUnavailable,
}

impl NoTradeReason {
    pub fn as_str(&self) -> &'static str {
        use NoTradeReason::*;
        match self {
            StaleData => "stale_data",
            NotTradable => "not_tradable",
            InsufficientHistory => "insufficient_history",
            SpreadTooWide => "spread_too_wide",
            InsufficientLiquidity => "insufficient_liquidity",
            SlippageTooHigh => "slippage_too_high",
            QuoteVolumeTooLow => "quote_volume_too_low",
            MinNotionalAboveCap => "min_notional_above_cap",
            RiskSizeBelowMinNotional => "risk_size_below_min_notional",
            LeverageCapBinding => "leverage_cap_binding",
            NoMomentum => "no_momentum",
            Chop => "chop",
            ExhaustedNoChase => "exhausted_no_chase",
            NoTrigger => "no_trigger",
            ChaseTooFar => "chase_too_far",
            DuplicateSignal => "duplicate_signal",
            SignalExpired => "signal_expired",
            SetupCooldown => "setup_cooldown",
            Invalidated => "invalidated",
            PullbackTooDeep => "pullback_too_deep",
            BoxTooWide => "box_too_wide",
            NetTargetNonPositive => "net_target_non_positive",
            RrTooLow => "rr_too_low",
            SlTooWide => "sl_too_wide",
            NotSelectedRanking => "not_selected_ranking",
            RiskBudgetFull => "risk_budget_full",
            DailyLossLimit => "daily_loss_limit",
            MaxDrawdown => "max_drawdown",
            ProtectionUnavailable => "protection_unavailable",
        }
    }

    /// All variants, for log-schema tests and funnel dashboards.
    pub const ALL: &'static [NoTradeReason] = &[
        NoTradeReason::StaleData,
        NoTradeReason::NotTradable,
        NoTradeReason::InsufficientHistory,
        NoTradeReason::SpreadTooWide,
        NoTradeReason::InsufficientLiquidity,
        NoTradeReason::SlippageTooHigh,
        NoTradeReason::QuoteVolumeTooLow,
        NoTradeReason::MinNotionalAboveCap,
        NoTradeReason::RiskSizeBelowMinNotional,
        NoTradeReason::LeverageCapBinding,
        NoTradeReason::NoMomentum,
        NoTradeReason::Chop,
        NoTradeReason::ExhaustedNoChase,
        NoTradeReason::NoTrigger,
        NoTradeReason::ChaseTooFar,
        NoTradeReason::DuplicateSignal,
        NoTradeReason::SignalExpired,
        NoTradeReason::SetupCooldown,
        NoTradeReason::Invalidated,
        NoTradeReason::PullbackTooDeep,
        NoTradeReason::BoxTooWide,
        NoTradeReason::NetTargetNonPositive,
        NoTradeReason::RrTooLow,
        NoTradeReason::SlTooWide,
        NoTradeReason::NotSelectedRanking,
        NoTradeReason::RiskBudgetFull,
        NoTradeReason::DailyLossLimit,
        NoTradeReason::MaxDrawdown,
        NoTradeReason::ProtectionUnavailable,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn reason_strings_are_unique_snake_case() {
        let mut seen = HashSet::new();
        for r in NoTradeReason::ALL {
            let s = r.as_str();
            assert!(seen.insert(s), "duplicate reason string {s}");
            assert!(
                s.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "not snake_case: {s}"
            );
        }
        assert_eq!(seen.len(), NoTradeReason::ALL.len());
    }
}
