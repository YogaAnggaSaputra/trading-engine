use chrono::{DateTime, Duration, Utc};
use domain::Symbol;
use std::collections::{BTreeMap, BTreeSet};

/// Safe upper bound on concurrently subscribed symbols per combined Binance Futures WebSocket
/// (100 symbols × 6 streams = 600 streams, well inside Binance's 1024-stream/connection limit).
pub const MAX_DYNAMIC_WS_SYMBOLS: usize = 100;

/// Grace period (5 minutes) before unsubscribing a symbol that left the deep-scan pool.
/// Prevents subscribe/unsubscribe churn across consecutive scan cycles.
pub const WS_UNSUBSCRIBE_GRACE_SECS: i64 = 300;

/// Exact 6 Binance Futures streams maintained per dynamically subscribed symbol.
pub fn streams_for_symbol(symbol: &str) -> Vec<String> {
    let lower = symbol.to_lowercase();
    vec![
        format!("{lower}@aggTrade"),
        format!("{lower}@depth20@500ms"),
        format!("{lower}@forceOrder"),
        format!("{lower}@kline_5m"),
        format!("{lower}@kline_1h"),
        format!("{lower}@markPrice@1s"),
    ]
}

#[derive(Debug, Clone)]
struct WsSymbolEntry {
    subscribed_at: DateTime<Utc>,
    last_in_pool_at: DateTime<Utc>,
    departed_pool_at: Option<DateTime<Utc>>,
    /// Lower rank = higher priority (`0` = permanently pinned open position / BTCUSDT / watchlist).
    last_rank: usize,
}

/// Deterministic delta emitted by `DynamicWsPoolManager::reconcile`.
#[derive(Debug, Clone, Default)]
pub struct WsPoolReconcileResult {
    /// Newly subscribed `(symbol, reason)` pairs.
    pub subscribed: Vec<(String, String)>,
    /// Unsubscribed `(symbol, reason)` pairs.
    pub unsubscribed: Vec<(String, String)>,
    pub total_subscribed: usize,
    pub in_grace_count: usize,
}

/// Deterministic Dynamic WebSocket Subscription Pool Manager:
/// - Pins `BTCUSDT` (benchmark for shock & cross-asset correlation), all open positions
///   (NEVER unsubscribed), active `PullbackWatchlist` setups, and any operator-configured universe.
/// - Dynamically subscribes deep-scan candidates up to `max_symbols` (default 100 = 600 streams).
/// - Retains departed candidates for a 5-minute grace period (`WS_UNSUBSCRIBE_GRACE_SECS`) to stop churn.
/// - Under capacity pressure (`len == max_symbols`), evicts oldest grace-period symbols first,
///   then lower-ranked non-pinned candidates, and NEVER evicts pinned / open-position symbols.
#[derive(Debug, Clone)]
pub struct DynamicWsPoolManager {
    max_symbols: usize,
    grace_period: Duration,
    entries: BTreeMap<String, WsSymbolEntry>,
}

impl Default for DynamicWsPoolManager {
    fn default() -> Self {
        Self::new(MAX_DYNAMIC_WS_SYMBOLS, WS_UNSUBSCRIBE_GRACE_SECS)
    }
}

impl DynamicWsPoolManager {
    pub fn new(max_symbols: usize, grace_secs: i64) -> Self {
        Self {
            max_symbols: max_symbols.clamp(1, MAX_DYNAMIC_WS_SYMBOLS),
            grace_period: Duration::seconds(grace_secs.max(0)),
            entries: BTreeMap::new(),
        }
    }

    pub fn max_symbols(&self) -> usize {
        self.max_symbols
    }

    pub fn is_subscribed(&self, symbol: &str) -> bool {
        self.entries.contains_key(&symbol.to_uppercase())
    }

    pub fn subscribed_symbols(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    pub fn subscribed_count(&self) -> usize {
        self.entries.len()
    }

    pub fn grace_count(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.departed_pool_at.is_some())
            .count()
    }

    /// Returns `true` if `symbol` is currently active in the deep-scan pool (rank > 0, not in grace).
    pub fn is_active_deep_scan(&self, symbol: &str) -> bool {
        self.entries
            .get(&symbol.to_uppercase())
            .map(|e| e.last_rank > 0 && e.departed_pool_at.is_none())
            .unwrap_or(false)
    }

    /// Removes a single symbol without disturbing any other symbol's grace timer or pool configuration.
    pub fn remove_symbol(&mut self, symbol: &str) -> bool {
        self.entries.remove(&symbol.to_uppercase()).is_some()
    }

    /// Directly registers an already-subscribed bootstrap symbol (e.g. startup `BTCUSDT` / open positions).
    pub fn seed_subscribed(&mut self, symbol: &str, now: DateTime<Utc>) {
        let key = symbol.to_uppercase();
        self.entries.entry(key).or_insert(WsSymbolEntry {
            subscribed_at: now,
            last_in_pool_at: now,
            departed_pool_at: None,
            last_rank: 0,
        });
    }

    /// Reconciles active WS subscriptions against the latest ranked deep-scan pool and pinned sets.
    pub fn reconcile(
        &mut self,
        deep_pool_ranked: &[Symbol],
        open_positions: &BTreeSet<String>,
        watchlist: &BTreeSet<String>,
        configured_universe: &BTreeSet<String>,
        now: DateTime<Utc>,
    ) -> WsPoolReconcileResult {
        let mut res = WsPoolReconcileResult::default();

        // 1. Build immutable pinned map (`symbol -> pin_reason`) that MUST NEVER be unsubscribed.
        let mut pinned: BTreeMap<String, &'static str> = BTreeMap::new();
        pinned.insert("BTCUSDT".to_string(), "btc_benchmark");
        for s in configured_universe.iter().take(10) {
            pinned
                .entry(s.to_uppercase())
                .or_insert("configured_universe");
        }
        for s in watchlist {
            pinned
                .entry(s.to_uppercase())
                .or_insert("pullback_watchlist");
        }
        // Open positions get highest semantic priority label
        for s in open_positions {
            pinned.insert(s.to_uppercase(), "open_position");
        }

        // 2. Build deduplicated ranked deep-scan targets (1-based rank).
        let mut ranked_targets: Vec<(String, usize)> = Vec::with_capacity(deep_pool_ranked.len());
        let mut ranked_set: BTreeSet<String> = BTreeSet::new();
        for (idx, sym) in deep_pool_ranked.iter().enumerate() {
            let key = sym.as_str().to_uppercase();
            if ranked_set.insert(key.clone()) {
                ranked_targets.push((key, idx + 1));
            }
        }

        // 3. Ensure every pinned symbol is subscribed (NEVER dropped even if cap is full!).
        for (sym_s, pin_reason) in &pinned {
            if let Some(entry) = self.entries.get_mut(sym_s) {
                entry.last_in_pool_at = now;
                entry.departed_pool_at = None;
                entry.last_rank = 0;
            } else {
                // If already at cap, evict one non-pinned symbol (prefer oldest grace, then worst rank)
                if self.entries.len() >= self.max_symbols {
                    if let Some(victim) = self.pick_eviction_victim(&pinned, None) {
                        self.entries.remove(&victim);
                        res.unsubscribed.push((
                            victim,
                            format!("capacity_cap_{}_evicted_for_pinned_{sym_s}", self.max_symbols),
                        ));
                    }
                }
                self.entries.insert(
                    sym_s.clone(),
                    WsSymbolEntry {
                        subscribed_at: now,
                        last_in_pool_at: now,
                        departed_pool_at: None,
                        last_rank: 0,
                    },
                );
                res.subscribed.push((sym_s.clone(), (*pin_reason).to_string()));
            }
        }

        // 4. Refresh currently active deep-scan symbols & collect newly entering candidates.
        let mut new_candidates: Vec<(String, usize)> = Vec::new();
        for (sym_s, rank) in &ranked_targets {
            if pinned.contains_key(sym_s) {
                continue;
            }
            if let Some(entry) = self.entries.get_mut(sym_s) {
                entry.last_in_pool_at = now;
                entry.departed_pool_at = None; // Returned inside grace period -> cancel expiry!
                entry.last_rank = *rank;
            } else {
                new_candidates.push((sym_s.clone(), *rank));
            }
        }

        // 5. Mark departed non-pinned symbols with grace timestamp; expire ONLY after >= 5 minutes!
        let mut expired: Vec<String> = Vec::new();
        for (sym_s, entry) in &mut self.entries {
            if pinned.contains_key(sym_s) || ranked_set.contains(sym_s) {
                continue;
            }
            match entry.departed_pool_at {
                None => {
                    entry.departed_pool_at = Some(now);
                }
                Some(departed_at) => {
                    if now - departed_at >= self.grace_period {
                        expired.push(sym_s.clone());
                    }
                }
            }
        }
        for sym_s in expired {
            self.entries.remove(&sym_s);
            res.unsubscribed.push((
                sym_s,
                format!("grace_period_expired_{}s", self.grace_period.num_seconds()),
            ));
        }

        // 6. Admit new deep-scan candidates in strict rank order respecting `max_symbols` cap.
        for (sym_s, rank) in new_candidates {
            if self.entries.len() < self.max_symbols {
                self.entries.insert(
                    sym_s.clone(),
                    WsSymbolEntry {
                        subscribed_at: now,
                        last_in_pool_at: now,
                        departed_pool_at: None,
                        last_rank: rank,
                    },
                );
                res.subscribed
                    .push((sym_s, format!("deep_scan_rank_{rank}")));
            } else if let Some(victim) = self.pick_eviction_victim(&pinned, Some(rank)) {
                self.entries.remove(&victim);
                res.unsubscribed.push((
                    victim,
                    format!("capacity_cap_{}_evicted_for_{sym_s}_rank_{rank}", self.max_symbols),
                ));
                self.entries.insert(
                    sym_s.clone(),
                    WsSymbolEntry {
                        subscribed_at: now,
                        last_in_pool_at: now,
                        departed_pool_at: None,
                        last_rank: rank,
                    },
                );
                res.subscribed
                    .push((sym_s, format!("deep_scan_rank_{rank}")));
            }
        }

        res.total_subscribed = self.entries.len();
        res.in_grace_count = self.grace_count();
        res
    }

    /// Selects the lowest-priority evictable non-pinned symbol when at capacity:
    /// 1. First evicts the oldest grace-period symbol (`departed_pool_at.is_some()`).
    /// 2. Otherwise evicts the worst-ranked active non-pinned symbol ONLY IF `incoming_rank`
    ///    is `None` (making room for a pinned open position!) or strictly better (`victim_rank > incoming_rank`).
    fn pick_eviction_victim(
        &self,
        pinned: &BTreeMap<String, &'static str>,
        incoming_rank: Option<usize>,
    ) -> Option<String> {
        // Priority 1: oldest grace-period symbol (not in current deep-scan pool)
        if let Some((sym, _)) = self
            .entries
            .iter()
            .filter(|(k, e)| !pinned.contains_key(*k) && e.departed_pool_at.is_some())
            .min_by_key(|(_, e)| (e.departed_pool_at.unwrap(), e.subscribed_at))
        {
            return Some(sym.clone());
        }
        // Priority 2: worst-ranked active non-pinned symbol
        let worst = self
            .entries
            .iter()
            .filter(|(k, _)| !pinned.contains_key(*k))
            .max_by_key(|(_, e)| (e.last_rank, std::cmp::Reverse(e.last_in_pool_at)));
        match (worst, incoming_rank) {
            (Some((sym, _)), None) => Some(sym.clone()),
            (Some((sym, entry)), Some(inc_rank)) if entry.last_rank > inc_rank => Some(sym.clone()),
            _ => None,
        }
    }
}
