//! Shared plain types, adapted to the host repo: `Side` is
//! `domain::Side` (no parallel side enum), and [`Bar`] is the lightweight
//! f64 candle the pure maths runs on, converted from `domain::Candle`.

pub use domain::Side;
use rust_decimal::prelude::ToPrimitive;

/// +1.0 for Long, -1.0 for Short. All directional maths in this crate is
/// written once against this sign so LONG/SHORT stay symmetric by
/// construction (One-Way account: one winning side per symbol).
pub fn side_sign(side: Side) -> f64 {
    match side {
        Side::Long => 1.0,
        Side::Short => -1.0,
    }
}

pub fn side_as_str(side: Side) -> &'static str {
    match side {
        Side::Long => "long",
        Side::Short => "short",
    }
}

pub fn opposite(side: Side) -> Side {
    match side {
        Side::Long => Side::Short,
        Side::Short => Side::Long,
    }
}

/// One **closed** candle in f64 form. `quote_volume` is in quote currency
/// (USDT). `taker_buy_quote` is optional because not every feed path
/// carries it; code that uses it must treat `None` as "unknown", never 0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    pub ts_ms: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub quote_volume: f64,
    pub taker_buy_quote: Option<f64>,
}

impl Bar {
    pub fn is_sane(&self) -> bool {
        self.open.is_finite()
            && self.high.is_finite()
            && self.low.is_finite()
            && self.close.is_finite()
            && self.quote_volume.is_finite()
            && self.close > 0.0
            && self.high >= self.low
            && self.quote_volume >= 0.0
    }
}

impl From<&domain::Candle> for Bar {
    fn from(c: &domain::Candle) -> Self {
        let f = |d: rust_decimal::Decimal| d.to_f64().unwrap_or(0.0);
        let quote_volume = {
            let qv = f(c.quote_volume);
            if qv > 0.0 {
                qv
            } else {
                f(c.volume) * f(c.close)
            }
        };
        Self {
            ts_ms: c.close_time.timestamp_millis(),
            open: f(c.open),
            high: f(c.high),
            low: f(c.low),
            close: f(c.close),
            quote_volume,
            taker_buy_quote: None,
        }
    }
}

/// Convert closed host candles to bars, dropping a forming final bar.
pub fn bars_from_candles(candles: &[domain::Candle]) -> Vec<Bar> {
    let closed = match candles.last() {
        Some(last) if !last.is_closed => &candles[..candles.len() - 1],
        _ => candles,
    };
    closed.iter().map(Bar::from).collect()
}

/// Clamp to [0, 1]; NaN maps to 0.0 so a bad feature can only lower a
/// score, never poison a ranking with NaN ordering.
pub fn clamp01(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else {
        x.clamp(0.0, 1.0)
    }
}

/// Saturating ramp: 0 at `lo`, 1 at `hi`, linear between.
pub fn ramp(x: f64, lo: f64, hi: f64) -> f64 {
    if !x.is_finite() || hi <= lo {
        return 0.0;
    }
    clamp01((x - lo) / (hi - lo))
}
