use crate::types::{MarketRegime, OrderSide, OrderType, Side, Symbol, TimeInForce, TriggerType};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// 11-stage Intelligent Trade Lifecycle FSM per PRD Doc 04.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleStage {
    PreEntry,
    EntryTiming,
    Execution,
    PostEntry,
    PreTp,
    AtTp,
    PostTp,
    PreSl,
    Exit,
    PostExit,
    PostTrade,
}

/// All 13 Exit Mechanisms defined in PRD Doc 04 Section 5.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExitMechanism {
    StaticR,
    DynamicStatistical,
    PredictiveExit,
    PartialExit,
    AdaptiveTrailing,
    VolatilityExit,
    MomentumExit,
    LiquidityExit,
    RegimeChangeExit,
    TimeBasedExit,
    PortfolioRiskExit,
    EmergencyExit,
    HardStopLoss,
}

impl ExitMechanism {
    pub fn as_report_reason(self) -> &'static str {
        match self {
            ExitMechanism::StaticR => "static_r",
            ExitMechanism::DynamicStatistical => "dynamic_statistical",
            ExitMechanism::PredictiveExit => "predictive_exit",
            ExitMechanism::PartialExit => "tp_partial",
            ExitMechanism::AdaptiveTrailing => "trailing",
            ExitMechanism::VolatilityExit => "volatility_exit",
            ExitMechanism::MomentumExit => "momentum_exit",
            ExitMechanism::LiquidityExit => "liquidity_exit",
            ExitMechanism::RegimeChangeExit => "regime_change_exit",
            ExitMechanism::TimeBasedExit => "time_based_exit",
            ExitMechanism::PortfolioRiskExit => "portfolio_risk_exit",
            ExitMechanism::EmergencyExit => "emergency_exit",
            ExitMechanism::HardStopLoss => "sl",
        }
    }

    pub fn tp_source_label(self) -> &'static str {
        match self {
            ExitMechanism::StaticR => "static-R",
            ExitMechanism::AdaptiveTrailing => "trailing",
            ExitMechanism::DynamicStatistical
            | ExitMechanism::PredictiveExit
            | ExitMechanism::LiquidityExit => "dynamic-statistical",
            _ => "roi",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThesisHealth {
    Intact,
    Weakening,
    Invalidated,
}

/// Structured Trade Thesis with explicit invalidation criteria (PRD Doc 04 Sec 3).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TradeThesis {
    pub thesis_id: Uuid,
    pub strategy_id: String,
    pub regime_at_entry: MarketRegime,
    pub rationale: String,
    pub structural_invalidation_price: Decimal,
    pub min_momentum_score: f64,
    pub min_order_flow_alignment: f64,
    pub max_hold_secs: i64,
    pub created_at: DateTime<Utc>,
    pub current_health: ThesisHealth,
    pub invalidation_reasons: Vec<String>,
}

/// Predictive TP1/TP2/TP3 plan with partial split & first-passage probabilities.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TpPlan {
    pub tp1_price: Decimal,
    pub tp1_close_pct: Decimal, // default 40%
    pub tp1_first_passage_prob: f64,
    pub tp2_price: Decimal,
    pub tp2_close_pct: Decimal, // default 35%
    pub tp2_first_passage_prob: f64,
    pub tp3_price: Decimal,
    pub tp3_close_pct: Decimal, // default 25%
    pub tp3_first_passage_prob: f64,
    pub expected_rr: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderRequest {
    pub client_order_id: String,
    pub idempotency_key: String,
    pub position_id: Option<Uuid>,
    pub symbol: Symbol,
    pub side: OrderSide,
    pub order_type: OrderType,
    pub quantity: Decimal,
    pub price: Option<Decimal>,
    pub stop_price: Option<Decimal>,
    pub reduce_only: bool,
    pub time_in_force: TimeInForce,
    pub trigger_type: TriggerType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
    Expired,
    /// Exchange payload omitted / carried an unrecognised status. NEVER
    /// treat as resting or filled: protection verification must fail.
    Unknown,
}

impl OrderStatus {
    pub fn is_resting(self) -> bool {
        matches!(self, OrderStatus::New | OrderStatus::PartiallyFilled)
    }
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            OrderStatus::Filled
                | OrderStatus::Canceled
                | OrderStatus::Rejected
                | OrderStatus::Expired
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderFill {
    pub client_order_id: String,
    pub exchange_order_id: String,
    pub symbol: Symbol,
    pub side: OrderSide,
    pub requested_qty: Decimal,
    pub filled_qty: Decimal,
    pub avg_price: Decimal,
    pub fee_usdt: Decimal,
    pub status: OrderStatus,
    pub timestamp: DateTime<Utc>,
    /// Exchange-reported order type; `None` = not reported (verification
    /// of conditional protection must fail, not assume).
    #[serde(default)]
    pub order_type: Option<OrderType>,
    /// Exchange-reported reduceOnly flag; `None` = not reported.
    #[serde(default)]
    pub reduce_only: Option<bool>,
    /// Conditional trigger price (STOP/TP), distinct from avg/limit price.
    #[serde(default)]
    pub trigger_price: Option<Decimal>,
    /// Binance Algo-API id for conditional orders, when distinct from
    /// `exchange_order_id`.
    #[serde(default)]
    pub exchange_algo_id: Option<String>,
}

impl Default for OrderFill {
    /// Explicit unknown placeholder for struct-update syntax
    /// (`OrderFill { ..Default::default() }`); status is Unknown so it
    /// can never pass resting/filled checks by accident.
    fn default() -> Self {
        Self {
            client_order_id: String::new(),
            exchange_order_id: String::new(),
            symbol: Symbol(String::new()),
            side: OrderSide::Buy,
            requested_qty: Decimal::ZERO,
            filled_qty: Decimal::ZERO,
            avg_price: Decimal::ZERO,
            fee_usdt: Decimal::ZERO,
            status: OrderStatus::Unknown,
            timestamp: Utc::now(),
            order_type: None,
            reduce_only: None,
            trigger_price: None,
            exchange_algo_id: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Position {
    pub position_id: Uuid,
    pub symbol: Symbol,
    pub side: Side,
    pub stage: LifecycleStage,
    pub strategy_id: String,
    pub entry_price: Decimal,
    pub quantity: Decimal,
    pub remaining_quantity: Decimal,
    pub leverage: Decimal,
    /// Immutable Hard SL baseline (engine is strictly forbidden from widening this!).
    pub hard_sl: Decimal,
    /// Active protective stop (may only tighten toward profit/break-even, never widen past hard_sl).
    pub active_sl: Decimal,
    pub tp_plan: TpPlan,
    pub tp1_hit: bool,
    pub tp2_hit: bool,
    #[serde(default)]
    pub windfall_harvested: bool,
    pub peak_unrealized_pnl: Decimal,
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
    pub realized_pnl: Decimal,
    pub fees_paid: Decimal,
    pub funding_paid: Decimal,
    pub exchange_sl_order_id: Option<String>,
    /// Resting exchange-side `TP1_` reduce-only TAKE_PROFIT_MARKET order client ID (Task A1/A2).
    #[serde(default)]
    pub exchange_tp1_order_id: Option<String>,
    /// True if exchange-side TP1 placement or resting verification failed (alarm visible in API/UI!).
    #[serde(default)]
    pub tp_unprotected: bool,
    /// Honest TP1 execution status: `"resting"`, `"internal_only"`, `"unprotected"`, `"failed"`.
    #[serde(default)]
    pub tp1_exchange_status: Option<String>,
    /// Shadow telemetry (Task B5): 1 = first entry, 2 = 2nd entry on same symbol in 6h, etc. Never blocks!
    #[serde(default)]
    pub reentry_seq_6h: u32,
    #[serde(default)]
    pub exchange_tp_ceiling_order_id: Option<String>,
    pub thesis: TradeThesis,
    pub opened_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
}

impl Position {
    pub fn initial_risk_per_unit(&self) -> Decimal {
        (self.entry_price - self.hard_sl).abs().max(Decimal::new(1, 8))
    }

    pub fn initial_risk_usdt(&self) -> Decimal {
        self.initial_risk_per_unit() * self.quantity
    }

    pub fn unrealized_pnl(&self, mark_price: Decimal) -> Decimal {
        let diff = (mark_price - self.entry_price) * self.side.sign();
        diff * self.remaining_quantity
    }

    pub fn unrealized_r(&self, mark_price: Decimal) -> Decimal {
        let diff = (mark_price - self.entry_price) * self.side.sign();
        diff / self.initial_risk_per_unit()
    }

    pub fn notional_remaining(&self, mark_price: Decimal) -> Decimal {
        self.remaining_quantity * mark_price
    }

    /// Computes exchange-side Windfall Ceiling TP price (max(TP3, entry +/- 4.5R))
    /// to capture ultra-fast (<500ms) parabolic flash wicks directly on Binance Futures.
    pub fn windfall_ceiling_price(&self) -> Decimal {
        let r_45 = self.initial_risk_per_unit() * Decimal::new(45, 1);
        match self.side {
            Side::Long => (self.entry_price + r_45).max(self.tp_plan.tp3_price).round_dp(8),
            Side::Short => (self.entry_price - r_45)
                .min(self.tp_plan.tp3_price)
                .max(Decimal::new(1, 8))
                .round_dp(8),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TradeRecord {
    pub trade_id: Uuid,
    pub position_id: Uuid,
    pub symbol: Symbol,
    pub side: Side,
    pub strategy_id: String,
    pub regime: MarketRegime,
    pub entry_price: Decimal,
    pub final_exit_price: Decimal,
    pub quantity: Decimal,
    pub leverage: Decimal,
    pub tp_source: String,
    pub exit_reason: ExitMechanism,
    pub gross_pnl: Decimal,
    pub fees: Decimal,
    pub funding: Decimal,
    pub slippage_cost: Decimal,
    pub net_pnl: Decimal,
    pub net_pnl_pct: Decimal,
    pub r_multiple: Decimal,
    pub mfe_r: Decimal,
    pub mae_r: Decimal,
    pub duration_secs: i64,
    pub partial_summary: String,
    pub attribution: serde_json::Value,
    pub opened_at: DateTime<Utc>,
    pub closed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ExchangePositionSnapshot {
    pub symbol: Symbol,
    pub side: Option<Side>,
    pub quantity: Decimal,
    pub entry_price: Decimal,
    pub unrealized_pnl: Decimal,
    pub leverage: Decimal,
    pub liquidation_price: Option<Decimal>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct AccountBalance {
    pub total_wallet_balance: Decimal,
    pub available_balance: Decimal,
    pub total_unrealized_pnl: Decimal,
    pub total_margin_balance: Decimal,
    pub timestamp: DateTime<Utc>,
}
