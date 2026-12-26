//! What the phone app shows on top of `pulse`: a light beat every second, the
//! prices of the whole market, and a deeper look inside the engine. Everything
//! here only reads, takes no scan or guardian lock, and never places orders.

use crate::observatory::LiveEventFeedItem;
use crate::EngineRuntime;
use capital_management::{resolve_capital_profile, AdaptiveCapitalProfile};
use chrono::{DateTime, Utc};
use domain::{MarketRegime, OperationalMode, Side, Symbol};
use momentum::trend::TrendConfig;
use observability::MetricsSnapshot;
use opportunity::MarketBreadthContext;
use persistence::StoredNotification;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use self_healing::HealingActionRecord;
use serde::Serialize;
use std::sync::atomic::Ordering;
use uuid::Uuid;

/// Small enough to send every second. Never touches the database.
#[derive(Debug, Clone, Serialize)]
pub struct Beat {
    pub server_time_utc: DateTime<Utc>,
    /// Ranker phase and how many pairs have their latest hour; absent without it.
    pub phase: Option<&'static str>,
    pub pairs_total: usize,
    pub pairs_ready: usize,
    pub ranked_hour: Option<DateTime<Utc>>,
    /// The last finished look at the market.
    pub scan: Option<BeatScan>,
    /// Start of the newest look, also while it is still running.
    pub scan_started_at: Option<DateTime<Utc>>,
    pub guardian_at: Option<DateTime<Utc>>,
    /// Counters since the start; the app shows how fast they grow.
    pub market_events: u64,
    pub guardian_wakeups: u64,
    pub ws_connected: bool,
    pub streams: usize,
    pub weight_used: u32,
    pub weight_max: u32,
    pub latency_ms: u64,
    pub operational_mode: OperationalMode,
    pub equity_usdt: Decimal,
    pub unrealized_usdt: Decimal,
    pub positions: Vec<BeatPosition>,
    /// Newest price of every pair with a live stream.
    pub prices: Vec<(Symbol, Decimal)>,
    /// Log lines written after the sequence number the caller last saw.
    pub news: Vec<LiveEventFeedItem>,
    pub feed_seq: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BeatScan {
    pub id: u64,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub tickers: usize,
    pub candidates: usize,
    pub deep: usize,
    pub evaluated: usize,
    pub entries: usize,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BeatPosition {
    pub position_id: Uuid,
    pub mark_price: Decimal,
    pub unrealized_pnl_usdt: Decimal,
    pub unrealized_r: Decimal,
    pub active_sl: Decimal,
    pub stop_on_exchange: bool,
}

/// `[pair, last price, 24h change in %, 24h volume in USDT]` for every pair.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MarketView {
    pub at: Option<DateTime<Utc>>,
    pub pairs: Vec<(Symbol, Decimal, f64, f64)>,
}

/// The deeper look. Reads the database, so the app asks for it every ten
/// seconds and only while it is on the screen, not with every beat.
#[derive(Debug, Clone, Serialize)]
pub struct InsideView {
    pub server_time_utc: DateTime<Utc>,
    pub funnel: Option<FunnelView>,
    pub breadth: MarketBreadthContext,
    /// Pairs looked at in the last cycle and where each one stopped.
    pub looked: Vec<LookedView>,
    /// Newest first.
    pub scans: Vec<BeatScan>,
    /// What the entry rule says right now about every pair the ranker chose.
    pub verdicts: Vec<(Symbol, &'static str)>,
    pub decisions: Vec<DecisionView>,
    pub orders: Vec<OrderView>,
    pub check: Option<CheckView>,
    pub healing: Vec<HealingActionRecord>,
    pub notices: Vec<StoredNotification>,
    pub streams: Vec<StreamView>,
    pub capital: AdaptiveCapitalProfile,
    pub results: ResultsView,
    pub counters: MetricsSnapshot,
    pub machine: MachineView,
    pub rules: RulesView,
}

#[derive(Debug, Clone, Serialize)]
pub struct FunnelView {
    pub cycle_id: u64,
    pub started_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub tickers: usize,
    pub stable: usize,
    pub not_trading: usize,
    pub order_too_big: usize,
    pub low_volume: usize,
    pub flat: usize,
    pub blowoff: usize,
    pub candidates: usize,
    pub deep: usize,
    pub evaluated: usize,
    pub entries: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LookedView {
    pub symbol: Symbol,
    /// The gate it stopped at, e.g. `strategy`, `decision`, `risk`, `entered`.
    pub stage: String,
    pub side: Option<Side>,
    pub price: Option<f64>,
    pub regime: Option<MarketRegime>,
    pub code: Option<String>,
    pub detail: Option<String>,
    pub notional_usdt: Option<Decimal>,
    pub leverage: Option<Decimal>,
    pub risk_pct: Option<Decimal>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DecisionView {
    pub symbol: Symbol,
    pub action: String,
    pub code: String,
    pub detail: String,
    pub created_at: DateTime<Utc>,
}

/// An order without any of its identifiers.
#[derive(Debug, Clone, Serialize)]
pub struct OrderView {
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

/// The last comparison of the bot's own books with the exchange.
#[derive(Debug, Clone, Serialize)]
pub struct CheckView {
    pub executed_at: DateTime<Utc>,
    pub matched: bool,
    pub on_bot: usize,
    pub on_exchange: usize,
    pub sizes_fixed: usize,
    pub adopted: usize,
    pub closed: usize,
    pub stops_restored: usize,
    pub orders_canceled: usize,
    pub failures: usize,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StreamView {
    pub symbol: Symbol,
    pub price: Option<Decimal>,
    pub regime: Option<MarketRegime>,
    pub rsi: Option<f64>,
    pub spread_bps: Option<f64>,
    pub funding_bps: Option<f64>,
    /// -1 all sellers, +1 all buyers.
    pub pressure: Option<f64>,
    pub quarantined: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResultsView {
    pub profit_factor: Option<f64>,
    pub win_rate: f64,
    pub avg_r: f64,
    pub fees_usdt: Decimal,
    pub funding_usdt: Decimal,
}

#[derive(Debug, Clone, Serialize)]
pub struct MachineView {
    pub total_ram_mb: u64,
    pub used_ram_mb: u64,
    pub disk_free_gb: f64,
    pub pressure: resource_guardian::ResourcePressure,
    pub clock_drift_ms: i64,
    pub rest_refreshes_last_min: usize,
    pub started_at: DateTime<Utc>,
}

/// The settings the bot runs with that the app does not get elsewhere.
#[derive(Debug, Clone, Serialize)]
pub struct RulesView {
    pub scan_ms: u64,
    pub guardian_ms: u64,
    pub check_secs: u64,
    pub min_volume_usdt: Decimal,
    pub max_spread_bps: Decimal,
    pub taker_fee_bps: Decimal,
    pub stop_atr: f64,
    pub max_hold_secs: i64,
    pub max_signal_age_secs: i64,
    pub max_chase_atr: f64,
    pub trained_until: Option<String>,
    pub telegram: bool,
    pub webhook: bool,
}

fn at_ms(ms: i64) -> Option<DateTime<Utc>> {
    (ms > 0).then(|| DateTime::from_timestamp_millis(ms)).flatten()
}

impl EngineRuntime {
    /// `seen` is the last log sequence number the caller has; `None` skips the
    /// backlog.
    pub fn beat(&self, seen: Option<u64>) -> Beat {
        let now = Utc::now();
        let marks = self.collect_mark_prices();
        let (snapshot, mut positions) = {
            let book = self.portfolio.read().unwrap();
            let open: Vec<_> = book.open_positions.values().cloned().collect();
            (book.snapshot(&marks), open)
        };
        positions.sort_by_key(|p| p.opened_at);
        let ranking = self.trend_ranker.get().map(|r| r.progress(now));
        let subscribed = self.ws_subscribed_symbols();
        let prices = subscribed
            .iter()
            .map(|s| Symbol::new(s.clone()))
            .filter_map(|s| marks.get(&s).map(|p| (s, *p)))
            .collect();
        let feed_seq = self.feed_seq.load(Ordering::Relaxed);
        let news = match seen {
            Some(seen) if seen < feed_seq => {
                self.live_feed.read().unwrap().iter().filter(|f| f.seq > seen).cloned().collect()
            }
            _ => Vec::new(),
        };
        Beat {
            server_time_utc: now,
            phase: ranking.map(|r| r.phase),
            pairs_total: ranking.map_or(0, |r| r.total),
            pairs_ready: ranking.map_or(0, |r| r.ready),
            ranked_hour: ranking.and_then(|r| r.ranked_hour),
            scan: self.recent_cycles.read().unwrap().back().map(scan_of),
            scan_started_at: at_ms(self.last_scan_cycle_ms.load(Ordering::Relaxed)),
            guardian_at: at_ms(self.last_guardian_tick_ms.load(Ordering::Relaxed)),
            market_events: self.metrics.market_events_processed.load(Ordering::Relaxed),
            guardian_wakeups: self.ws_fast_path_wakeups.load(Ordering::Relaxed),
            ws_connected: self.is_ws_connected(),
            streams: subscribed.len(),
            weight_used: self.exchange.rate_limit_used_weight(),
            weight_max: self.config.exchange.max_weight_per_minute,
            latency_ms: self.exchange.last_latency_ms(),
            operational_mode: self.risk.read().unwrap().mode(),
            equity_usdt: snapshot.equity_usdt,
            unrealized_usdt: snapshot.total_unrealized_pnl,
            positions: positions
                .iter()
                .map(|p| {
                    let mark = marks.get(&p.symbol).copied().unwrap_or(p.entry_price);
                    BeatPosition {
                        position_id: p.position_id,
                        mark_price: mark,
                        unrealized_pnl_usdt: p.unrealized_pnl(mark).round_dp(4),
                        unrealized_r: p.unrealized_r(mark).round_dp(2),
                        active_sl: p.active_sl,
                        stop_on_exchange: p.exchange_sl_order_id.is_some(),
                    }
                })
                .collect(),
            prices,
            news,
            feed_seq,
        }
    }

    /// When the prices of [`Self::market_view`] were read; changes about every
    /// 25 seconds.
    pub fn market_view_at(&self) -> Option<DateTime<Utc>> {
        self.cached_tickers_24h.read().unwrap().as_ref().map(|(at, _)| *at)
    }

    pub fn market_view(&self) -> MarketView {
        let ranked = self.trend_ranker.get().map(|r| r.pairs()).filter(|p| !p.is_empty());
        let guard = self.cached_tickers_24h.read().unwrap();
        let Some((at, tickers)) = guard.as_ref() else { return MarketView::default() };
        let pairs = tickers
            .iter()
            .filter(|t| match &ranked {
                Some(all) => all.contains(&t.symbol),
                None => t.symbol.as_str().ends_with("USDT"),
            })
            .map(|t| (t.symbol.clone(), t.last_price, t.price_change_pct_24h, t.quote_volume_24h.to_f64().unwrap_or(0.0)))
            .collect();
        MarketView { at: Some(*at), pairs }
    }

    pub fn inside_view(&self) -> InsideView {
        let now = Utc::now();
        let cycle = self.latest_cycle.read().unwrap().clone();
        let health = self.system_health();
        let results = self.performance_summary();
        let (equity, held) = {
            let book = self.portfolio.read().unwrap();
            (book.equity_usdt, book.open_positions.keys().cloned().collect::<Vec<_>>())
        };
        let looked = cycle.iter().flat_map(|c| &c.evaluations).filter(|e| e.source == "organic");
        let trend = TrendConfig::default();
        let ex = &self.config.exchange;
        InsideView {
            server_time_utc: now,
            funnel: cycle.as_ref().map(|c| FunnelView {
                cycle_id: c.cycle_id,
                started_at: c.started_at,
                duration_ms: c.duration_ms,
                tickers: c.funnel.total_tickers_fetched,
                stable: c.funnel.excluded_stable_or_fiat,
                not_trading: c.funnel.excluded_non_trading,
                order_too_big: c.funnel.excluded_unaffordable_notional,
                low_volume: c.funnel.excluded_low_volume_or_invalid,
                flat: c.funnel.excluded_dead_or_flat,
                blowoff: c.funnel.excluded_blowoff,
                candidates: c.funnel.candidates_selected,
                deep: c.funnel.deep_pool_count,
                evaluated: c.evaluations.len(),
                entries: c.entries_executed,
            }),
            breadth: self.last_breadth.read().unwrap().clone(),
            looked: looked
                .map(|e| LookedView {
                    symbol: e.symbol.clone(),
                    stage: e.terminal_stage.clone(),
                    side: e.preferred_side,
                    price: e.last_price,
                    regime: e.regime,
                    code: e.decision_reason_code.clone(),
                    // The last gate that spoke is the one that stopped it.
                    detail: [&e.execution_outcome, &e.risk_rejection_reason, &e.decision_explanation, &e.timing_reason, &e.freshness_note]
                        .into_iter()
                        .find_map(Clone::clone),
                    notional_usdt: e.sizing_notional_usdt,
                    leverage: e.sizing_leverage,
                    risk_pct: e.sizing_risk_pct,
                })
                .collect(),
            scans: self.recent_cycles.read().unwrap().iter().rev().map(scan_of).collect(),
            verdicts: self.chosen_verdicts(now),
            decisions: self
                .store
                .list_recent_decisions(None, 40)
                .unwrap_or_default()
                .into_iter()
                .map(|d| DecisionView {
                    symbol: d.symbol,
                    action: d.action,
                    code: d.reason_code,
                    detail: d.explanation,
                    created_at: d.created_at,
                })
                .collect(),
            orders: self
                .store
                .list_recent_orders(40)
                .unwrap_or_default()
                .into_iter()
                .map(|o| OrderView {
                    position_id: o.position_id,
                    symbol: o.symbol,
                    side: o.side,
                    order_type: o.order_type,
                    reduce_only: o.reduce_only,
                    price: o.price,
                    stop_price: o.stop_price,
                    quantity: o.quantity,
                    filled_quantity: o.filled_quantity,
                    avg_fill_price: o.avg_fill_price,
                    fee: o.fee,
                    status: o.status,
                    created_at: o.created_at,
                    updated_at: o.updated_at,
                })
                .collect(),
            check: self.last_reconciliation.read().unwrap().as_ref().map(|r| CheckView {
                executed_at: r.executed_at,
                matched: r.reconciled,
                on_bot: r.local_positions_loaded,
                on_exchange: r.exchange_positions_found,
                sizes_fixed: r.quantity_mismatches_fixed,
                adopted: r.orphan_exchange_positions_adopted,
                closed: r.stale_local_positions_closed,
                stops_restored: r.missing_sl_restored,
                orders_canceled: r.duplicate_orders_canceled + r.unknown_entry_orders_canceled,
                failures: r.failures,
                actions: r.actions.iter().take(12).cloned().collect(),
            }),
            healing: self.self_healing.read().unwrap().recent_actions().iter().rev().take(20).cloned().collect(),
            notices: self.recent_notifications(30),
            streams: self.stream_views(&held),
            capital: resolve_capital_profile(equity, &self.config.risk),
            results: ResultsView {
                profit_factor: results.profit_factor,
                win_rate: results.win_rate,
                avg_r: results.avg_r_multiple,
                fees_usdt: results.total_fees_usdt,
                funding_usdt: results.total_funding_usdt,
            },
            machine: MachineView {
                total_ram_mb: health.resources.total_ram_mb,
                used_ram_mb: health.resources.used_ram_mb,
                disk_free_gb: health.resources.disk_free_gb,
                pressure: health.resources.pressure,
                clock_drift_ms: self.market_data.read().unwrap().clock_drift_ms(),
                rest_refreshes_last_min: self.rest_refreshes_last_min(),
                started_at: self.started_at,
            },
            counters: health.metrics,
            rules: RulesView {
                scan_ms: self.config.engine.scan_interval_ms,
                guardian_ms: self.config.engine.position_guardian_interval_ms,
                check_secs: self.config.engine.reconciliation_interval_secs,
                min_volume_usdt: self.config.scanner.min_24h_quote_volume_usdt,
                max_spread_bps: self.config.scanner.max_spread_bps,
                taker_fee_bps: ex.taker_fee_bps,
                stop_atr: trend.stop_atr,
                max_hold_secs: trend.max_hold_secs,
                max_signal_age_secs: trend.max_signal_age_ms / 1000,
                max_chase_atr: trend.max_chase_atr,
                trained_until: self.trend_ranker.get().map(|r| r.trained_until().to_string()),
                telegram: self.notifications.telegram_configured(),
                webhook: self.notifications.webhook_configured(),
            },
        }
    }

    /// The same questions `collect_trend_signals` asks, without acting on them.
    fn chosen_verdicts(&self, now: DateTime<Utc>) -> Vec<(Symbol, &'static str)> {
        let Some(ranked) = self.trend_ranker.get().and_then(|r| r.current(now)) else { return Vec::new() };
        let marks = self.collect_mark_prices();
        let lane = self.trend_lane.read().unwrap().clone();
        let taken = self.trend_taken.read().unwrap().clone();
        let tickers = self.cached_tickers_24h.read().unwrap();
        let ticker = |s: &Symbol| {
            tickers.as_ref().and_then(|(_, all)| all.iter().find(|t| t.symbol == *s)).map(|t| t.last_price)
        };
        let mut out: Vec<(Symbol, &'static str)> = ranked
            .iter()
            .filter(|(_, s)| s.selected())
            .map(|(sym, s)| {
                let price = marks.get(sym).copied().or_else(|| ticker(sym)).and_then(|p| p.to_f64()).unwrap_or(0.0);
                let verdict = if taken.get(sym) == Some(&s.cand.close_ms) {
                    "TREND_ALREADY_TAKEN"
                } else if !lane.contains(sym) {
                    "NOT_TRADABLE_HERE"
                } else {
                    match momentum::ranker::to_signal(s, price, now.timestamp_millis(), &TrendConfig::default()) {
                        Ok(_) => "READY",
                        Err(r) => r.as_str(),
                    }
                };
                (sym.clone(), verdict)
            })
            .collect();
        out.sort_by(|a, b| ranked[&b.0].score.total_cmp(&ranked[&a.0].score));
        out
    }

    /// Pairs with a live stream: held ones first, then the freshest.
    fn stream_views(&self, held: &[Symbol]) -> Vec<StreamView> {
        let mut out: Vec<StreamView> = {
            let md = self.market_data.read().unwrap();
            self.ws_subscribed_symbols()
                .into_iter()
                .map(Symbol::new)
                .filter_map(|s| {
                    let st = md.get(&s)?;
                    Some(StreamView {
                        price: st.latest_price(),
                        regime: None,
                        rsi: None,
                        spread_bps: None,
                        funding_bps: None,
                        pressure: None,
                        quarantined: st.quarantined.then(|| st.quarantine_reason.clone().unwrap_or_default()),
                        updated_at: st.last_update_utc,
                        symbol: s,
                    })
                })
                .collect()
        };
        out.sort_by_key(|s| (!held.contains(&s.symbol), std::cmp::Reverse(s.updated_at)));
        out.truncate(24);
        for s in &mut out {
            let Ok(a) = self.analyze_symbol(&s.symbol) else { continue };
            s.regime = Some(a.regime.regime);
            s.rsi = Some(a.structure.rsi_14);
            s.spread_bps = Some(a.liquidity.spread_bps);
            s.funding_bps = Some(a.derivatives.funding_rate_bps);
            s.pressure = Some(a.order_flow.aggression_imbalance);
        }
        out
    }
}

fn scan_of(c: &crate::observatory::PipelineCycleSummary) -> BeatScan {
    BeatScan {
        id: c.cycle_id,
        started_at: c.started_at,
        duration_ms: c.duration_ms,
        tickers: c.total_tickers,
        candidates: c.candidates_selected,
        deep: c.deep_pool_count,
        evaluated: c.evaluated_count,
        entries: c.entries_executed,
        paused: c.paused_by_resource_guardian,
    }
}
