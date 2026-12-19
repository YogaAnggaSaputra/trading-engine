use chrono::{DateTime, Utc};
use domain::{
    Candle, DerivativesMetrics, LiquidationEvent, OperationalMode, OrderBookSnapshot, OrderFill,
    Position, PriorityLevel, Symbol, TickTrade, TradeRecord,
};
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum EngineEvent {
    CandleClosed(Candle),
    TradeTick(TickTrade),
    BookUpdated(OrderBookSnapshot),
    DerivativesUpdated(DerivativesMetrics),
    LiquidationObserved(LiquidationEvent),
    OrderFilled(OrderFill),
    PositionOpened(Position),
    PositionUpdated(Position),
    TradeClosed(TradeRecord),
    ModeChanged {
        previous: OperationalMode,
        current: OperationalMode,
        reason: String,
        at: DateTime<Utc>,
    },
    RiskAlert {
        priority: PriorityLevel,
        code: String,
        message: String,
        symbol: Option<Symbol>,
        at: DateTime<Utc>,
    },
    HealthAlert {
        component: String,
        healthy: bool,
        detail: String,
        at: DateTime<Utc>,
    },
    NotificationCreated {
        id: Uuid,
        kind: String,
        symbol: Symbol,
        body: String,
    },
}

/// Priority-separated Tokio event bus for the Rust Modular Monolith.
/// P0/P1 critical commands use a dedicated bounded lane so market scan traffic
/// can never starve Hard Stop Loss or active position protection.
#[derive(Clone)]
pub struct EventBus {
    broadcast_tx: broadcast::Sender<EngineEvent>,
    critical_tx: mpsc::Sender<EngineEvent>,
}

impl EventBus {
    pub fn new(broadcast_capacity: usize, critical_capacity: usize) -> (Self, mpsc::Receiver<EngineEvent>) {
        let (broadcast_tx, _) = broadcast::channel(broadcast_capacity.max(64));
        let (critical_tx, critical_rx) = mpsc::channel(critical_capacity.max(64));
        (
            Self {
                broadcast_tx,
                critical_tx,
            },
            critical_rx,
        )
    }

    pub fn publish(&self, event: EngineEvent) {
        let _ = self.broadcast_tx.send(event);
    }

    pub async fn publish_critical(&self, event: EngineEvent) {
        let _ = self.broadcast_tx.send(event.clone());
        let _ = self.critical_tx.send(event).await;
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.broadcast_tx.subscribe()
    }
}
