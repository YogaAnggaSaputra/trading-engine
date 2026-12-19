use crate::traits::ExchangeAdapter;
use async_trait::async_trait;
use chrono::{Duration, Utc};
use domain::{
    AccountBalance, Candle, ContractSpec, DerivativesMetrics, DomainError,
    ExchangePositionSnapshot, OrderBookLevel, OrderBookSnapshot, OrderFill, OrderRequest,
    OrderSide, OrderStatus, OrderType, PriorityLevel, Side, Symbol, Ticker24h, Timeframe,
};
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
            .map(|(sym, &px)| Ticker24h {
                symbol: sym.clone(),
                last_price: px,
                price_change_pct_24h: 1.25,
                quote_volume_24h: Decimal::new(250_000_000, 0),
                high_24h: px * Decimal::new(103, 2),
                low_24h: px * Decimal::new(97, 2),
                timestamp: Utc::now(),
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
        if let Some(existing) = st.candles.get(symbol) {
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

        // Conditional orders stay open as exchange-side protective orders
        if matches!(req.order_type, OrderType::StopMarket | OrderType::TakeProfitMarket) {
            let open_order = OrderFill {
                client_order_id: req.client_order_id.clone(),
                exchange_order_id: format!("PAPER-{exch_id}"),
                symbol: req.symbol.clone(),
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_price: req.stop_price.unwrap_or(market_px),
                fee_usdt: Decimal::ZERO,
                status: OrderStatus::New,
                timestamp: Utc::now(),
            };
            st.open_orders
                .insert(req.client_order_id.clone(), open_order.clone());
            return Ok(open_order);
        }

        let fill_pct = self.faults.partial_fill_ratio_pct.load(Ordering::Relaxed);
        let ratio = if fill_pct == 0 || fill_pct >= 100 || req.reduce_only {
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
            let new_side = match req.side {
                OrderSide::Buy => Side::Long,
                OrderSide::Sell => Side::Short,
            };
            st.positions.insert(
                req.symbol.clone(),
                ExchangePositionSnapshot {
                    symbol: req.symbol.clone(),
                    side: Some(new_side),
                    quantity: filled_qty,
                    entry_price: fill_px,
                    unrealized_pnl: Decimal::ZERO,
                    leverage: Decimal::new(3, 0),
                    liquidation_price: None,
                    timestamp: Utc::now(),
                },
            );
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
