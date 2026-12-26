use chrono::{DateTime, Utc};
use domain::{
    DomainError, ExitMechanism, LifecycleStage, MarketRegime, OperationalMode, OrderFill,
    OrderRequest, OrderSide, Position, Side, Symbol, TpPlan, TradeRecord, TradeThesis,
};
use rusqlite::{params, Connection, OptionalExtension};
use rust_decimal::Decimal;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const INITIAL_SCHEMA_SQL: &str = include_str!("../../../migrations/001_initial.sql");

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredPrediction {
    pub prediction_id: Uuid,
    pub symbol: Symbol,
    pub strategy_id: Option<String>,
    pub regime: MarketRegime,
    pub predicted_direction: String,
    pub p_bullish: f64,
    pub p_sideways: f64,
    pub p_bearish: f64,
    pub confidence: f64,
    pub uncertainty: f64,
    pub horizon_secs: i64,
    pub entry_ref_price: Decimal,
    pub created_at: DateTime<Utc>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub actual_outcome: Option<String>,
    pub brier_score: Option<f64>,
    pub realized_r: Option<f64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DecisionLogRecord {
    pub decision_id: Uuid,
    pub symbol: Symbol,
    pub action: String,
    pub reason_code: String,
    pub explanation: String,
    pub evidence_json: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredNotification {
    pub notification_id: Uuid,
    pub kind: String,
    pub symbol: Symbol,
    pub position_id: Option<Uuid>,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StrategyProposalRecord {
    pub proposal_id: Uuid,
    pub strategy_id: String,
    pub target_version: i64,
    pub requested_by: String,
    pub rationale: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredCounterfactual {
    pub cf_id: Uuid,
    pub trade_id: Uuid,
    pub symbol: Symbol,
    pub actual_net_r: f64,
    #[serde(default)]
    pub mfe_r: f64,
    pub tp1_full_r: f64,
    pub tp2_full_r: f64,
    pub trailing_only_r: f64,
    pub hold_tp3_r: f64,
    pub no_trade_r: f64,
    pub best_alternative: String,
    pub regret_r: f64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoredOrder {
    pub client_order_id: String,
    pub idempotency_key: String,
    pub exchange_order_id: Option<String>,
    pub position_id: Option<Uuid>,
    pub symbol: Symbol,
    pub side: String,
    pub order_type: String,
    pub reduce_only: bool,
    pub price: Option<Decimal>,
    pub stop_price: Option<Decimal>,
    pub quantity: Decimal,
    pub filled_quantity: Decimal,
    pub avg_fill_price: Option<Decimal>,
    pub fee: Decimal,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ResearchRunRecord {
    pub run_id: Uuid,
    pub symbol: Symbol,
    pub data_source: String,
    pub bars_loaded: usize,
    pub folds: usize,
    pub total_oos_trades: usize,
    pub oos_expectancy_r: f64,
    pub deflated_sharpe: f64,
    pub max_drawdown_pct: f64,
    pub verdict: String,
    pub summary_json: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PositionMetaEnvelope {
    thesis: TradeThesis,
    tp_plan: TpPlan,
    #[serde(default)]
    windfall_harvested: bool,
    #[serde(default)]
    exchange_tp_ceiling_order_id: Option<String>,
    #[serde(default)]
    exchange_tp1_order_id: Option<String>,
    #[serde(default)]
    tp_unprotected: bool,
    #[serde(default)]
    tp1_exchange_status: Option<String>,
    #[serde(default)]
    reentry_seq_6h: u32,
}

/// Thread-safe SQLite WAL operational repository (single-writer model per PRD Doc 02).
#[derive(Clone)]
pub struct SqliteStore {
    path: PathBuf,
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, DomainError> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| DomainError::Persistence(format!("create db dir: {e}")))?;
            }
        }
        let conn = Connection::open(&path_buf)
            .map_err(|e| DomainError::Persistence(format!("open sqlite: {e}")))?;
        conn.execute_batch(INITIAL_SCHEMA_SQL)
            .map_err(|e| DomainError::Persistence(format!("migrate sqlite: {e}")))?;
        ensure_schema_migrations(&conn)?;
        Ok(Self {
            path: path_buf,
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> Result<Self, DomainError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| DomainError::Persistence(format!("open in-memory sqlite: {e}")))?;
        conn.execute_batch(INITIAL_SCHEMA_SQL)
            .map_err(|e| DomainError::Persistence(format!("migrate sqlite: {e}")))?;
        ensure_schema_migrations(&conn)?;
        Ok(Self {
            path: PathBuf::from(":memory:"),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Flushes SQLite WAL frames into the main database file and truncates WAL on clean shutdown.
    pub fn wal_checkpoint_truncate(&self) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| DomainError::Persistence(format!("wal_checkpoint: {e}")))?;
        Ok(())
    }

    pub fn db_path(&self) -> &Path {
        &self.path
    }

    pub fn health_check(&self) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("sqlite mutex poisoned".into()))?;
        let val: i64 = conn
            .query_row("SELECT 1", [], |r| r.get(0))
            .map_err(|e| DomainError::Persistence(format!("health check failed: {e}")))?;
        if val == 1 {
            Ok(())
        } else {
            Err(DomainError::Persistence("unexpected health check result".into()))
        }
    }

    pub fn set_system_state(&self, key: &str, value: &str) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO system_state (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![key, value, Utc::now().to_rfc3339()],
        )
        .map_err(|e| DomainError::Persistence(format!("set_system_state: {e}")))?;
        Ok(())
    }

    pub fn get_system_state(&self, key: &str) -> Result<Option<String>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.query_row(
            "SELECT value FROM system_state WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| DomainError::Persistence(format!("get_system_state: {e}")))
    }

    pub fn save_operational_mode(&self, mode: OperationalMode) -> Result<(), DomainError> {
        let serialized = serde_json::to_string(&mode)
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        self.set_system_state("operational_mode", &serialized)
    }

    pub fn load_operational_mode(&self) -> Result<Option<OperationalMode>, DomainError> {
        match self.get_system_state("operational_mode")? {
            Some(raw) => serde_json::from_str(&raw)
                .map(Some)
                .map_err(|e| DomainError::Persistence(e.to_string())),
            None => Ok(None),
        }
    }

    /// Upserts an active or closed position checkpoint for deterministic VPS restart recovery.
    pub fn upsert_position(&self, pos: &Position) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let meta = PositionMetaEnvelope {
            thesis: pos.thesis.clone(),
            tp_plan: pos.tp_plan.clone(),
            windfall_harvested: pos.windfall_harvested,
            exchange_tp_ceiling_order_id: pos.exchange_tp_ceiling_order_id.clone(),
            exchange_tp1_order_id: pos.exchange_tp1_order_id.clone(),
            tp_unprotected: pos.tp_unprotected,
            tp1_exchange_status: pos.tp1_exchange_status.clone(),
            reentry_seq_6h: pos.reentry_seq_6h,
        };
        let thesis_json = serde_json::to_string(&meta)
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        conn.execute(
            "INSERT INTO positions (
                position_id, symbol, side, stage, strategy_id, entry_price, quantity,
                remaining_quantity, leverage, hard_sl, active_sl, tp1, tp2, tp3,
                tp1_hit, tp2_hit, peak_unrealized_pnl, mfe_r, mae_r, realized_pnl,
                fees_paid, funding_paid, exchange_sl_order_id, thesis_json,
                opened_at, updated_at, closed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24,
                ?25, ?26, ?27
            )
            ON CONFLICT(position_id) DO UPDATE SET
                stage = excluded.stage,
                quantity = excluded.quantity,
                remaining_quantity = excluded.remaining_quantity,
                active_sl = excluded.active_sl,
                tp1 = excluded.tp1,
                tp2 = excluded.tp2,
                tp3 = excluded.tp3,
                tp1_hit = excluded.tp1_hit,
                tp2_hit = excluded.tp2_hit,
                peak_unrealized_pnl = excluded.peak_unrealized_pnl,
                mfe_r = excluded.mfe_r,
                mae_r = excluded.mae_r,
                realized_pnl = excluded.realized_pnl,
                fees_paid = excluded.fees_paid,
                funding_paid = excluded.funding_paid,
                exchange_sl_order_id = excluded.exchange_sl_order_id,
                thesis_json = excluded.thesis_json,
                updated_at = excluded.updated_at,
                closed_at = excluded.closed_at",
            params![
                pos.position_id.to_string(),
                pos.symbol.as_str(),
                serde_json::to_string(&pos.side).unwrap(),
                serde_json::to_string(&pos.stage).unwrap(),
                pos.strategy_id,
                pos.entry_price.to_string(),
                pos.quantity.to_string(),
                pos.remaining_quantity.to_string(),
                pos.leverage.to_string(),
                pos.hard_sl.to_string(),
                pos.active_sl.to_string(),
                pos.tp_plan.tp1_price.to_string(),
                pos.tp_plan.tp2_price.to_string(),
                pos.tp_plan.tp3_price.to_string(),
                pos.tp1_hit as i32,
                pos.tp2_hit as i32,
                pos.peak_unrealized_pnl.to_string(),
                pos.mfe_r.to_string(),
                pos.mae_r.to_string(),
                pos.realized_pnl.to_string(),
                pos.fees_paid.to_string(),
                pos.funding_paid.to_string(),
                pos.exchange_sl_order_id,
                thesis_json,
                pos.opened_at.to_rfc3339(),
                pos.updated_at.to_rfc3339(),
                pos.closed_at.map(|d| d.to_rfc3339()),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("upsert_position: {e}")))?;
        Ok(())
    }

    /// First stop price of the newest `limit` positions, open or closed, by position id.
    pub fn first_stops(&self, limit: usize) -> Result<std::collections::HashMap<String, Decimal>, DomainError> {
        let conn = self.conn.lock().map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let err = |e: rusqlite::Error| DomainError::Persistence(e.to_string());
        let mut stmt = conn
            .prepare("SELECT position_id, hard_sl FROM positions ORDER BY opened_at DESC LIMIT ?1")
            .map_err(err)?;
        let rows = stmt
            .query_map([limit as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(err)?;
        Ok(rows.flatten().filter_map(|(id, sl)| Some((id, sl.parse().ok()?))).collect())
    }

    pub fn load_open_positions(&self) -> Result<Vec<Position>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT position_id, symbol, side, stage, strategy_id, entry_price, quantity,
                        remaining_quantity, leverage, hard_sl, active_sl, tp1_hit, tp2_hit,
                        peak_unrealized_pnl, mfe_r, mae_r, realized_pnl, fees_paid, funding_paid,
                        exchange_sl_order_id, thesis_json, opened_at, updated_at, closed_at
                 FROM positions WHERE closed_at IS NULL",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;

        let rows = stmt
            .query_map([], |r| {
                let id_str: String = r.get(0)?;
                let symbol: String = r.get(1)?;
                let side_str: String = r.get(2)?;
                let stage_str: String = r.get(3)?;
                let strategy_id: String = r.get(4)?;
                let entry_price: String = r.get(5)?;
                let quantity: String = r.get(6)?;
                let remaining_quantity: String = r.get(7)?;
                let leverage: String = r.get(8)?;
                let hard_sl: String = r.get(9)?;
                let active_sl: String = r.get(10)?;
                let tp1_hit: i32 = r.get(11)?;
                let tp2_hit: i32 = r.get(12)?;
                let peak_pnl: String = r.get(13)?;
                let mfe_r: String = r.get(14)?;
                let mae_r: String = r.get(15)?;
                let realized_pnl: String = r.get(16)?;
                let fees_paid: String = r.get(17)?;
                let funding_paid: String = r.get(18)?;
                let exchange_sl_order_id: Option<String> = r.get(19)?;
                let thesis_json: String = r.get(20)?;
                let opened_at: String = r.get(21)?;
                let updated_at: String = r.get(22)?;
                let closed_at: Option<String> = r.get(23)?;

                Ok((
                    id_str,
                    symbol,
                    side_str,
                    stage_str,
                    strategy_id,
                    entry_price,
                    quantity,
                    remaining_quantity,
                    leverage,
                    hard_sl,
                    active_sl,
                    tp1_hit,
                    tp2_hit,
                    peak_pnl,
                    mfe_r,
                    mae_r,
                    realized_pnl,
                    fees_paid,
                    funding_paid,
                    exchange_sl_order_id,
                    thesis_json,
                    opened_at,
                    updated_at,
                    closed_at,
                ))
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;

        let mut out = Vec::new();
        for row in rows {
            let tup = row.map_err(|e| DomainError::Persistence(e.to_string()))?;
            let (
                thesis,
                tp_plan,
                windfall_harvested,
                exchange_tp_ceiling_order_id,
                exchange_tp1_order_id,
                tp_unprotected,
                tp1_exchange_status,
                reentry_seq_6h,
            ) = if let Ok(env) = serde_json::from_str::<PositionMetaEnvelope>(&tup.20) {
                (
                    env.thesis,
                    env.tp_plan,
                    env.windfall_harvested,
                    env.exchange_tp_ceiling_order_id,
                    env.exchange_tp1_order_id,
                    env.tp_unprotected,
                    env.tp1_exchange_status,
                    env.reentry_seq_6h,
                )
            } else {
                let (t, tp): (TradeThesis, TpPlan) = serde_json::from_str(&tup.20)
                    .map_err(|e| DomainError::Persistence(e.to_string()))?;
                (t, tp, false, None, None, false, None, 1)
            };
            let side: Side = serde_json::from_str(&tup.2)
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            let stage: LifecycleStage = serde_json::from_str(&tup.3)
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            out.push(Position {
                position_id: Uuid::parse_str(&tup.0)
                    .map_err(|e| DomainError::Persistence(e.to_string()))?,
                symbol: Symbol::new(tup.1),
                side,
                stage,
                strategy_id: tup.4,
                entry_price: dec(&tup.5)?,
                quantity: dec(&tup.6)?,
                remaining_quantity: dec(&tup.7)?,
                leverage: dec(&tup.8)?,
                hard_sl: dec(&tup.9)?,
                active_sl: dec(&tup.10)?,
                tp_plan,
                tp1_hit: tup.11 != 0,
                tp2_hit: tup.12 != 0,
                windfall_harvested,
                peak_unrealized_pnl: dec(&tup.13)?,
                mfe_r: dec(&tup.14)?,
                mae_r: dec(&tup.15)?,
                realized_pnl: dec(&tup.16)?,
                fees_paid: dec(&tup.17)?,
                funding_paid: dec(&tup.18)?,
                exchange_sl_order_id: tup.19,
                exchange_tp1_order_id,
                tp_unprotected,
                tp1_exchange_status,
                reentry_seq_6h,
                exchange_tp_ceiling_order_id,
                thesis,
                opened_at: parse_dt(&tup.21)?,
                updated_at: parse_dt(&tup.22)?,
                closed_at: tup.23.as_deref().map(parse_dt).transpose()?,
            });
        }
        Ok(out)
    }

    /// Registers an order idempotently. Returns Err(DuplicateOrder) if idempotency_key already exists!
    pub fn reserve_order_idempotent(&self, req: &OrderRequest) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let now = Utc::now().to_rfc3339();
        let res = conn.execute(
            "INSERT INTO orders (
                client_order_id, idempotency_key, position_id, symbol, side, order_type,
                reduce_only, price, stop_price, quantity, status, created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'NEW', ?11, ?11)",
            params![
                req.client_order_id,
                req.idempotency_key,
                req.position_id.map(|id| id.to_string()),
                req.symbol.as_str(),
                req.side.to_string(),
                serde_json::to_string(&req.order_type).unwrap(),
                req.reduce_only as i32,
                req.price.map(|p| p.to_string()),
                req.stop_price.map(|p| p.to_string()),
                req.quantity.to_string(),
                now,
            ],
        );
        match res {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(err, _))
                if err.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Err(DomainError::DuplicateOrder(format!(
                    "Order already reserved (client_order_id={}, idempotency_key={})",
                    req.client_order_id, req.idempotency_key
                )))
            }
            Err(e) => Err(DomainError::Persistence(format!(
                "reserve_order_idempotent: {e}"
            ))),
        }
    }

    /// How many orders were ever reserved for one protective intent
    /// (keys `{base}_a0`, `{base}_a1`, ...).
    pub fn count_reserved_generations(&self, idempotency_base: &str) -> Result<u32, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let prefix = format!("{idempotency_base}_a");
        conn.query_row(
            "SELECT COUNT(*) FROM orders WHERE substr(idempotency_key, 1, length(?1)) = ?1",
            params![prefix],
            |row| row.get(0),
        )
        .map_err(|e| DomainError::Persistence(format!("count_reserved_generations: {e}")))
    }

    pub fn record_order_fill(&self, fill: &OrderFill) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "UPDATE orders
             SET exchange_order_id = ?2, filled_quantity = ?3, avg_fill_price = ?4,
                 fee = ?5, status = ?6, updated_at = ?7
             WHERE client_order_id = ?1",
            params![
                fill.client_order_id,
                fill.exchange_order_id,
                fill.filled_qty.to_string(),
                fill.avg_price.to_string(),
                fill.fee_usdt.to_string(),
                serde_json::to_string(&fill.status).unwrap(),
                fill.timestamp.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("record_order_fill: {e}")))?;
        Ok(())
    }

    pub fn insert_trade(&self, trade: &TradeRecord) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO trades (
                trade_id, position_id, symbol, side, strategy_id, regime, entry_price,
                final_exit_price, quantity, leverage, tp_source, exit_reason, gross_pnl,
                fees, funding, slippage_cost, net_pnl, net_pnl_pct, r_multiple, mfe_r,
                mae_r, duration_secs, partial_summary, attribution_json, opened_at, closed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18, ?19, ?20,
                ?21, ?22, ?23, ?24, ?25, ?26
            )",
            params![
                trade.trade_id.to_string(),
                trade.position_id.to_string(),
                trade.symbol.as_str(),
                serde_json::to_string(&trade.side).unwrap(),
                trade.strategy_id,
                serde_json::to_string(&trade.regime).unwrap(),
                trade.entry_price.to_string(),
                trade.final_exit_price.to_string(),
                trade.quantity.to_string(),
                trade.leverage.to_string(),
                trade.tp_source,
                serde_json::to_string(&trade.exit_reason).unwrap(),
                trade.gross_pnl.to_string(),
                trade.fees.to_string(),
                trade.funding.to_string(),
                trade.slippage_cost.to_string(),
                trade.net_pnl.to_string(),
                trade.net_pnl_pct.to_string(),
                trade.r_multiple.to_string(),
                trade.mfe_r.to_string(),
                trade.mae_r.to_string(),
                trade.duration_secs,
                trade.partial_summary,
                trade.attribution.to_string(),
                trade.opened_at.to_rfc3339(),
                trade.closed_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("insert_trade: {e}")))?;
        Ok(())
    }

    pub fn list_recent_trades(&self, limit: usize) -> Result<Vec<TradeRecord>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT trade_id, position_id, symbol, side, strategy_id, regime, entry_price,
                        final_exit_price, quantity, leverage, tp_source, exit_reason, gross_pnl,
                        fees, funding, slippage_cost, net_pnl, net_pnl_pct, r_multiple, mfe_r,
                        mae_r, duration_secs, partial_summary, attribution_json, opened_at, closed_at
                 FROM trades ORDER BY closed_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, String>(14)?,
                    r.get::<_, String>(15)?,
                    r.get::<_, String>(16)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, String>(18)?,
                    r.get::<_, String>(19)?,
                    r.get::<_, String>(20)?,
                    r.get::<_, i64>(21)?,
                    r.get::<_, String>(22)?,
                    r.get::<_, String>(23)?,
                    r.get::<_, String>(24)?,
                    r.get::<_, String>(25)?,
                ))
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;

        let mut out = Vec::new();
        for row in rows {
            let t = row.map_err(|e| DomainError::Persistence(e.to_string()))?;
            out.push(TradeRecord {
                trade_id: Uuid::parse_str(&t.0).map_err(|e| DomainError::Persistence(e.to_string()))?,
                position_id: Uuid::parse_str(&t.1).map_err(|e| DomainError::Persistence(e.to_string()))?,
                symbol: Symbol::new(t.2),
                side: serde_json::from_str(&t.3).map_err(|e| DomainError::Persistence(e.to_string()))?,
                strategy_id: t.4,
                regime: serde_json::from_str(&t.5).map_err(|e| DomainError::Persistence(e.to_string()))?,
                entry_price: dec(&t.6)?,
                final_exit_price: dec(&t.7)?,
                quantity: dec(&t.8)?,
                leverage: dec(&t.9)?,
                tp_source: t.10,
                exit_reason: serde_json::from_str::<ExitMechanism>(&t.11)
                    .map_err(|e| DomainError::Persistence(e.to_string()))?,
                gross_pnl: dec(&t.12)?,
                fees: dec(&t.13)?,
                funding: dec(&t.14)?,
                slippage_cost: dec(&t.15)?,
                net_pnl: dec(&t.16)?,
                net_pnl_pct: dec(&t.17)?,
                r_multiple: dec(&t.18)?,
                mfe_r: dec(&t.19)?,
                mae_r: dec(&t.20)?,
                duration_secs: t.21,
                partial_summary: t.22,
                attribution: serde_json::from_str(&t.23).unwrap_or(serde_json::Value::Null),
                opened_at: parse_dt(&t.24)?,
                closed_at: parse_dt(&t.25)?,
            });
        }
        Ok(out)
    }

    pub fn insert_decision_log(&self, rec: &DecisionLogRecord) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO decision_logs (decision_id, symbol, action, reason_code, explanation, evidence_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                rec.decision_id.to_string(),
                rec.symbol.as_str(),
                rec.action,
                rec.reason_code,
                rec.explanation,
                rec.evidence_json.to_string(),
                rec.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("insert_decision_log: {e}")))?;
        Ok(())
    }

    pub fn list_recent_decisions(&self, action_filter: Option<&str>, limit: usize) -> Result<Vec<DecisionLogRecord>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut out = Vec::new();
        if let Some(action) = action_filter {
            let mut stmt = conn
                .prepare(
                    "SELECT decision_id, symbol, action, reason_code, explanation, evidence_json, created_at
                     FROM decision_logs WHERE action = ?1 ORDER BY created_at DESC LIMIT ?2",
                )
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            let rows = stmt
                .query_map(params![action, limit as i64], map_decision_row)
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT decision_id, symbol, action, reason_code, explanation, evidence_json, created_at
                     FROM decision_logs ORDER BY created_at DESC LIMIT ?1",
                )
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            let rows = stmt
                .query_map(params![limit as i64], map_decision_row)
                .map_err(|e| DomainError::Persistence(e.to_string()))?;
            for r in rows {
                out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
            }
        }
        Ok(out)
    }

    pub fn insert_prediction(&self, pred: &StoredPrediction) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO predictions (
                prediction_id, symbol, strategy_id, regime, predicted_direction,
                p_bullish, p_sideways, p_bearish, confidence, uncertainty,
                horizon_secs, entry_ref_price, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                pred.prediction_id.to_string(),
                pred.symbol.as_str(),
                pred.strategy_id,
                serde_json::to_string(&pred.regime).unwrap(),
                pred.predicted_direction,
                pred.p_bullish,
                pred.p_sideways,
                pred.p_bearish,
                pred.confidence,
                pred.uncertainty,
                pred.horizon_secs,
                pred.entry_ref_price.to_string(),
                pred.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("insert_prediction: {e}")))?;
        Ok(())
    }

    pub fn insert_notification(&self, n: &StoredNotification) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO notifications (notification_id, kind, symbol, position_id, body, delivered, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![
                n.notification_id.to_string(),
                n.kind,
                n.symbol.as_str(),
                n.position_id.map(|p| p.to_string()),
                n.body,
                n.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn list_recent_notifications(&self, limit: usize) -> Result<Vec<StoredNotification>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT notification_id, kind, symbol, position_id, body, created_at
                 FROM notifications ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let id: String = r.get(0)?;
                let kind: String = r.get(1)?;
                let symbol: String = r.get(2)?;
                let pos_id: Option<String> = r.get(3)?;
                let body: String = r.get(4)?;
                let created: String = r.get(5)?;
                Ok(StoredNotification {
                    notification_id: Uuid::parse_str(&id).unwrap_or_else(|_| Uuid::new_v4()),
                    kind,
                    symbol: Symbol::new(symbol),
                    position_id: pos_id.and_then(|s| Uuid::parse_str(&s).ok()),
                    body,
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn insert_api_audit(
        &self,
        token_id: &str,
        scope: &str,
        method: &str,
        path: &str,
        status_code: u16,
        latency_ms: i64,
    ) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO api_audit_logs (audit_id, token_id, scope, method, path, status_code, latency_ms, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                Uuid::new_v4().to_string(),
                token_id,
                scope,
                method,
                path,
                status_code as i32,
                latency_ms,
                Utc::now().to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn insert_strategy_proposal(&self, p: &StrategyProposalRecord) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO strategy_proposals (proposal_id, strategy_id, target_version, requested_by, rationale, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                p.proposal_id.to_string(),
                p.strategy_id,
                p.target_version,
                p.requested_by,
                p.rationale,
                p.status,
                p.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(e.to_string()))?;
        Ok(())
    }

    pub fn approve_strategy_proposal(&self, proposal_id: Uuid) -> Result<bool, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let changed = conn
            .execute(
                "UPDATE strategy_proposals SET status = 'APPROVED', reviewed_at = ?2 WHERE proposal_id = ?1 AND status = 'PENDING_APPROVAL'",
                params![proposal_id.to_string(), Utc::now().to_rfc3339()],
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        Ok(changed > 0)
    }

    pub fn list_strategy_proposals(
        &self,
        limit: usize,
    ) -> Result<Vec<StrategyProposalRecord>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT proposal_id, strategy_id, target_version, requested_by, rationale, status, created_at
                 FROM strategy_proposals ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let id: String = r.get(0)?;
                let created: String = r.get(6)?;
                Ok(StrategyProposalRecord {
                    proposal_id: Uuid::parse_str(&id).unwrap_or_else(|_| Uuid::new_v4()),
                    strategy_id: r.get(1)?,
                    target_version: r.get(2)?,
                    requested_by: r.get(3)?,
                    rationale: r.get(4)?,
                    status: r.get(5)?,
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn insert_counterfactual(&self, cf: &StoredCounterfactual) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO counterfactuals (
                cf_id, trade_id, symbol, actual_net_r, mfe_r, tp1_full_r, tp2_full_r,
                trailing_only_r, hold_tp3_r, no_trade_r, best_alternative, regret_r, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                cf.cf_id.to_string(),
                cf.trade_id.to_string(),
                cf.symbol.as_str(),
                cf.actual_net_r,
                cf.mfe_r,
                cf.tp1_full_r,
                cf.tp2_full_r,
                cf.trailing_only_r,
                cf.hold_tp3_r,
                cf.no_trade_r,
                cf.best_alternative,
                cf.regret_r,
                cf.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("insert_counterfactual: {e}")))?;
        Ok(())
    }

    pub fn list_recent_counterfactuals(
        &self,
        limit: usize,
    ) -> Result<Vec<StoredCounterfactual>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT cf_id, trade_id, symbol, actual_net_r, mfe_r, tp1_full_r, tp2_full_r,
                        trailing_only_r, hold_tp3_r, no_trade_r, best_alternative, regret_r, created_at
                 FROM counterfactuals ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let cf_id: String = r.get(0)?;
                let trade_id: String = r.get(1)?;
                let symbol: String = r.get(2)?;
                let created: String = r.get(12)?;
                Ok(StoredCounterfactual {
                    cf_id: Uuid::parse_str(&cf_id).unwrap_or_else(|_| Uuid::new_v4()),
                    trade_id: Uuid::parse_str(&trade_id).unwrap_or_else(|_| Uuid::new_v4()),
                    symbol: Symbol::new(symbol),
                    actual_net_r: r.get(3)?,
                    mfe_r: r.get(4)?,
                    tp1_full_r: r.get(5)?,
                    tp2_full_r: r.get(6)?,
                    trailing_only_r: r.get(7)?,
                    hold_tp3_r: r.get(8)?,
                    no_trade_r: r.get(9)?,
                    best_alternative: r.get(10)?,
                    regret_r: r.get(11)?,
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn list_recent_orders(&self, limit: usize) -> Result<Vec<StoredOrder>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT client_order_id, idempotency_key, exchange_order_id, position_id,
                        symbol, side, order_type, reduce_only, price, stop_price,
                        quantity, filled_quantity, avg_fill_price, fee, status, created_at, updated_at
                 FROM orders ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let pos_id: Option<String> = r.get(3)?;
                let symbol: String = r.get(4)?;
                let price: Option<String> = r.get(8)?;
                let stop_price: Option<String> = r.get(9)?;
                let qty: String = r.get(10)?;
                let filled: String = r.get(11)?;
                let avg: Option<String> = r.get(12)?;
                let fee: String = r.get(13)?;
                let created: String = r.get(15)?;
                let updated: String = r.get(16)?;
                Ok(StoredOrder {
                    client_order_id: r.get(0)?,
                    idempotency_key: r.get(1)?,
                    exchange_order_id: r.get(2)?,
                    position_id: pos_id.and_then(|s| Uuid::parse_str(&s).ok()),
                    symbol: Symbol::new(symbol),
                    side: r.get(5)?,
                    order_type: r.get(6)?,
                    reduce_only: r.get::<_, i32>(7)? != 0,
                    price: price.and_then(|s| Decimal::from_str(&s).ok()),
                    stop_price: stop_price.and_then(|s| Decimal::from_str(&s).ok()),
                    quantity: Decimal::from_str(&qty).unwrap_or(Decimal::ZERO),
                    filled_quantity: Decimal::from_str(&filled).unwrap_or(Decimal::ZERO),
                    avg_fill_price: avg.and_then(|s| Decimal::from_str(&s).ok()),
                    fee: Decimal::from_str(&fee).unwrap_or(Decimal::ZERO),
                    status: r.get(14)?,
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                    updated_at: DateTime::parse_from_rfc3339(&updated)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn list_recent_predictions(
        &self,
        limit: usize,
    ) -> Result<Vec<StoredPrediction>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT prediction_id, symbol, strategy_id, regime, predicted_direction,
                        p_bullish, p_sideways, p_bearish, confidence, uncertainty,
                        horizon_secs, entry_ref_price, created_at, resolved_at,
                        actual_outcome, brier_score, realized_r
                 FROM predictions ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let id: String = r.get(0)?;
                let sym: String = r.get(1)?;
                let reg: String = r.get(3)?;
                let ref_px: String = r.get(11)?;
                let created: String = r.get(12)?;
                let resolved: Option<String> = r.get(13)?;
                Ok(StoredPrediction {
                    prediction_id: Uuid::parse_str(&id).unwrap_or_else(|_| Uuid::new_v4()),
                    symbol: Symbol::new(sym),
                    strategy_id: r.get(2)?,
                    regime: serde_json::from_str(&reg).unwrap_or(MarketRegime::Transition),
                    predicted_direction: r.get(4)?,
                    p_bullish: r.get(5)?,
                    p_sideways: r.get(6)?,
                    p_bearish: r.get(7)?,
                    confidence: r.get(8)?,
                    uncertainty: r.get(9)?,
                    horizon_secs: r.get(10)?,
                    entry_ref_price: Decimal::from_str(&ref_px).unwrap_or(Decimal::ZERO),
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                    resolved_at: resolved.and_then(|s| {
                        DateTime::parse_from_rfc3339(&s)
                            .ok()
                            .map(|d| d.with_timezone(&Utc))
                    }),
                    actual_outcome: r.get(14)?,
                    brier_score: r.get(15)?,
                    realized_r: r.get(16)?,
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn count_open_orders_for_symbol(&self, symbol: &Symbol) -> Result<usize, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let c: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM orders WHERE symbol = ?1 AND status IN ('NEW', 'PARTIALLY_FILLED')",
                params![symbol.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        Ok(c as usize)
    }

    /// Routine retention pruning to keep SQLite small and fast on 2-core / 60 GB VPS.
    /// Removes aged `api_audit_logs`, `decision_logs`, `predictions`, and `notifications` while
    /// preserving all executed `trades`, `counterfactuals`, `research_runs`, and `system_state`!
    pub fn prune_old_audit_and_decisions(&self, keep_days: i64) -> Result<usize, DomainError> {
        let days = keep_days.max(1);
        let cutoff = (Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        let pred_cutoff = (Utc::now() - chrono::Duration::days(days.max(14))).to_rfc3339();
        let notif_cutoff = (Utc::now() - chrono::Duration::days(days.max(30))).to_rfc3339();
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let a = conn
            .execute("DELETE FROM api_audit_logs WHERE created_at < ?1", params![cutoff])
            .unwrap_or(0);
        let b = conn
            .execute("DELETE FROM decision_logs WHERE created_at < ?1", params![cutoff])
            .unwrap_or(0);
        let c = conn
            .execute("DELETE FROM predictions WHERE created_at < ?1", params![pred_cutoff])
            .unwrap_or(0);
        let d = conn
            .execute("DELETE FROM notifications WHERE created_at < ?1", params![notif_cutoff])
            .unwrap_or(0);
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        Ok(a + b + c + d)
    }

    pub fn resolve_prediction_in_db(
        &self,
        prediction_id: Uuid,
        actual_outcome: &str,
        brier_score: f64,
        realized_r: Option<f64>,
    ) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "UPDATE predictions SET resolved_at = ?2, actual_outcome = ?3, brier_score = ?4, realized_r = ?5
             WHERE prediction_id = ?1",
            params![
                prediction_id.to_string(),
                Utc::now().to_rfc3339(),
                actual_outcome,
                brier_score,
                realized_r,
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("resolve_prediction_in_db: {e}")))?;
        Ok(())
    }

    pub fn insert_research_run(&self, r: &ResearchRunRecord) -> Result<(), DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        conn.execute(
            "INSERT INTO research_runs (
                run_id, symbol, data_source, bars_loaded, folds, total_oos_trades,
                oos_expectancy_r, deflated_sharpe, max_drawdown_pct, verdict, summary_json, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                r.run_id.to_string(),
                r.symbol.as_str(),
                r.data_source,
                r.bars_loaded as i64,
                r.folds as i64,
                r.total_oos_trades as i64,
                r.oos_expectancy_r,
                r.deflated_sharpe,
                r.max_drawdown_pct,
                r.verdict,
                r.summary_json.to_string(),
                r.created_at.to_rfc3339(),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("insert_research_run: {e}")))?;
        Ok(())
    }

    pub fn list_recent_research_runs(
        &self,
        limit: usize,
    ) -> Result<Vec<ResearchRunRecord>, DomainError> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let mut stmt = conn
            .prepare(
                "SELECT run_id, symbol, data_source, bars_loaded, folds, total_oos_trades,
                        oos_expectancy_r, deflated_sharpe, max_drawdown_pct, verdict, summary_json, created_at
                 FROM research_runs ORDER BY created_at DESC LIMIT ?1",
            )
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                let id: String = r.get(0)?;
                let sym: String = r.get(1)?;
                let summary_raw: String = r.get(10)?;
                let created: String = r.get(11)?;
                Ok(ResearchRunRecord {
                    run_id: Uuid::parse_str(&id).unwrap_or_else(|_| Uuid::new_v4()),
                    symbol: Symbol::new(sym),
                    data_source: r.get(2)?,
                    bars_loaded: r.get::<_, i64>(3)?.max(0) as usize,
                    folds: r.get::<_, i64>(4)?.max(0) as usize,
                    total_oos_trades: r.get::<_, i64>(5)?.max(0) as usize,
                    oos_expectancy_r: r.get(6)?,
                    deflated_sharpe: r.get(7)?,
                    max_drawdown_pct: r.get(8)?,
                    verdict: r.get(9)?,
                    summary_json: serde_json::from_str(&summary_raw)
                        .unwrap_or(serde_json::Value::Null),
                    created_at: DateTime::parse_from_rfc3339(&created)
                        .map(|d| d.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now()),
                })
            })
            .map_err(|e| DomainError::Persistence(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| DomainError::Persistence(e.to_string()))?);
        }
        Ok(out)
    }

    /// Creates a consistent, online WAL-safe backup of the SQLite database using `VACUUM INTO`.
    pub fn backup_to_file(&self, dest: impl AsRef<Path>) -> Result<(), DomainError> {
        let dest_path = dest.as_ref();
        if let Some(parent) = dest_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| DomainError::Persistence(format!("create backup dir: {e}")))?;
            }
        }
        if dest_path.exists() {
            std::fs::remove_file(dest_path)
                .map_err(|e| DomainError::Persistence(format!("remove old backup: {e}")))?;
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| DomainError::Persistence("mutex poisoned".into()))?;
        let dest_str = dest_path.to_string_lossy().replace('\'', "''");
        conn.execute(&format!("VACUUM INTO '{dest_str}'"), [])
            .map_err(|e| DomainError::Persistence(format!("backup VACUUM INTO failed: {e}")))?;
        Ok(())
    }
}

fn ensure_schema_migrations(conn: &Connection) -> Result<(), DomainError> {
    let mut stmt = conn
        .prepare("PRAGMA table_info(counterfactuals)")
        .map_err(|e| DomainError::Persistence(format!("pragma table_info: {e}")))?;
    let mut names = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| DomainError::Persistence(format!("pragma query: {e}")))?;
    let has_mfe_r = names.any(|r| r.map(|name| name == "mfe_r").unwrap_or(false));
    drop(names);
    drop(stmt);
    if !has_mfe_r {
        conn.execute(
            "ALTER TABLE counterfactuals ADD COLUMN mfe_r REAL NOT NULL DEFAULT 0.0",
            [],
        )
        .map_err(|e| DomainError::Persistence(format!("alter counterfactuals add mfe_r: {e}")))?;
    }
    Ok(())
}

fn map_decision_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DecisionLogRecord> {
    let id: String = r.get(0)?;
    let symbol: String = r.get(1)?;
    let action: String = r.get(2)?;
    let reason_code: String = r.get(3)?;
    let explanation: String = r.get(4)?;
    let evidence_raw: String = r.get(5)?;
    let created: String = r.get(6)?;
    Ok(DecisionLogRecord {
        decision_id: Uuid::parse_str(&id).unwrap_or_else(|_| Uuid::new_v4()),
        symbol: Symbol::new(symbol),
        action,
        reason_code,
        explanation,
        evidence_json: serde_json::from_str(&evidence_raw).unwrap_or(serde_json::Value::Null),
        created_at: DateTime::parse_from_rfc3339(&created)
            .map(|d| d.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
    })
}

fn dec(s: &str) -> Result<Decimal, DomainError> {
    Decimal::from_str(s).map_err(|e| DomainError::Persistence(format!("parse decimal '{s}': {e}")))
}

fn parse_dt(s: &str) -> Result<DateTime<Utc>, DomainError> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| DomainError::Persistence(format!("parse datetime '{s}': {e}")))
}

#[allow(dead_code)]
fn _unused_orderside_marker(_: OrderSide) {}
