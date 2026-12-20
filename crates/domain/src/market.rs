use crate::types::{OrderSide, Symbol, Timeframe};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContractStatus {
    Trading,
    PendingDelisting,
    Maintenance,
    Settling,
    Halted,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ContractSpec {
    pub symbol: Symbol,
    pub tick_size: Decimal,
    pub lot_size: Decimal,
    /// Minimum order quantity from Binance `LOT_SIZE` / `MARKET_LOT_SIZE` (`minQty`).
    #[serde(default)]
    pub min_qty: Decimal,
    /// Optional separate step size for `MARKET` orders (`MARKET_LOT_SIZE.stepSize`).
    #[serde(default)]
    pub market_lot_size: Option<Decimal>,
    pub min_notional: Decimal,
    pub max_leverage: Decimal,
    pub maintenance_margin_rate: Decimal,
    pub status: ContractStatus,
    #[serde(default)]
    pub requires_tradfi_agreement: bool,
    pub updated_at: DateTime<Utc>,
}

impl ContractSpec {
    pub fn default_usdt_perp(symbol: &str) -> Self {
        Self {
            symbol: Symbol::new(symbol),
            tick_size: Decimal::new(1, 2),
            lot_size: Decimal::new(1, 3),
            min_qty: Decimal::ZERO,
            market_lot_size: None,
            min_notional: Decimal::new(5, 0),
            max_leverage: Decimal::new(20, 0),
            maintenance_margin_rate: Decimal::new(5, 3), // 0.5%
            status: ContractStatus::Trading,
            requires_tradfi_agreement: false,
            updated_at: Utc::now(),
        }
    }

    /// Rounds price down to valid exchange tick size and normalizes trailing zeros
    /// (prevents Binance `-1111 Precision is over the maximum defined for this asset`).
    pub fn round_price(&self, price: Decimal) -> Decimal {
        let tick = self.tick_size.normalize();
        if tick <= Decimal::ZERO {
            return price.normalize();
        }
        ((price / tick).floor() * tick).normalize()
    }

    /// Rounds quantity down to valid exchange lot size (step size) and normalizes trailing zeros.
    pub fn round_quantity(&self, qty: Decimal) -> Decimal {
        let lot = self.lot_size.normalize();
        if lot <= Decimal::ZERO {
            return qty.normalize();
        }
        ((qty / lot).floor() * lot).normalize()
    }

    /// Rounds quantity down to valid exchange `MARKET_LOT_SIZE` (falling back to `LOT_SIZE`).
    pub fn round_market_quantity(&self, qty: Decimal) -> Decimal {
        let lot = self.market_lot_size.unwrap_or(self.lot_size).normalize();
        if lot <= Decimal::ZERO {
            return qty.normalize();
        }
        ((qty / lot).floor() * lot).normalize()
    }

    pub fn is_valid_order(&self, price: Decimal, qty: Decimal) -> bool {
        self.status == ContractStatus::Trading
            && qty > Decimal::ZERO
            && qty >= self.min_qty
            && price > Decimal::ZERO
            && (price * qty) >= self.min_notional
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Candle {
    pub symbol: Symbol,
    pub timeframe: Timeframe,
    pub open_time: DateTime<Utc>,
    pub close_time: DateTime<Utc>,
    pub open: Decimal,
    pub high: Decimal,
    pub low: Decimal,
    pub close: Decimal,
    pub volume: Decimal,
    pub quote_volume: Decimal,
    pub trades: u64,
    pub is_closed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TickTrade {
    pub symbol: Symbol,
    pub trade_id: u64,
    pub price: Decimal,
    pub quantity: Decimal,
    pub buyer_is_maker: bool,
    pub timestamp: DateTime<Utc>,
}

impl TickTrade {
    pub fn aggressor_side(&self) -> OrderSide {
        if self.buyer_is_maker {
            OrderSide::Sell
        } else {
            OrderSide::Buy
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
pub struct OrderBookLevel {
    pub price: Decimal,
    pub quantity: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OrderBookSnapshot {
    pub symbol: Symbol,
    pub last_update_id: u64,
    pub bids: Vec<OrderBookLevel>,
    pub asks: Vec<OrderBookLevel>,
    pub timestamp: DateTime<Utc>,
}

impl OrderBookSnapshot {
    pub fn best_bid(&self) -> Option<OrderBookLevel> {
        self.bids.first().copied()
    }

    pub fn best_ask(&self) -> Option<OrderBookLevel> {
        self.asks.first().copied()
    }

    pub fn mid_price(&self) -> Option<Decimal> {
        let bid = self.best_bid()?.price;
        let ask = self.best_ask()?.price;
        Some((bid + ask) / Decimal::TWO)
    }

    pub fn spread_bps(&self) -> Option<Decimal> {
        let bid = self.best_bid()?.price;
        let ask = self.best_ask()?.price;
        let mid = (bid + ask) / Decimal::TWO;
        if mid <= Decimal::ZERO {
            return None;
        }
        Some(((ask - bid) / mid) * Decimal::new(10_000, 0))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBookDelta {
    pub symbol: Symbol,
    pub first_update_id: u64,
    pub final_update_id: u64,
    pub prev_final_update_id: u64,
    pub bids: Vec<OrderBookLevel>,
    pub asks: Vec<OrderBookLevel>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DerivativesMetrics {
    pub symbol: Symbol,
    pub mark_price: Decimal,
    pub index_price: Decimal,
    pub last_price: Decimal,
    pub open_interest: Decimal,
    pub open_interest_delta_pct: f64,
    pub funding_rate: Decimal,
    pub next_funding_time: DateTime<Utc>,
    pub long_short_ratio: f64,
    pub basis_bps: f64,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LiquidationEvent {
    pub symbol: Symbol,
    pub side: OrderSide,
    pub price: Decimal,
    pub quantity: Decimal,
    pub notional_usdt: Decimal,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Ticker24h {
    pub symbol: Symbol,
    pub last_price: Decimal,
    pub price_change_pct_24h: f64,
    pub quote_volume_24h: Decimal,
    pub high_24h: Decimal,
    pub low_24h: Decimal,
    pub timestamp: DateTime<Utc>,
}
