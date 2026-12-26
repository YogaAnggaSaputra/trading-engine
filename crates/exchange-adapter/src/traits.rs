use async_trait::async_trait;
use domain::{
    AccountBalance, Candle, ContractSpec, DerivativesMetrics, DomainError,
    ExchangePositionSnapshot, OrderBookSnapshot, OrderFill, OrderRequest, PriorityLevel, Symbol,
    TickTrade, Ticker24h, Timeframe,
};
use rust_decimal::Decimal;

/// Exchange abstraction targeting Binance USDT-M Futures (and deterministic Paper/Crisis simulator).
#[async_trait]
pub trait ExchangeAdapter: Send + Sync {
    fn exchange_name(&self) -> &'static str;

    /// True for the deterministic paper simulator. Its contract
    /// specs are authoritative for the mock universe even though
    /// there are only a handful; a live adapter returning <100 specs
    /// is treated as a fallback/partial fetch instead.
    fn is_paper(&self) -> bool {
        false
    }

    /// Fetches exchange server time in ms (used to compute & guard clock drift).
    async fn fetch_server_time_ms(&self) -> Result<i64, DomainError>;

    /// Fetches contract specifications (`exchangeInfo`) for precision & delisting checks.
    async fn fetch_contract_specs(&self) -> Result<Vec<ContractSpec>, DomainError>;

    /// Fetches 24h tickers across universe for Broad Market Scanner (Tier 1).
    async fn fetch_24h_tickers(&self) -> Result<Vec<Ticker24h>, DomainError>;

    /// Fetches recent candles (`klines`).
    async fn fetch_candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        limit: usize,
    ) -> Result<Vec<Candle>, DomainError>;

    /// Fetches L2 order book snapshot (for initialization or post-desync rebuild).
    async fn fetch_order_book(
        &self,
        symbol: &Symbol,
        depth: usize,
    ) -> Result<OrderBookSnapshot, DomainError>;

    /// Fetches mark price, funding rate, and open interest.
    async fn fetch_derivatives_metrics(
        &self,
        symbol: &Symbol,
    ) -> Result<DerivativesMetrics, DomainError>;

    /// Fetches account balance.
    async fn fetch_account_balance(&self) -> Result<AccountBalance, DomainError>;

    /// Fetches open futures positions (source of truth for reconciliation).
    async fn fetch_open_positions(&self) -> Result<Vec<ExchangePositionSnapshot>, DomainError>;

    /// Fetches open order IDs on the exchange.
    async fn fetch_open_orders(&self, symbol: Option<&Symbol>) -> Result<Vec<OrderFill>, DomainError>;

    /// Query one order by client id from merged ordinary+algo open orders.
    /// Ok(None) = proven absent from resting orders; Err = unknown state
    /// (caller must NOT retry-submit blindly after a timeout).
    async fn fetch_order_by_client_id(
        &self,
        symbol: &Symbol,
        client_order_id: &str,
    ) -> Result<Option<OrderFill>, DomainError> {
        let orders = self.fetch_open_orders(Some(symbol)).await?;
        Ok(orders.into_iter().find(|o| &o.client_order_id == client_order_id))
    }

    /// Sets margin type (`ISOLATED` or `CROSSED`) on futures contract before entry.
    async fn set_margin_type(&self, symbol: &Symbol, margin_type: &str) -> Result<(), DomainError>;

    /// Sets isolated leverage for a symbol.
    async fn set_leverage(&self, symbol: &Symbol, leverage: Decimal) -> Result<(), DomainError>;

    /// Places an order with explicit priority (P0 orders bypass normal scan rate quotas).
    async fn place_order(
        &self,
        req: &OrderRequest,
        priority: PriorityLevel,
    ) -> Result<OrderFill, DomainError>;

    /// Cancels an order by client_order_id or exchange_order_id.
    async fn cancel_order(
        &self,
        symbol: &Symbol,
        client_order_id: &str,
        priority: PriorityLevel,
    ) -> Result<(), DomainError>;

    /// Cancels all open orders for a symbol (emergency / cleanup).
    async fn cancel_all_orders(
        &self,
        symbol: &Symbol,
        priority: PriorityLevel,
    ) -> Result<(), DomainError>;

    /// Measures recent observed network RTT latency in ms.
    fn last_latency_ms(&self) -> u64;

    /// Returns currently observed exchange API rate-limit weight used in the rolling 1-minute window.
    fn rate_limit_used_weight(&self) -> u32 {
        0
    }

    /// Returns remaining HTTP 429 `Retry-After` cooldown in ms when the adapter is backing off.
    fn rate_limit_cooldown_ms(&self) -> Option<u64> {
        None
    }

    /// Fetches recent realized fills (`userTrades`) for `symbol` since `since_ms` (for exact
    /// reconciliation of exchange-side Hard SL, Trailing SL, and Windfall TP Ceiling closes).
    async fn fetch_recent_symbol_fills(
        &self,
        _symbol: &Symbol,
        _since_ms: i64,
    ) -> Result<Vec<OrderFill>, DomainError> {
        Ok(Vec::new())
    }

    /// Fetches net funding income (`FUNDING_FEE` — positive = rebate earned, negative = fee paid)
    /// for `symbol` since `since_ms`.
    async fn fetch_funding_income(
        &self,
        _symbol: &Symbol,
        _since_ms: i64,
    ) -> Result<Decimal, DomainError> {
        Ok(Decimal::ZERO)
    }

    /// Fetches net external account transfers (`TRANSFER` — positive = deposit, negative = withdrawal)
    /// since `since_ms` so withdrawals while flat never trigger false drawdown breaches.
    async fn fetch_recent_transfers(&self, _since_ms: i64) -> Result<Decimal, DomainError> {
        Ok(Decimal::ZERO)
    }

    /// Creates a Binance Futures User Data Stream `listenKey` (None in Paper/Shadow mode).
    async fn create_user_data_listen_key(&self) -> Result<Option<String>, DomainError> {
        Ok(None)
    }

    /// Extends validity of the active User Data Stream `listenKey` (Binance requires keepalive < 60m).
    async fn keepalive_user_data_listen_key(&self) -> Result<(), DomainError> {
        Ok(())
    }

    /// Fetches recent aggregated trades (`/fapi/v1/aggTrades`) to warm CVD, aggression imbalance,
    /// absorption, and smart-money flow on newly discovered scanner symbols before WS fills the buffer.
    async fn fetch_recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<TickTrade>, DomainError> {
        Ok(Vec::new())
    }

    /// Fetches historical 5m Open Interest snapshots (`/futures/data/openInterestHist`) so
    /// newly discovered scanner symbols immediately have real OI delta & OU basis history.
    async fn fetch_open_interest_history(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<(i64, Decimal)>, DomainError> {
        Ok(Vec::new())
    }

    /// Settled funding rates (`/fapi/v1/fundingRate`) since `since_ms` as (time ms, rate), oldest first.
    async fn fetch_funding_history(
        &self,
        _symbol: &Symbol,
        _since_ms: i64,
    ) -> Result<Vec<(i64, Decimal)>, DomainError> {
        Err(DomainError::Exchange("funding history is not available here".into()))
    }

    /// Fetches latest global account long/short positioning ratio (`/futures/data/globalLongShortAccountRatio`).
    async fn fetch_long_short_ratio(&self, _symbol: &Symbol) -> Result<f64, DomainError> {
        Ok(1.0)
    }
}
