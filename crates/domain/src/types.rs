use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::fmt;
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub struct Symbol(pub String);

impl Symbol {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into().to_uppercase())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn base_asset(&self) -> &str {
        self.0.strip_suffix("USDT").unwrap_or(&self.0)
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Side {
    Long,
    Short,
}

impl Side {
    pub fn entry_order_side(self) -> OrderSide {
        match self {
            Side::Long => OrderSide::Buy,
            Side::Short => OrderSide::Sell,
        }
    }

    pub fn exit_order_side(self) -> OrderSide {
        match self {
            Side::Long => OrderSide::Sell,
            Side::Short => OrderSide::Buy,
        }
    }

    pub fn sign(self) -> Decimal {
        match self {
            Side::Long => Decimal::ONE,
            Side::Short => -Decimal::ONE,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Side::Long => write!(f, "LONG"),
            Side::Short => write!(f, "SHORT"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrderSide {
    Buy,
    Sell,
}

impl fmt::Display for OrderSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrderSide::Buy => write!(f, "BUY"),
            OrderSide::Sell => write!(f, "SELL"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OrderType {
    Market,
    Limit,
    StopMarket,
    TakeProfitMarket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimeInForce {
    Gtc,
    Ioc,
    Fok,
    Gtx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TriggerType {
    MarkPrice,
    ContractPrice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Timeframe {
    M1,
    M5,
    M15,
    H1,
    H4,
    D1,
}

impl Timeframe {
    pub fn as_binance_str(self) -> &'static str {
        match self {
            Timeframe::M1 => "1m",
            Timeframe::M5 => "5m",
            Timeframe::M15 => "15m",
            Timeframe::H1 => "1h",
            Timeframe::H4 => "4h",
            Timeframe::D1 => "1d",
        }
    }

    pub fn secs(self) -> i64 {
        match self {
            Timeframe::M1 => 60,
            Timeframe::M5 => 300,
            Timeframe::M15 => 900,
            Timeframe::H1 => 3600,
            Timeframe::H4 => 14400,
            Timeframe::D1 => 86400,
        }
    }
}

/// Four primary market regimes per PRD Doc 03.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MarketRegime {
    Trending,
    Sideways,
    Volatile,
    Transition,
}

impl fmt::Display for MarketRegime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MarketRegime::Trending => write!(f, "Trending"),
            MarketRegime::Sideways => write!(f, "Sideways"),
            MarketRegime::Volatile => write!(f, "Volatile"),
            MarketRegime::Transition => write!(f, "Transition"),
        }
    }
}

/// Seven automatic operational modes per PRD Doc 05.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OperationalMode {
    Opportunity,
    Selective,
    Defensive,
    CapitalPreservation,
    Emergency,
    Recovery,
    Observation,
}

impl OperationalMode {
    pub fn allows_new_entries(self) -> bool {
        matches!(
            self,
            OperationalMode::Opportunity
                | OperationalMode::Selective
                | OperationalMode::Defensive
        )
    }

    pub fn risk_multiplier(self) -> Decimal {
        match self {
            OperationalMode::Opportunity => Decimal::ONE,
            OperationalMode::Selective => Decimal::new(75, 2),
            OperationalMode::Defensive => Decimal::new(40, 2),
            OperationalMode::CapitalPreservation
            | OperationalMode::Emergency
            | OperationalMode::Recovery
            | OperationalMode::Observation => Decimal::ZERO,
        }
    }
}

/// Eight VPS operational priority levels (P0-P7) per PRD Doc 02.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema)]
pub enum PriorityLevel {
    /// Hard Stop Loss & exchange-side position protection (NEVER paused/throttled).
    P0 = 0,
    /// Active position management & exchange state reconciliation.
    P1 = 1,
    /// Real-time predictive analysis for open positions (exit, reversal, trailing).
    P2 = 2,
    /// Searching new entries on top candidates.
    P3 = 3,
    /// Broad market scanning (~300 pairs).
    P4 = 4,
    /// Periodic strategy evaluation & statistics.
    P5 = 5,
    /// Backtesting & counterfactual simulation.
    P6 = 6,
    /// Parameter optimization & rule-based strategy evolution research.
    P7 = 7,
}

/// Execution mode for the trading daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Paper,
    Shadow,
    Live,
}

/// Multi-scenario probability distribution (must sum to ~1.0) per PRD Doc 03.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct ScenarioDistribution {
    pub bullish_continuation: f64,
    pub sideways_consolidation: f64,
    pub bearish_reversal: f64,
}

impl ScenarioDistribution {
    pub fn normalized(bull: f64, sideways: f64, bear: f64) -> Self {
        let b = bull.max(1e-6);
        let s = sideways.max(1e-6);
        let r = bear.max(1e-6);
        let sum = b + s + r;
        Self {
            bullish_continuation: b / sum,
            sideways_consolidation: s / sum,
            bearish_reversal: r / sum,
        }
    }

    pub fn dominant_probability(&self) -> f64 {
        self.bullish_continuation
            .max(self.sideways_consolidation)
            .max(self.bearish_reversal)
    }

    /// Top-2 scenario dominance ambiguity: `1 - (p_(1) - p_(2))` in `[0, 1]`.
    /// Unlike concave 3-state Shannon entropy (which compresses 76% of live crypto forecasts
    /// into a narrow 0.50-0.60 band), Top-2 margin ambiguity spreads smoothly across [0, 1],
    /// cleanly separating coin-flip noise from high-conviction directional dominance.
    pub fn top2_ambiguity(&self) -> f64 {
        let mut probs = [
            self.bullish_continuation,
            self.sideways_consolidation,
            self.bearish_reversal,
        ];
        probs.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let margin = (probs[0] - probs[1]).max(0.0);
        (1.0 - margin).clamp(0.0, 1.0)
    }

    pub fn shannon_entropy_norm(&self) -> f64 {
        let probs = [
            self.bullish_continuation,
            self.sideways_consolidation,
            self.bearish_reversal,
        ];
        let max_h = (3.0_f64).ln();
        let h: f64 = probs
            .iter()
            .filter(|&&p| p > 0.0)
            .map(|&p| -p * p.ln())
            .sum();
        (h / max_h).clamp(0.0, 1.0)
    }
}

/// Evidence-driven wrapper mandatory for external API responses (PRD Doc 06).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EvidenceEnvelope<T> {
    pub data_source: String,
    pub timestamp_utc: DateTime<Utc>,
    pub calculation_method: String,
    pub uncertainty_score: f64,
    pub confidence_calibration: f64,
    pub is_estimate: bool,
    pub payload: T,
}

impl<T> EvidenceEnvelope<T> {
    pub fn factual(
        data_source: impl Into<String>,
        calculation_method: impl Into<String>,
        uncertainty_score: f64,
        confidence_calibration: f64,
        payload: T,
    ) -> Self {
        Self {
            data_source: data_source.into(),
            timestamp_utc: Utc::now(),
            calculation_method: calculation_method.into(),
            uncertainty_score: uncertainty_score.clamp(0.0, 1.0),
            confidence_calibration: confidence_calibration.clamp(0.0, 1.0),
            is_estimate: false,
            payload,
        }
    }

    pub fn estimate(
        data_source: impl Into<String>,
        calculation_method: impl Into<String>,
        uncertainty_score: f64,
        confidence_calibration: f64,
        payload: T,
    ) -> Self {
        Self {
            data_source: data_source.into(),
            timestamp_utc: Utc::now(),
            calculation_method: calculation_method.into(),
            uncertainty_score: uncertainty_score.clamp(0.0, 1.0),
            confidence_calibration: confidence_calibration.clamp(0.0, 1.0),
            is_estimate: true,
            payload,
        }
    }
}
