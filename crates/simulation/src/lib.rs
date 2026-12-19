use chrono::{Duration, Utc};
use domain::{Candle, OrderSide, Symbol, Timeframe};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ExecutionCostModel {
    pub maker_fee_bps: Decimal,
    pub taker_fee_bps: Decimal,
    pub base_spread_bps: Decimal,
    pub slippage_bps_per_100k: Decimal,
    pub funding_rate_per_8h: Decimal,
    pub partial_fill_ratio: Decimal, // 1.0 = full fill
}

impl Default for ExecutionCostModel {
    fn default() -> Self {
        Self {
            maker_fee_bps: Decimal::new(20, 1),     // 2.0 bps
            taker_fee_bps: Decimal::new(50, 1),     // 5.0 bps
            base_spread_bps: Decimal::new(20, 1),   // 2.0 bps
            slippage_bps_per_100k: Decimal::new(30, 1),
            funding_rate_per_8h: Decimal::new(1, 4), // 0.01%
            partial_fill_ratio: Decimal::ONE,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulatedFill {
    pub filled_qty: Decimal,
    pub exec_price: Decimal,
    pub fee_usdt: Decimal,
    pub slippage_usdt: Decimal,
}

impl ExecutionCostModel {
    pub fn simulate_fill(
        &self,
        reference_price: Decimal,
        requested_qty: Decimal,
        side: OrderSide,
        is_maker: bool,
    ) -> SimulatedFill {
        let filled_qty = (requested_qty * self.partial_fill_ratio.clamp(Decimal::new(1, 1), Decimal::ONE)).round_dp(4);
        let notional = filled_qty * reference_price;
        let impact_bps = if is_maker {
            Decimal::ZERO
        } else {
            let size_factor = notional / Decimal::new(100_000, 0);
            (self.base_spread_bps / Decimal::TWO) + (size_factor * self.slippage_bps_per_100k)
        };
        let slip_px = reference_price * impact_bps / Decimal::new(10_000, 0);
        let exec_price = match side {
            OrderSide::Buy => (reference_price + slip_px).round_dp(4),
            OrderSide::Sell => (reference_price - slip_px).max(Decimal::new(1, 4)).round_dp(4),
        };
        let fee_bps = if is_maker {
            self.maker_fee_bps
        } else {
            self.taker_fee_bps
        };
        let fee_usdt = (filled_qty * exec_price * fee_bps / Decimal::new(10_000, 0)).round_dp(4);
        let slippage_usdt = (filled_qty * slip_px).round_dp(4);
        SimulatedFill {
            filled_qty,
            exec_price,
            fee_usdt,
            slippage_usdt,
        }
    }
}

/// Deterministic synthetic candle generator for backtesting & crisis scenarios.
pub fn generate_synthetic_candles(
    symbol: &str,
    timeframe: Timeframe,
    count: usize,
    start_price: f64,
    drift_per_bar: f64,
    wave_amp: f64,
) -> Vec<Candle> {
    let sym = Symbol::new(symbol);
    let now = Utc::now();
    let step = timeframe.secs();
    let mut px = start_price.max(1.0);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let open_t = now - Duration::seconds(((count - i) as i64) * step);
        let close_t = open_t + Duration::seconds(step);
        let open = px;
        let cycle = ((i as f64) * 0.25).sin() * wave_amp;
        let close = (open * (1.0 + drift_per_bar + cycle)).max(0.01);
        let high = open.max(close) * (1.0 + wave_amp.abs().max(0.002) * 0.8);
        let low = (open.min(close) * (1.0 - wave_amp.abs().max(0.002) * 0.8)).max(0.01);
        let vol = 1500.0 + ((i % 9) as f64) * 200.0;
        out.push(Candle {
            symbol: sym.clone(),
            timeframe,
            open_time: open_t,
            close_time: close_t,
            open: Decimal::from_f64(open).unwrap_or(Decimal::ONE).round_dp(4),
            high: Decimal::from_f64(high).unwrap_or(Decimal::ONE).round_dp(4),
            low: Decimal::from_f64(low).unwrap_or(Decimal::ONE).round_dp(4),
            close: Decimal::from_f64(close).unwrap_or(Decimal::ONE).round_dp(4),
            volume: Decimal::from_f64(vol).unwrap_or(Decimal::ONE).round_dp(2),
            quote_volume: Decimal::from_f64(vol * close).unwrap_or(Decimal::ONE).round_dp(2),
            trades: 400 + (i as u64 % 150),
            is_closed: true,
        });
        px = close;
    }
    out
}

/// Appends a sudden flash crash candle (-8% single bar) for Crisis Scenario #1.
pub fn inject_flash_crash(candles: &mut Vec<Candle>, drop_pct: f64) {
    if let Some(last) = candles.last().cloned() {
        let mult = Decimal::from_f64((1.0 - drop_pct.abs()).max(0.5)).unwrap_or(Decimal::new(92, 2));
        let close = (last.close * mult).round_dp(4);
        candles.push(Candle {
            symbol: last.symbol.clone(),
            timeframe: last.timeframe,
            open_time: last.close_time,
            close_time: last.close_time + Duration::seconds(last.timeframe.secs()),
            open: last.close,
            high: last.close,
            low: (close * Decimal::new(98, 2)).round_dp(4),
            close,
            volume: last.volume * Decimal::new(8, 0),
            quote_volume: last.quote_volume * Decimal::new(8, 0),
            trades: last.trades * 10,
            is_closed: true,
        });
    }
}

/// Appends an extreme altcoin pump candle (+12% single bar) for Crisis Scenario #2.
pub fn inject_extreme_pump(candles: &mut Vec<Candle>, pump_pct: f64) {
    if let Some(last) = candles.last().cloned() {
        let mult = Decimal::from_f64(1.0 + pump_pct.abs()).unwrap_or(Decimal::new(112, 2));
        let close = (last.close * mult).round_dp(4);
        candles.push(Candle {
            symbol: last.symbol.clone(),
            timeframe: last.timeframe,
            open_time: last.close_time,
            close_time: last.close_time + Duration::seconds(last.timeframe.secs()),
            open: last.close,
            high: (close * Decimal::new(102, 2)).round_dp(4),
            low: last.close,
            close,
            volume: last.volume * Decimal::new(9, 0),
            quote_volume: last.quote_volume * Decimal::new(9, 0),
            trades: last.trades * 12,
            is_closed: true,
        });
    }
}
