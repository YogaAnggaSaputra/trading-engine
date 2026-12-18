use async_trait::async_trait;
use domain::{
    AccountBalance, Candle, ContractSpec, DerivativesMetrics, DomainError,
    ExchangePositionSnapshot, OrderBookSnapshot, OrderFill, OrderRequest, PriorityLevel, Symbol,
    Ticker24h, Timeframe,
};
use rust_decimal::Decimal;

/// Exchange abstraction targeting Binance USDT-M Futures (and deterministic Paper/Crisis simulator).
#[async_trait]
pub trait ExchangeAdapter: Send + Sync {
    fn exchange_name(&self) -> &'static str;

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
}
