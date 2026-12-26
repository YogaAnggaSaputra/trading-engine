use crate::traits::ExchangeAdapter;
use async_trait::async_trait;

fn conditional_triggered(o: &OrderFill, price: Decimal) -> bool {
    let Some(trigger) = o.trigger_price else { return false };
    match (o.order_type, o.side) {
        (Some(OrderType::StopMarket), OrderSide::Sell) => price <= trigger,
        (Some(OrderType::StopMarket), OrderSide::Buy) => price >= trigger,
        (Some(OrderType::TakeProfitMarket), OrderSide::Sell) => price >= trigger,
        (Some(OrderType::TakeProfitMarket), OrderSide::Buy) => price <= trigger,
        _ => false,
    }
}
use chrono::{Duration, Utc};
use domain::{
    AccountBalance, Candle, ContractSpec, DerivativesMetrics, DomainError,
    ExchangePositionSnapshot, OrderBookLevel, OrderBookSnapshot, OrderFill, OrderRequest,
    OrderSide, OrderStatus, OrderType, PriorityLevel, Side, Symbol, Ticker24h, Timeframe,
};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::RwLock;

/// Injectable crisis fault flags for deterministic 15-scenario Crisis Simulation (PRD Doc 07).
#[derive(Debug, Default)]
pub struct FaultInjection {
    pub exchange_unavailable: AtomicBool,
    pub reject_stop_loss: AtomicBool,
    pub disconnect_on_exit: AtomicBool,
    pub partial_fill_ratio_pct: AtomicU64, // 0 or 100 = full fill; e.g. 50 = 50% fill
    pub simulated_latency_ms: AtomicU64,
    pub clock_drift_ms: AtomicI64,
    pub spread_multiplier_bps: AtomicU64,
}

impl FaultInjection {
    pub fn reset(&self) {
        self.exchange_unavailable.store(false, Ordering::Relaxed);
        self.reject_stop_loss.store(false, Ordering::Relaxed);
        self.disconnect_on_exit.store(false, Ordering::Relaxed);
        self.partial_fill_ratio_pct.store(100, Ordering::Relaxed);
        self.simulated_latency_ms.store(15, Ordering::Relaxed);
        self.clock_drift_ms.store(0, Ordering::Relaxed);
        self.spread_multiplier_bps.store(2, Ordering::Relaxed);
    }
}

/// Deterministic Paper & Crisis Simulation Exchange Adapter modeling Binance Futures mechanics.
pub struct PaperExchangeAdapter {
    pub faults: FaultInjection,
    state: RwLock<PaperState>,
    taker_fee_bps: Decimal,
    maker_fee_bps: Decimal,
}

struct PaperState {
    wallet_balance: Decimal,
    prices: HashMap<Symbol, Decimal>,
    specs: HashMap<Symbol, ContractSpec>,
    funding_rates: HashMap<Symbol, Decimal>,
    open_interests: HashMap<Symbol, Decimal>,
    positions: HashMap<Symbol, ExchangePositionSnapshot>,
    open_orders: HashMap<String, OrderFill>,
    seen_client_order_ids: HashSet<String>,
    next_order_id: u64,
    candles: HashMap<Symbol, Vec<Candle>>,
    recent_fills: Vec<OrderFill>,
    funding_income: HashMap<Symbol, Decimal>,
    external_transfers: Decimal,
}

impl PaperExchangeAdapter {
    pub fn new(initial_equity: Decimal, symbols: &[String]) -> Self {
        let mut prices = HashMap::new();
        let mut specs = HashMap::new();
        let mut funding_rates = HashMap::new();
        let mut open_interests = HashMap::new();

        for (i, s) in symbols.iter().enumerate() {
            let sym = Symbol::new(s);
            let base_px = match sym.as_str() {
                "BTCUSDT" => Decimal::new(90_000, 0),
                "ETHUSDT" => Decimal::new(3_200, 0),
                "SOLUSDT" => Decimal::new(180, 0),
                "BNBUSDT" => Decimal::new(620, 0),
                _ => Decimal::new(100 + (i as i64 * 10), 0),
            };
            prices.insert(sym.clone(), base_px);
            specs.insert(sym.clone(), ContractSpec::default_usdt_perp(s));
            funding_rates.insert(sym.clone(), Decimal::new(1, 4)); // 0.01%
            open_interests.insert(sym, Decimal::new(50_000, 0));
        }

        let faults = FaultInjection::default();
        faults.reset();

        Self {
            faults,
            state: RwLock::new(PaperState {
                wallet_balance: initial_equity,
                prices,
                specs,
                funding_rates,
                open_interests,
                positions: HashMap::new(),
                open_orders: HashMap::new(),
                seen_client_order_ids: HashSet::new(),
                next_order_id: 1,
                candles: HashMap::new(),
                recent_fills: Vec::new(),
                funding_income: HashMap::new(),
                external_transfers: Decimal::ZERO,
            }),
            taker_fee_bps: Decimal::new(50, 1),
            maker_fee_bps: Decimal::new(20, 1),
        }
    }

    pub fn set_price(&self, symbol: &Symbol, price: Decimal) {
        let mut st = self.state.write().unwrap();
        st.prices.insert(symbol.clone(), price);
        if let Some(pos) = st.positions.get_mut(symbol) {
            if let Some(side) = pos.side {
                pos.unrealized_pnl = (price - pos.entry_price) * side.sign() * pos.quantity;
                pos.timestamp = Utc::now();
            }
        }
        // Conditional (SL/TP) orders trigger on price, like the exchange.
        let triggered: Vec<String> = st.open_orders.values()
            .filter(|o| &o.symbol == symbol && conditional_triggered(o, price))
            .map(|o| o.client_order_id.clone()).collect();
        for cid in triggered {
            if let Some(mut ord) = st.open_orders.remove(&cid) {
                let mut filled = Decimal::ZERO;
                let mut pnl = Decimal::ZERO;
                if let Some(pos) = st.positions.get_mut(symbol) {
                    filled = ord.requested_qty.min(pos.quantity);
                    if let Some(side) = pos.side {
                        pnl = (price - pos.entry_price) * side.sign() * filled;
                    }
                    pos.quantity -= filled;
                }
                st.wallet_balance = (st.wallet_balance + pnl).max(Decimal::ZERO);
                if st.positions.get(symbol).map(|p| p.quantity <= Decimal::ZERO).unwrap_or(false) {
                    st.positions.remove(symbol);
                }
                ord.filled_qty = filled;
                ord.avg_price = price;
                ord.status = if filled > Decimal::ZERO { OrderStatus::Filled } else { OrderStatus::Expired };
                ord.timestamp = Utc::now();
                st.recent_fills.push(ord);
            }
        }
    }

    pub fn set_contract_spec(&self, spec: ContractSpec) {
        let mut st = self.state.write().unwrap();
        st.specs.insert(spec.symbol.clone(), spec);
    }

    pub fn set_funding_rate(&self, symbol: &Symbol, rate: Decimal) {
        let mut st = self.state.write().unwrap();
        st.funding_rates.insert(symbol.clone(), rate);
    }

    pub fn set_candles(&self, symbol: &Symbol, candles: Vec<Candle>) {
        let mut st = self.state.write().unwrap();
        if let Some(last) = candles.last() {
            st.prices.insert(symbol.clone(), last.close);
        }
        st.candles.insert(symbol.clone(), candles);
    }

    pub fn inject_exchange_position(&self, snap: ExchangePositionSnapshot) {
        let mut st = self.state.write().unwrap();
        st.positions.insert(snap.symbol.clone(), snap);
    }

    /// Simulates an exchange-side fill (e.g. Windfall TP Ceiling or Hard SL) closing a position
    /// on the exchange side so reconciliation tests can verify exact `userTrades` price/fee recovery!
    pub fn simulate_exchange_close_fill(
        &self,
        symbol: &Symbol,
        exit_side: OrderSide,
        qty: Decimal,
        fill_price: Decimal,
        fee_usdt: Decimal,
    ) {
        let mut st = self.state.write().unwrap();
        if let Some(pos) = st.positions.remove(symbol) {
            if let Some(side) = pos.side {
                let pnl = (fill_price - pos.entry_price) * side.sign() * qty;
                st.wallet_balance = (st.wallet_balance + pnl - fee_usdt).max(Decimal::ZERO);
            }
        }
        let id = st.next_order_id;
        st.next_order_id += 1;
        st.recent_fills.push(OrderFill {
            client_order_id: format!("SIM_CLOSE_{id}"),
            exchange_order_id: format!("PAPER-CLOSE-{id}"),
            symbol: symbol.clone(),
            side: exit_side,
            requested_qty: qty,
            filled_qty: qty,
            avg_price: fill_price,
            fee_usdt,
            status: OrderStatus::Filled,
            timestamp: Utc::now(),
            order_type: Some(OrderType::Market),
            reduce_only: Some(true),
            trigger_price: None,
            exchange_algo_id: None,
        });
    }

    pub fn set_funding_income(&self, symbol: &Symbol, net_income: Decimal) {
        let mut st = self.state.write().unwrap();
        st.funding_income.insert(symbol.clone(), net_income);
    }

    pub fn set_external_transfer(&self, transfer_delta: Decimal) {
        let mut st = self.state.write().unwrap();
        st.external_transfers = transfer_delta;
        st.wallet_balance = (st.wallet_balance + transfer_delta).max(Decimal::ZERO);
    }

    fn check_available(&self) -> Result<(), DomainError> {
        if self.faults.exchange_unavailable.load(Ordering::Relaxed) {
            return Err(DomainError::Exchange(
                "503 Service Unavailable (injected exchange outage)".into(),
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl ExchangeAdapter for PaperExchangeAdapter {
    fn exchange_name(&self) -> &'static str {
        "binance_futures_paper"
    }

    fn is_paper(&self) -> bool {
        true
    }

    async fn fetch_server_time_ms(&self) -> Result<i64, DomainError> {
        self.check_available()?;
        Ok(Utc::now().timestamp_millis() + self.faults.clock_drift_ms.load(Ordering::Relaxed))
    }

    async fn fetch_contract_specs(&self) -> Result<Vec<ContractSpec>, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st.specs.values().cloned().collect())
    }

    async fn fetch_24h_tickers(&self) -> Result<Vec<Ticker24h>, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st
            .prices
            .iter()
            .map(|(sym, &px)| {
                let mut ticker = Ticker24h {
                    symbol: sym.clone(),
                    last_price: px,
                    price_change_pct_24h: 1.25,
                    quote_volume_24h: Decimal::new(250_000_000, 0),
                    high_24h: px * Decimal::new(103, 2),
                    low_24h: px * Decimal::new(97, 2),
                    timestamp: Utc::now(),
                };
                // Scripted hourly candles define a consistent 24h ticker.
                if let Some(h1) = st.candles.get(sym).filter(|c| {
                    c.len() > 24 && c.iter().all(|b| b.timeframe == Timeframe::H1)
                }) {
                    let day = &h1[h1.len() - 24..];
                    let base = h1[h1.len() - 25].close;
                    ticker.high_24h = day.iter().map(|c| c.high).max().unwrap_or(px);
                    ticker.low_24h = day.iter().map(|c| c.low).min().unwrap_or(px);
                    ticker.quote_volume_24h = day.iter().map(|c| c.quote_volume).sum();
                    ticker.price_change_pct_24h = ((px / base - Decimal::ONE) * Decimal::from(100))
                        .to_f64()
                        .unwrap_or(0.0);
                }
                ticker
            })
            .collect())
    }

    async fn fetch_candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        if let Some(existing) = st
            .candles
            .get(symbol)
            .filter(|c| c.first().is_none_or(|b| b.timeframe == timeframe))
        {
            let start = existing.len().saturating_sub(limit);
            return Ok(existing[start..].to_vec());
        }
        let base_px = *st.prices.get(symbol).unwrap_or(&Decimal::new(100, 0));
        let now = Utc::now();
        let step_secs = timeframe.secs();
        // Snap synthetic candle timestamps to exact Binance timeframe boundaries (e.g. k * 300s)
        // so repeated refreshes update the latest bar in-place instead of appending 20ms phantom duplicates.
        let anchor_secs = (now.timestamp() / step_secs) * step_secs;
        let anchor = chrono::TimeZone::timestamp_opt(&Utc, anchor_secs, 0)
            .single()
            .unwrap_or(now);
        let mut out = Vec::with_capacity(limit);
        for i in 0..limit {
            let offset = (limit - i) as i64;
            let open_t = anchor - Duration::seconds(offset * step_secs);
            let close_t = open_t + Duration::seconds(step_secs);
            let drift = Decimal::new((i as i64 % 7) - 3, 3);
            let open = base_px * (Decimal::ONE + drift);
            let close = open * Decimal::new(1001, 3);
            out.push(Candle {
                symbol: symbol.clone(),
                timeframe,
                open_time: open_t,
                close_time: close_t,
                open,
                high: close * Decimal::new(1002, 3),
                low: open * Decimal::new(998, 3),
                close,
                volume: Decimal::new(1200, 0),
                quote_volume: Decimal::new(1200, 0) * close,
                trades: 320,
                is_closed: true,
            });
        }
        Ok(out)
    }

    async fn fetch_order_book(
        &self,
        symbol: &Symbol,
        depth: usize,
    ) -> Result<OrderBookSnapshot, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        let mid = *st.prices.get(symbol).unwrap_or(&Decimal::new(100, 0));
        let half_spread_bps = Decimal::from(self.faults.spread_multiplier_bps.load(Ordering::Relaxed).max(1));
        let half_spread = mid * half_spread_bps / Decimal::new(20_000, 0);
        let levels = depth.clamp(5, 50);
        let mut bids = Vec::with_capacity(levels);
        let mut asks = Vec::with_capacity(levels);
        for i in 0..levels {
            let step = mid * Decimal::new((i as i64 + 1) * 2, 4);
            let qty = Decimal::new(50 + (i as i64 * 15), 0);
            bids.push(OrderBookLevel {
                price: (mid - half_spread - step).max(Decimal::new(1, 4)),
                quantity: qty,
            });
            asks.push(OrderBookLevel {
                price: mid + half_spread + step,
                quantity: qty,
            });
        }
        Ok(OrderBookSnapshot {
            symbol: symbol.clone(),
            last_update_id: 1000,
            bids,
            asks,
            timestamp: Utc::now(),
        })
    }

    async fn fetch_derivatives_metrics(
        &self,
        symbol: &Symbol,
    ) -> Result<DerivativesMetrics, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        let px = *st.prices.get(symbol).unwrap_or(&Decimal::new(100, 0));
        let funding = *st.funding_rates.get(symbol).unwrap_or(&Decimal::new(1, 4));
        let oi = *st.open_interests.get(symbol).unwrap_or(&Decimal::new(50_000, 0));
        Ok(DerivativesMetrics {
            symbol: symbol.clone(),
            mark_price: px,
            index_price: px,
            last_price: px,
            open_interest: oi,
            open_interest_delta_pct: 1.5,
            funding_rate: funding,
            next_funding_time: Utc::now() + Duration::hours(4),
            long_short_ratio: 1.05,
            basis_bps: 2.0,
            timestamp: Utc::now(),
        })
    }

    async fn fetch_account_balance(&self) -> Result<AccountBalance, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        let upnl: Decimal = st.positions.values().map(|p| p.unrealized_pnl).sum();
        Ok(AccountBalance {
            total_wallet_balance: st.wallet_balance,
            available_balance: (st.wallet_balance + upnl).max(Decimal::ZERO),
            total_unrealized_pnl: upnl,
            total_margin_balance: st.wallet_balance + upnl,
            timestamp: Utc::now(),
        })
    }

    async fn fetch_open_positions(&self) -> Result<Vec<ExchangePositionSnapshot>, DomainError> {
        // A real request suspends here; keep that interleaving in tests.
        tokio::task::yield_now().await;
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st
            .positions
            .values()
            .filter(|p| p.quantity > Decimal::ZERO)
            .cloned()
            .collect())
    }

    async fn fetch_open_orders(&self, symbol: Option<&Symbol>) -> Result<Vec<OrderFill>, DomainError> {
        // A real request suspends here; keep that interleaving in tests.
        tokio::task::yield_now().await;
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st
            .open_orders
            .values()
            .filter(|o| symbol.map(|s| &o.symbol == s).unwrap_or(true))
            .cloned()
            .collect())
    }

    async fn set_margin_type(&self, _symbol: &Symbol, _margin_type: &str) -> Result<(), DomainError> {
        self.check_available()
    }

    async fn set_leverage(&self, _symbol: &Symbol, _leverage: Decimal) -> Result<(), DomainError> {
        self.check_available()
    }

    async fn place_order(
        &self,
        req: &OrderRequest,
        _priority: PriorityLevel,
    ) -> Result<OrderFill, DomainError> {
        // A real request suspends here; keep that interleaving in tests.
        tokio::task::yield_now().await;
        self.check_available()?;
        if req.reduce_only && self.faults.disconnect_on_exit.load(Ordering::Relaxed) {
            return Err(DomainError::Exchange(
                "Connection reset while submitting exit order (injected disconnect)".into(),
            ));
        }
        if matches!(req.order_type, OrderType::StopMarket)
            && self.faults.reject_stop_loss.load(Ordering::Relaxed)
        {
            return Err(DomainError::StopLossRejected(
                "Binance -2021: Order would immediately trigger (injected)".into(),
            ));
        }

        let mut st = self.state.write().unwrap();
        if st.seen_client_order_ids.contains(&req.client_order_id) {
            return Err(DomainError::DuplicateOrder(format!(
                "Exchange rejected duplicate clientOrderId {}",
                req.client_order_id
            )));
        }
        st.seen_client_order_ids.insert(req.client_order_id.clone());

        let exch_id = st.next_order_id;
        st.next_order_id += 1;

        let market_px = *st
            .prices
            .get(&req.symbol)
            .unwrap_or(&Decimal::new(100, 0));

        // Conditional orders stay open as exchange-side protective orders.
        // Already-crossed trigger = -2021 immediate-trigger rejection.
        if matches!(req.order_type, OrderType::StopMarket | OrderType::TakeProfitMarket) {
            let trigger = req.stop_price.unwrap_or(market_px);
            let probe = OrderFill { order_type: Some(req.order_type), side: req.side,
                trigger_price: Some(trigger), ..Default::default() };
            if conditional_triggered(&probe, market_px) {
                return Err(DomainError::StopLossRejected(
                    "Binance -2021: Order would immediately trigger (paper)".into()));
            }
            let open_order = OrderFill {
                client_order_id: req.client_order_id.clone(),
                exchange_order_id: format!("PAPER-{exch_id}"),
                symbol: req.symbol.clone(),
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_price: Decimal::ZERO,
                fee_usdt: Decimal::ZERO,
                status: OrderStatus::New,
                timestamp: Utc::now(),
                order_type: Some(req.order_type),
                reduce_only: Some(req.reduce_only),
                trigger_price: Some(trigger),
                exchange_algo_id: Some(format!("PAPER-ALGO-{exch_id}")),
            };
            st.open_orders
                .insert(req.client_order_id.clone(), open_order.clone());
            return Ok(open_order);
        }

        let fill_pct = self.faults.partial_fill_ratio_pct.load(Ordering::Relaxed);
        let ratio = if fill_pct == 0 || fill_pct >= 100 {
            Decimal::ONE
        } else {
            Decimal::from(fill_pct) / Decimal::new(100, 0)
        };
        let filled_qty = (req.quantity * ratio).round_dp(4);
        let status = if filled_qty < req.quantity {
            OrderStatus::PartiallyFilled
        } else {
            OrderStatus::Filled
        };

        let fill_px = match req.order_type {
            OrderType::Limit => req.price.unwrap_or(market_px),
            _ => {
                let slip_bps = Decimal::from(self.faults.spread_multiplier_bps.load(Ordering::Relaxed).max(1));
                let slip = market_px * slip_bps / Decimal::new(20_000, 0);
                match req.side {
                    OrderSide::Buy => market_px + slip,
                    OrderSide::Sell => (market_px - slip).max(Decimal::new(1, 4)),
                }
            }
        };

        let fee_bps = if req.order_type == OrderType::Limit {
            self.maker_fee_bps
        } else {
            self.taker_fee_bps
        };
        let fee_usdt = (filled_qty * fill_px) * fee_bps / Decimal::new(10_000, 0);

        // Update synthetic exchange position book
        if req.reduce_only {
            let mut realized = Decimal::ZERO;
            let mut close_entirely = false;
            if let Some(pos) = st.positions.get_mut(&req.symbol) {
                let close_qty = filled_qty.min(pos.quantity);
                if let Some(side) = pos.side {
                    realized = (fill_px - pos.entry_price) * side.sign() * close_qty;
                }
                pos.quantity -= close_qty;
                if pos.quantity <= Decimal::ZERO {
                    close_entirely = true;
                }
            }
            if close_entirely {
                st.positions.remove(&req.symbol);
            }
            st.wallet_balance += realized - fee_usdt;
        } else {
            // One-way netting: same side adds (weighted avg), opposite
            // side reduces/closes, remainder flips.
            let new_side = match req.side {
                OrderSide::Buy => Side::Long,
                OrderSide::Sell => Side::Short,
            };
            match st.positions.get(&req.symbol).cloned() {
                None => {
                    st.positions.insert(req.symbol.clone(), ExchangePositionSnapshot {
                        symbol: req.symbol.clone(), side: Some(new_side),
                        quantity: filled_qty, entry_price: fill_px,
                        unrealized_pnl: Decimal::ZERO, leverage: Decimal::new(3, 0),
                        liquidation_price: None, timestamp: Utc::now(),
                    });
                }
                Some(existing) if existing.side == Some(new_side) => {
                    let total = existing.quantity + filled_qty;
                    let avg = if total > Decimal::ZERO {
                        (existing.entry_price * existing.quantity + fill_px * filled_qty) / total
                    } else { fill_px };
                    st.positions.insert(req.symbol.clone(), ExchangePositionSnapshot {
                        quantity: total, entry_price: avg, ..existing });
                }
                Some(existing) => {
                    if filled_qty < existing.quantity {
                        st.positions.insert(req.symbol.clone(), ExchangePositionSnapshot {
                            quantity: existing.quantity - filled_qty, ..existing });
                    } else if filled_qty > existing.quantity {
                        st.positions.insert(req.symbol.clone(), ExchangePositionSnapshot {
                            symbol: req.symbol.clone(), side: Some(new_side),
                            quantity: filled_qty - existing.quantity, entry_price: fill_px,
                            unrealized_pnl: Decimal::ZERO, leverage: Decimal::new(3, 0),
                            liquidation_price: None, timestamp: Utc::now(),
                        });
                    } else {
                        st.positions.remove(&req.symbol);
                    }
                }
            }
            st.wallet_balance -= fee_usdt;
        }

        let fill = OrderFill {
            client_order_id: req.client_order_id.clone(),
            exchange_order_id: format!("PAPER-{exch_id}"),
            symbol: req.symbol.clone(),
            side: req.side,
            requested_qty: req.quantity,
            filled_qty,
            avg_price: fill_px,
            fee_usdt,
            status,
            timestamp: Utc::now(),
            order_type: Some(req.order_type),
            reduce_only: Some(req.reduce_only),
            trigger_price: req.stop_price,
            exchange_algo_id: None,
        };
        st.recent_fills.push(fill.clone());
        Ok(fill)
    }

    async fn cancel_order(
        &self,
        _symbol: &Symbol,
        client_order_id: &str,
        _priority: PriorityLevel,
    ) -> Result<(), DomainError> {
        self.check_available()?;
        let mut st = self.state.write().unwrap();
        st.open_orders.remove(client_order_id);
        Ok(())
    }

    async fn cancel_all_orders(
        &self,
        symbol: &Symbol,
        _priority: PriorityLevel,
    ) -> Result<(), DomainError> {
        self.check_available()?;
        let mut st = self.state.write().unwrap();
        st.open_orders.retain(|_, o| &o.symbol != symbol);
        Ok(())
    }

    fn last_latency_ms(&self) -> u64 {
        self.faults.simulated_latency_ms.load(Ordering::Relaxed)
    }

    async fn fetch_recent_symbol_fills(
        &self,
        symbol: &Symbol,
        since_ms: i64,
    ) -> Result<Vec<OrderFill>, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st
            .recent_fills
            .iter()
            .filter(|f| &f.symbol == symbol && f.timestamp.timestamp_millis() >= since_ms)
            .cloned()
            .collect())
    }

    /// The pair's current rate, settled every 8 hours.
    async fn fetch_funding_history(
        &self,
        symbol: &Symbol,
        since_ms: i64,
    ) -> Result<Vec<(i64, Decimal)>, DomainError> {
        self.check_available()?;
        const EVERY_MS: i64 = 8 * 3_600_000;
        let rate = *self.state.read().unwrap().funding_rates.get(symbol).unwrap_or(&Decimal::new(1, 4));
        let first = since_ms.div_euclid(EVERY_MS) + 1;
        Ok((first..=Utc::now().timestamp_millis() / EVERY_MS).map(|k| (k * EVERY_MS, rate)).collect())
    }

    async fn fetch_funding_income(
        &self,
        symbol: &Symbol,
        _since_ms: i64,
    ) -> Result<Decimal, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st
            .funding_income
            .get(symbol)
            .copied()
            .unwrap_or(Decimal::ZERO))
    }

    async fn fetch_recent_transfers(&self, _since_ms: i64) -> Result<Decimal, DomainError> {
        self.check_available()?;
        let st = self.state.read().unwrap();
        Ok(st.external_transfers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{TimeInForce, TriggerType};
    fn req(cid: &str, side: OrderSide, ty: OrderType, qty: i64, stop: Option<i64>, ro: bool) -> OrderRequest {
        OrderRequest { client_order_id: cid.into(), idempotency_key: cid.into(), position_id: None,
            symbol: Symbol::new("BTCUSDT"), side, order_type: ty, quantity: Decimal::new(qty,0),
            price: None, stop_price: stop.map(|v| Decimal::new(v,0)), reduce_only: ro,
            time_in_force: TimeInForce::Gtc, trigger_type: TriggerType::MarkPrice }
    }
    #[tokio::test] async fn conditional_sl_triggers_on_price() {
        let paper = PaperExchangeAdapter::new(Decimal::new(10000,0), &["BTCUSDT".into()]);
        paper.place_order(&req("ENT_1", OrderSide::Buy, OrderType::Market, 1, None, false), PriorityLevel::P1).await.unwrap();
        paper.place_order(&req("HSL_1", OrderSide::Sell, OrderType::StopMarket, 1, Some(80000), true), PriorityLevel::P0).await.unwrap();
        assert_eq!(paper.fetch_open_orders(None).await.unwrap().len(), 1);
        paper.set_price(&Symbol::new("BTCUSDT"), Decimal::new(79000,0));
        assert!(paper.fetch_open_positions().await.unwrap().is_empty());
        assert!(paper.fetch_open_orders(None).await.unwrap().is_empty());
    }
    #[tokio::test] async fn crossed_stop_rejected_2021() {
        let paper = PaperExchangeAdapter::new(Decimal::new(10000,0), &["BTCUSDT".into()]);
        let r = paper.place_order(&req("HSL_2", OrderSide::Sell, OrderType::StopMarket, 1, Some(95000), true), PriorityLevel::P0).await;
        assert!(matches!(r, Err(DomainError::StopLossRejected(_))));
    }
    #[tokio::test] async fn netting_and_reduce_only_partial() {
        let paper = PaperExchangeAdapter::new(Decimal::new(10000,0), &["BTCUSDT".into()]);
        paper.place_order(&req("ENT_2", OrderSide::Buy, OrderType::Market, 2, None, false), PriorityLevel::P1).await.unwrap();
        paper.place_order(&req("ENT_3", OrderSide::Buy, OrderType::Market, 1, None, false), PriorityLevel::P1).await.unwrap();
        let pos = paper.fetch_open_positions().await.unwrap();
        assert_eq!(pos[0].quantity, Decimal::new(3,0));
        paper.faults.partial_fill_ratio_pct.store(50, Ordering::Relaxed);
        let f = paper.place_order(&req("EXT_1", OrderSide::Sell, OrderType::Market, 2, None, true), PriorityLevel::P0).await.unwrap();
        assert_eq!(f.filled_qty, Decimal::ONE);
        assert_eq!(paper.fetch_open_positions().await.unwrap()[0].quantity, Decimal::new(2,0));
    }
}
