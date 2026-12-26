use chrono::{DateTime, Utc};
use domain::{
    Candle, ContractSpec, DerivativesMetrics, DomainError, LiquidationEvent, OrderBookDelta,
    OrderBookLevel, OrderBookSnapshot, Symbol, TickTrade, Timeframe,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Strictly bounded in-memory ring buffer (replaces Redis, guarantees zero unbounded memory growth).
#[derive(Debug, Clone)]
pub struct RingBuffer<T> {
    capacity: usize,
    buf: VecDeque<T>,
}

impl<T> RingBuffer<T> {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            buf: VecDeque::with_capacity(cap),
        }
    }

    pub fn push(&mut self, item: T) {
        if self.buf.len() == self.capacity {
            self.buf.pop_front();
        }
        self.buf.push_back(item);
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn latest(&self) -> Option<&T> {
        self.buf.back()
    }

    pub fn latest_mut(&mut self) -> Option<&mut T> {
        self.buf.back_mut()
    }

    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, T> {
        self.buf.iter()
    }

    pub fn iter_mut(&mut self) -> std::collections::vec_deque::IterMut<'_, T> {
        self.buf.iter_mut()
    }

    pub fn as_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.buf.iter().cloned().collect()
    }
}

/// Sequence-checked local L2 order book with automatic desync detection (Edge Case #10).
#[derive(Debug, Clone)]
pub struct LocalOrderBook {
    pub symbol: Symbol,
    pub last_update_id: u64,
    pub synced: bool,
    pub bids: BTreeMap<Decimal, Decimal>,
    pub asks: BTreeMap<Decimal, Decimal>,
    pub updated_at: DateTime<Utc>,
}

impl LocalOrderBook {
    pub fn from_snapshot(snap: &OrderBookSnapshot) -> Self {
        let mut bids = BTreeMap::new();
        let mut asks = BTreeMap::new();
        for b in &snap.bids {
            if b.quantity > Decimal::ZERO {
                bids.insert(b.price, b.quantity);
            }
        }
        for a in &snap.asks {
            if a.quantity > Decimal::ZERO {
                asks.insert(a.price, a.quantity);
            }
        }
        Self {
            symbol: snap.symbol.clone(),
            last_update_id: snap.last_update_id,
            synced: true,
            bids,
            asks,
            updated_at: snap.timestamp,
        }
    }

    /// Applies a Binance Futures depthUpdate delta, enforcing strict `pu == last_update_id` continuity.
    pub fn apply_delta(&mut self, delta: &OrderBookDelta) -> Result<(), DomainError> {
        if !self.synced {
            return Err(DomainError::StaleData(format!(
                "Order book {} is desynced and awaiting snapshot rebuild",
                self.symbol
            )));
        }
        if delta.final_update_id <= self.last_update_id {
            return Ok(());
        }
        // Binance Futures rule: prev_final_update_id (`pu`) must equal our last_update_id
        if delta.prev_final_update_id != self.last_update_id
            && !(delta.first_update_id <= self.last_update_id + 1
                && delta.final_update_id > self.last_update_id)
        {
            self.synced = false;
            return Err(DomainError::StaleData(format!(
                "Order book desync on {}: expected pu={}, got pu={} (U={}, u={})",
                self.symbol,
                self.last_update_id,
                delta.prev_final_update_id,
                delta.first_update_id,
                delta.final_update_id
            )));
        }

        for lvl in &delta.bids {
            if lvl.quantity <= Decimal::ZERO {
                self.bids.remove(&lvl.price);
            } else {
                self.bids.insert(lvl.price, lvl.quantity);
            }
        }
        for lvl in &delta.asks {
            if lvl.quantity <= Decimal::ZERO {
                self.asks.remove(&lvl.price);
            } else {
                self.asks.insert(lvl.price, lvl.quantity);
            }
        }
        // Keep bounded top 100 levels per side for VPS RAM control
        while self.bids.len() > 100 {
            if let Some(lowest) = self.bids.keys().next().cloned() {
                self.bids.remove(&lowest);
            }
        }
        while self.asks.len() > 100 {
            if let Some(highest) = self.asks.keys().next_back().cloned() {
                self.asks.remove(&highest);
            }
        }
        self.last_update_id = delta.final_update_id;
        self.updated_at = delta.timestamp;
        Ok(())
    }

    pub fn to_snapshot(&self, depth: usize) -> OrderBookSnapshot {
        let bids: Vec<OrderBookLevel> = self
            .bids
            .iter()
            .rev()
            .take(depth)
            .map(|(&price, &quantity)| OrderBookLevel { price, quantity })
            .collect();
        let asks: Vec<OrderBookLevel> = self
            .asks
            .iter()
            .take(depth)
            .map(|(&price, &quantity)| OrderBookLevel { price, quantity })
            .collect();
        OrderBookSnapshot {
            symbol: self.symbol.clone(),
            last_update_id: self.last_update_id,
            bids,
            asks,
            timestamp: self.updated_at,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SymbolMarketState {
    pub symbol: Symbol,
    pub spec: Option<ContractSpec>,
    pub candles_by_tf: HashMap<Timeframe, RingBuffer<Candle>>,
    pub trades: RingBuffer<TickTrade>,
    pub liquidations: RingBuffer<LiquidationEvent>,
    pub derivatives: RingBuffer<DerivativesMetrics>,
    pub order_book: Option<LocalOrderBook>,
    pub last_update_utc: DateTime<Utc>,
    pub quarantined: bool,
    pub quarantine_reason: Option<String>,
}

impl SymbolMarketState {
    pub fn new(symbol: Symbol, candle_cap: usize, trade_cap: usize, snap_cap: usize) -> Self {
        let mut candles_by_tf = HashMap::new();
        for tf in [
            Timeframe::M1,
            Timeframe::M5,
            Timeframe::M15,
            Timeframe::H1,
            Timeframe::H4,
        ] {
            candles_by_tf.insert(tf, RingBuffer::new(candle_cap));
        }
        Self {
            symbol,
            spec: None,
            candles_by_tf,
            trades: RingBuffer::new(trade_cap),
            liquidations: RingBuffer::new(snap_cap),
            derivatives: RingBuffer::new(snap_cap),
            order_book: None,
            // Brand-new empty shells (e.g. created by `update_contract_spec` during `exchangeInfo` sync)
            // contain zero candles/orderbook and MUST NEVER pretend to be fresh until live data arrives!
            last_update_utc: DateTime::<Utc>::UNIX_EPOCH,
            quarantined: false,
            quarantine_reason: None,
        }
    }

    /// Returns the freshest valid price across ALL market-data sources comparing timestamps
    /// (`derivatives.mark_price`, `order_book.mid`, `M1.close`, `M5.close`) — NEVER blind fixed priority!
    /// Open/in-progress candles whose `close_time` is in the future relative to `now` are clamped to
    /// `open_time.min(now)` so a future bar-end timestamp NEVER beats a live WS mark or order book mid.
    pub fn latest_price_with_meta(&self) -> Option<(Decimal, &'static str, DateTime<Utc>)> {
        self.latest_price_with_meta_at(Utc::now())
    }

    pub fn latest_price_with_meta_at(&self, now: DateTime<Utc>) -> Option<(Decimal, &'static str, DateTime<Utc>)> {
        let mut best: Option<(Decimal, &'static str, DateTime<Utc>, u8)> = None;
        let mut consider = |px: Decimal, src: &'static str, ts: DateTime<Utc>, prio: u8| {
            if px <= Decimal::ZERO || ts <= DateTime::<Utc>::UNIX_EPOCH {
                return;
            }
            let effective_ts = ts.min(now);
            let better = match best {
                None => true,
                Some((_, _, bts, bprio)) => effective_ts > bts || (effective_ts == bts && prio > bprio),
            };
            if better {
                best = Some((px, src, effective_ts, prio));
            }
        };
        if let Some(d) = self.derivatives.latest() {
            consider(d.mark_price, "derivatives_mark", d.timestamp, 4);
        }
        if let Some(book) = &self.order_book {
            if let Some(mid) = book.to_snapshot(1).mid_price() {
                consider(mid, "order_book_mid", book.updated_at, 3);
            }
        }
        if let Some(c1) = self.candles_by_tf.get(&Timeframe::M1).and_then(|b| b.latest()) {
            let ts = if c1.close_time > now {
                c1.open_time.min(now)
            } else {
                c1.close_time
            };
            consider(c1.close, "candle_1m", ts, 2);
        }
        if let Some(c5) = self.candles_by_tf.get(&Timeframe::M5).and_then(|b| b.latest()) {
            let ts = if c5.close_time > now {
                c5.open_time.min(now)
            } else {
                c5.close_time
            };
            consider(c5.close, "candle_5m", ts, 1);
        }
        best.map(|(px, src, ts, _)| (px, src, ts))
    }

    pub fn latest_price(&self) -> Option<Decimal> {
        self.latest_price_with_meta().map(|(px, _, _)| px)
    }

    /// Age (ms) of the latest derivatives mark price update, or `None` if absent/epoch.
    pub fn mark_price_age_ms(&self, now: DateTime<Utc>) -> Option<i64> {
        let d = self.derivatives.latest()?;
        if d.mark_price <= Decimal::ZERO || d.timestamp <= DateTime::<Utc>::UNIX_EPOCH {
            return None;
        }
        Some((now - d.timestamp).num_milliseconds().max(0))
    }

    /// Returns the most favorable candle extreme (highest high for Long, lowest low for Short)
    /// across M1 & M5 candles that OPENED at or after `opened_at` for honest MFE sanity checking (Task A4).
    /// Filtering by `open_time >= opened_at` avoids attributing pre-entry wicks inside the entry bar to MFE.
    pub fn best_candle_extreme_since(&self, side: domain::Side, opened_at: DateTime<Utc>) -> Option<Decimal> {
        let mut best: Option<Decimal> = None;
        for tf in [Timeframe::M1, Timeframe::M5] {
            if let Some(buf) = self.candles_by_tf.get(&tf) {
                for c in buf.iter() {
                    if c.open_time < opened_at {
                        continue;
                    }
                    let ext = match side {
                        domain::Side::Long => c.high,
                        domain::Side::Short => c.low,
                    };
                    if ext <= Decimal::ZERO {
                        continue;
                    }
                    best = Some(match (best, side) {
                        (None, _) => ext,
                        (Some(cur), domain::Side::Long) => cur.max(ext),
                        (Some(cur), domain::Side::Short) => cur.min(ext),
                    });
                }
            }
        }
        best
    }
}

/// Central bounded in-memory market data cache with Anti-Stale Data & Quarantine protection.
pub struct MarketDataStore {
    candle_cap: usize,
    trade_cap: usize,
    snap_cap: usize,
    max_stale_age_ms: i64,
    max_clock_drift_ms: i64,
    clock_drift_ms: i64,
    symbols: HashMap<Symbol, SymbolMarketState>,
}

impl MarketDataStore {
    pub fn new(
        candle_cap: usize,
        trade_cap: usize,
        snap_cap: usize,
        max_stale_age_ms: i64,
        max_clock_drift_ms: i64,
    ) -> Self {
        Self {
            candle_cap,
            trade_cap,
            snap_cap,
            max_stale_age_ms,
            max_clock_drift_ms,
            clock_drift_ms: 0,
            symbols: HashMap::new(),
        }
    }

    pub fn entry_mut(&mut self, symbol: &Symbol) -> &mut SymbolMarketState {
        let c = self.candle_cap;
        let t = self.trade_cap;
        let s = self.snap_cap;
        self.symbols
            .entry(symbol.clone())
            .or_insert_with(|| SymbolMarketState::new(symbol.clone(), c, t, s))
    }

    pub fn get(&self, symbol: &Symbol) -> Option<&SymbolMarketState> {
        self.symbols.get(symbol)
    }

    pub fn all_symbols(&self) -> Vec<Symbol> {
        self.symbols.keys().cloned().collect()
    }

    pub fn update_clock_drift_ms(&mut self, drift_ms: i64) {
        self.clock_drift_ms = drift_ms;
    }

    pub fn clock_drift_ms(&self) -> i64 {
        self.clock_drift_ms
    }

    pub fn is_clock_healthy(&self) -> bool {
        self.clock_drift_ms.abs() <= self.max_clock_drift_ms
    }

    pub fn update_contract_spec(&mut self, spec: ContractSpec) -> Option<String> {
        let sym = spec.symbol.clone();
        let state = self.entry_mut(&sym);
        let change_note = if let Some(prev) = &state.spec {
            if prev.tick_size != spec.tick_size
                || prev.lot_size != spec.lot_size
                || prev.status != spec.status
            {
                Some(format!(
                    "Contract spec changed for {}: tick {}->{}, lot {}->{}, status {:?}->{:?}",
                    sym, prev.tick_size, spec.tick_size, prev.lot_size, spec.lot_size, prev.status, spec.status
                ))
            } else {
                None
            }
        } else {
            None
        };
        state.spec = Some(spec);
        change_note
    }

    pub fn push_candle(&mut self, candle: Candle) -> Result<(), DomainError> {
        // Basic data integrity validation (Anti-Corrupt Data)
        if candle.open <= Decimal::ZERO
            || candle.high < candle.low
            || candle.close <= Decimal::ZERO
        {
            self.quarantine(&candle.symbol, "Corrupt OHLCV candle values detected");
            return Err(DomainError::StaleData(format!(
                "Corrupt candle quarantined for {}",
                candle.symbol
            )));
        }
        let candle_cap = self.candle_cap;
        let state = self.entry_mut(&candle.symbol);
        let buf = state
            .candles_by_tf
            .entry(candle.timeframe)
            .or_insert_with(|| RingBuffer::new(candle_cap));
        // Strict monotonic `open_time` deduplication:
        // - If `open_time` matches the latest bar -> update in-place (handles 250ms WS forming ticks)
        // - If `open_time < last.open_time` -> update matching historical bar in-place if present,
        //   and NEVER append older candles out-of-order after newer ones (critical for incremental REST refreshes!)
        let clamped_ts = candle.close_time.min(Utc::now());
        if let Some(last) = buf.latest_mut() {
            if last.open_time == candle.open_time {
                *last = candle.clone();
                state.last_update_utc = clamped_ts;
                return Ok(());
            }
            if candle.open_time < last.open_time {
                for existing in buf.iter_mut().rev().take(16) {
                    if existing.open_time == candle.open_time {
                        *existing = candle.clone();
                        break;
                    }
                }
                return Ok(());
            }
        }
        buf.push(candle.clone());
        state.last_update_utc = clamped_ts;
        Ok(())
    }

    /// Merge a fetched candle history into the buffer: fills gaps and
    /// prepends older bars, which `push_candle` drops once any newer bar
    /// (e.g. the first WS frame) is present. Fetched bars win on conflict.
    pub fn merge_candles(&mut self, candles: &[Candle]) -> Result<(), DomainError> {
        let Some(first) = candles.first() else {
            return Ok(());
        };
        let (symbol, timeframe) = (first.symbol.clone(), first.timeframe);
        let mut merged: std::collections::BTreeMap<_, Candle> = self
            .get(&symbol)
            .and_then(|s| s.candles_by_tf.get(&timeframe))
            .map(|b| b.as_vec())
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.open_time, c))
            .collect();
        merged.extend(candles.iter().map(|c| (c.open_time, c.clone())));
        let previous_update = self.get(&symbol).map(|s| s.last_update_utc);
        self.entry_mut(&symbol).candles_by_tf.remove(&timeframe);
        let mut result = Ok(());
        for candle in merged.into_values() {
            if let Err(e) = self.push_candle(candle) {
                result = Err(e);
            }
        }
        // Replaying old bars must not make fresher data look stale.
        if let Some(prev) = previous_update {
            let state = self.entry_mut(&symbol);
            state.last_update_utc = state.last_update_utc.max(prev);
        }
        result
    }

    pub fn push_trade(&mut self, trade: TickTrade) {
        let state = self.entry_mut(&trade.symbol);
        state.last_update_utc = trade.timestamp;
        state.trades.push(trade);
    }

    pub fn push_derivatives(&mut self, metrics: DerivativesMetrics) {
        let state = self.entry_mut(&metrics.symbol);
        state.last_update_utc = metrics.timestamp;
        state.derivatives.push(metrics);
    }

    pub fn push_liquidation(&mut self, liq: LiquidationEvent) {
        let state = self.entry_mut(&liq.symbol);
        state.liquidations.push(liq);
    }

    pub fn set_order_book_snapshot(&mut self, snap: OrderBookSnapshot) {
        let state = self.entry_mut(&snap.symbol);
        state.last_update_utc = snap.timestamp;
        state.order_book = Some(LocalOrderBook::from_snapshot(&snap));
        if state.quarantined {
            let reason = state.quarantine_reason.as_deref().unwrap_or("");
            if reason.contains("desync") || reason.contains("WS disconnected") {
                state.quarantined = false;
                state.quarantine_reason = None;
            }
        }
    }

    pub fn apply_order_book_delta(&mut self, delta: &OrderBookDelta) -> Result<(), DomainError> {
        let sym = delta.symbol.clone();
        let state = self.entry_mut(&sym);
        match &mut state.order_book {
            Some(book) => {
                if let Err(e) = book.apply_delta(delta) {
                    state.quarantined = true;
                    state.quarantine_reason = Some(e.to_string());
                    return Err(e);
                }
                state.last_update_utc = delta.timestamp;
                Ok(())
            }
            None => Err(DomainError::StaleData(format!(
                "No order book snapshot initialized for {}",
                sym
            ))),
        }
    }

    pub fn quarantine(&mut self, symbol: &Symbol, reason: impl Into<String>) {
        let state = self.entry_mut(symbol);
        state.quarantined = true;
        state.quarantine_reason = Some(reason.into());
    }

    pub fn clear_quarantine(&mut self, symbol: &Symbol) {
        if let Some(state) = self.symbols.get_mut(symbol) {
            state.quarantined = false;
            state.quarantine_reason = None;
        }
    }

    pub fn is_quarantined(&self, symbol: &Symbol) -> bool {
        self.symbols
            .get(symbol)
            .map(|s| s.quarantined)
            .unwrap_or(false)
    }

    /// Marks every cached symbol stale immediately (used on WebSocket disconnect so the existing
    /// stale-data guard strictly blocks ALL new entries until fresh live data or recovery arrives).
    /// Preserves candle ring buffers so historical indicators resume seamlessly upon reconnect.
    pub fn mark_all_stale(&mut self) -> usize {
        let mut count = 0usize;
        for state in self.symbols.values_mut() {
            if state.last_update_utc > DateTime::<Utc>::UNIX_EPOCH {
                state.last_update_utc = DateTime::<Utc>::UNIX_EPOCH;
                if let Some(book) = &mut state.order_book {
                    book.synced = false;
                }
                count += 1;
            }
        }
        count
    }

    /// Returns the age in milliseconds of the latest live update for `symbol`, or `None` if uninitialized/marked stale.
    pub fn data_age_ms(&self, symbol: &Symbol, now: DateTime<Utc>) -> Option<i64> {
        let state = self.symbols.get(symbol)?;
        if state.last_update_utc <= DateTime::<Utc>::UNIX_EPOCH {
            return None;
        }
        Some((now - state.last_update_utc).num_milliseconds().max(0))
    }

    /// Configured maximum allowed data age in milliseconds before a symbol is considered stale.
    pub fn max_stale_age_ms(&self) -> i64 {
        self.max_stale_age_ms
    }

    /// Anti-Stale Data check required before any trading decision or entry (PRD Doc 05).
    pub fn validate_freshness(&self, symbol: &Symbol, now: DateTime<Utc>) -> Result<(), DomainError> {
        if !self.is_clock_healthy() {
            return Err(DomainError::StaleData(format!(
                "Clock drift {}ms exceeds limit {}ms",
                self.clock_drift_ms, self.max_clock_drift_ms
            )));
        }
        let state = self
            .symbols
            .get(symbol)
            .ok_or_else(|| DomainError::StaleData(format!("No market state for {symbol}")))?;
        if state.quarantined {
            return Err(DomainError::StaleData(format!(
                "Symbol {} is quarantined: {}",
                symbol,
                state.quarantine_reason.as_deref().unwrap_or("unknown")
            )));
        }
        let age_ms = (now - state.last_update_utc).num_milliseconds();
        if age_ms > self.max_stale_age_ms {
            return Err(DomainError::StaleData(format!(
                "Stale data for {}: age {}ms > max {}ms",
                symbol, age_ms, self.max_stale_age_ms
            )));
        }
        if let Some(book) = &state.order_book {
            if !book.synced {
                return Err(DomainError::StaleData(format!(
                    "Order book desynced for {}",
                    symbol
                )));
            }
        }
        Ok(())
    }
}
