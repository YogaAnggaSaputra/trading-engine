-- 001_initial.sql: Operational SQLite WAL Schema
-- Fully Autonomous Predictive Quantitative Trading Engine (Binance Futures)

PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;

CREATE TABLE IF NOT EXISTS system_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS positions (
    position_id TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    stage TEXT NOT NULL,
    strategy_id TEXT NOT NULL,
    entry_price TEXT NOT NULL,
    quantity TEXT NOT NULL,
    remaining_quantity TEXT NOT NULL,
    leverage TEXT NOT NULL,
    hard_sl TEXT NOT NULL,
    active_sl TEXT NOT NULL,
    tp1 TEXT NOT NULL,
    tp2 TEXT NOT NULL,
    tp3 TEXT NOT NULL,
    tp1_hit INTEGER NOT NULL DEFAULT 0,
    tp2_hit INTEGER NOT NULL DEFAULT 0,
    peak_unrealized_pnl TEXT NOT NULL DEFAULT '0',
    mfe_r TEXT NOT NULL DEFAULT '0',
    mae_r TEXT NOT NULL DEFAULT '0',
    realized_pnl TEXT NOT NULL DEFAULT '0',
    fees_paid TEXT NOT NULL DEFAULT '0',
    funding_paid TEXT NOT NULL DEFAULT '0',
    exchange_sl_order_id TEXT,
    thesis_json TEXT NOT NULL,
    opened_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    closed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_positions_symbol_open ON positions(symbol, closed_at);

CREATE TABLE IF NOT EXISTS orders (
    client_order_id TEXT PRIMARY KEY,
    idempotency_key TEXT NOT NULL UNIQUE,
    exchange_order_id TEXT,
    position_id TEXT,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    order_type TEXT NOT NULL,
    reduce_only INTEGER NOT NULL DEFAULT 0,
    price TEXT,
    stop_price TEXT,
    quantity TEXT NOT NULL,
    filled_quantity TEXT NOT NULL DEFAULT '0',
    avg_fill_price TEXT,
    fee TEXT NOT NULL DEFAULT '0',
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_orders_position ON orders(position_id);
CREATE INDEX IF NOT EXISTS idx_orders_symbol_status ON orders(symbol, status);

CREATE TABLE IF NOT EXISTS trades (
    trade_id TEXT PRIMARY KEY,
    position_id TEXT NOT NULL,
    symbol TEXT NOT NULL,
    side TEXT NOT NULL,
    strategy_id TEXT NOT NULL,
    regime TEXT NOT NULL,
    entry_price TEXT NOT NULL,
    final_exit_price TEXT NOT NULL,
    quantity TEXT NOT NULL,
    leverage TEXT NOT NULL,
    tp_source TEXT NOT NULL,
    exit_reason TEXT NOT NULL,
    gross_pnl TEXT NOT NULL,
    fees TEXT NOT NULL,
    funding TEXT NOT NULL,
    slippage_cost TEXT NOT NULL,
    net_pnl TEXT NOT NULL,
    net_pnl_pct TEXT NOT NULL,
    r_multiple TEXT NOT NULL,
    mfe_r TEXT NOT NULL,
    mae_r TEXT NOT NULL,
    duration_secs INTEGER NOT NULL,
    partial_summary TEXT NOT NULL,
    attribution_json TEXT NOT NULL,
    opened_at TEXT NOT NULL,
    closed_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_trades_closed_at ON trades(closed_at);
CREATE INDEX IF NOT EXISTS idx_trades_strategy ON trades(strategy_id, regime);

CREATE TABLE IF NOT EXISTS predictions (
    prediction_id TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    strategy_id TEXT,
    regime TEXT NOT NULL,
    predicted_direction TEXT NOT NULL,
    p_bullish REAL NOT NULL,
    p_sideways REAL NOT NULL,
    p_bearish REAL NOT NULL,
    confidence REAL NOT NULL,
    uncertainty REAL NOT NULL,
    horizon_secs INTEGER NOT NULL,
    entry_ref_price TEXT NOT NULL,
    created_at TEXT NOT NULL,
    resolved_at TEXT,
    actual_outcome TEXT,
    brier_score REAL,
    realized_r REAL
);

CREATE INDEX IF NOT EXISTS idx_predictions_unresolved ON predictions(resolved_at);

CREATE TABLE IF NOT EXISTS decision_logs (
    decision_id TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    action TEXT NOT NULL,
    reason_code TEXT NOT NULL,
    explanation TEXT NOT NULL,
    evidence_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_decision_logs_created ON decision_logs(created_at);

CREATE TABLE IF NOT EXISTS counterfactuals (
    cf_id TEXT PRIMARY KEY,
    trade_id TEXT NOT NULL,
    symbol TEXT NOT NULL,
    actual_net_r REAL NOT NULL,
    tp1_full_r REAL NOT NULL,
    tp2_full_r REAL NOT NULL,
    trailing_only_r REAL NOT NULL,
    hold_tp3_r REAL NOT NULL,
    no_trade_r REAL NOT NULL,
    best_alternative TEXT NOT NULL,
    regret_r REAL NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS strategy_registry (
    strategy_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    state TEXT NOT NULL,
    allowed_regimes_json TEXT NOT NULL,
    params_json TEXT NOT NULL,
    oos_expectancy_r REAL,
    oos_profit_factor REAL,
    oos_max_drawdown_pct REAL,
    shadow_trades INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (strategy_id, version)
);

CREATE TABLE IF NOT EXISTS strategy_proposals (
    proposal_id TEXT PRIMARY KEY,
    strategy_id TEXT NOT NULL,
    target_version INTEGER NOT NULL,
    requested_by TEXT NOT NULL,
    rationale TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    reviewed_at TEXT
);

CREATE TABLE IF NOT EXISTS notifications (
    notification_id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    symbol TEXT NOT NULL,
    position_id TEXT,
    body TEXT NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS api_audit_logs (
    audit_id TEXT PRIMARY KEY,
    token_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    method TEXT NOT NULL,
    path TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    latency_ms INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_created ON api_audit_logs(created_at);

CREATE TABLE IF NOT EXISTS research_runs (
    run_id TEXT PRIMARY KEY,
    symbol TEXT NOT NULL,
    data_source TEXT NOT NULL,
    bars_loaded INTEGER NOT NULL,
    folds INTEGER NOT NULL,
    total_oos_trades INTEGER NOT NULL,
    oos_expectancy_r REAL NOT NULL,
    deflated_sharpe REAL NOT NULL,
    max_drawdown_pct REAL NOT NULL,
    verdict TEXT NOT NULL,
    summary_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_research_runs_created ON research_runs(created_at);
