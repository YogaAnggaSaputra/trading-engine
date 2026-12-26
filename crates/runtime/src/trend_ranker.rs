//! Keeps the market history the learned ranker needs and ranks each closed hour
//! once (docs/BACKTEST-RUN16-RANKER.md). Reads public market data only: the
//! source can be the real exchange while orders go to a demo exchange, whose
//! volumes are not real. Never places orders.

use chrono::{DateTime, Utc};
use domain::{Candle, ContractStatus, DomainError, Symbol, Timeframe};
use exchange_adapter::ExchangeAdapter;
use futures_util::StreamExt;
use momentum::ranker::{candidates, place, Fact, HourBar, Model, Place, Scored, DAY_MS, HISTORY_BARS, HOUR_MS};
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tracing::{info, warn};

/// The exchange needs a moment to finalize the closed bar.
const SETTLE_MS: i64 = 3_000;
const MAX_TRIES: u8 = 3;
const PARALLEL: usize = 8;
/// Candidates of 30 days are compared, each with the breadth of the day before it.
const LOOKBACK_MS: i64 = 31 * DAY_MS;
/// Binance allows 500 funding-history calls per 5 minutes and address.
const FUNDING_CALLS: usize = 350;
const FUNDING_WINDOW_MS: i64 = 300_000;

type Funding = HashMap<Symbol, (i64, Vec<(i64, f64)>)>;

#[derive(Default)]
struct State {
    pairs: (i64, Vec<Symbol>),
    bars: HashMap<Symbol, Vec<HourBar>>,
    /// Settled rates and the hour they were loaded for.
    funding: Funding,
    funding_calls: VecDeque<i64>,
    btc: Vec<(i64, f64)>,
    /// Failed loads of the current hour.
    tries: (i64, HashMap<Symbol, u8>),
    ranked: Option<(i64, HashMap<Symbol, Scored>)>,
    /// Every pair at the ranked hour, for the monitoring app.
    places: Vec<PairPlace>,
}

/// What the ranker is doing and what it chose last, for the monitoring app.
#[derive(Debug, Clone, Serialize)]
pub struct RankingView {
    /// `waiting`, `history`, `scoring` or `ranked` for the current hour.
    pub phase: &'static str,
    pub pairs_total: usize,
    pub pairs_ready: usize,
    /// The close that the numbers below belong to; it can be an earlier hour
    /// while the current one is still loading.
    pub ranked_hour: Option<DateTime<Utc>>,
    pub pairs: usize,
    /// Pairs with enough volume, and those of them outside their 96h range.
    pub liquid: usize,
    pub broke_out: usize,
    pub cut: Option<f64>,
    /// Best score first.
    pub candidates: Vec<RankedPair>,
}

/// The part of [`RankingView`] that is cheap enough to ask for every second.
#[derive(Debug, Clone, Copy)]
pub struct RankingProgress {
    pub phase: &'static str,
    pub total: usize,
    pub ready: usize,
    pub ranked_hour: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RankedPair {
    pub symbol: Symbol,
    pub side: domain::Side,
    pub score: f64,
    pub selected: bool,
    /// False when this account cannot trade the pair (contract or order size).
    pub tradable: bool,
    pub close: f64,
    pub move_atr: f64,
    pub volume_ratio: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PairPlace {
    pub symbol: Symbol,
    #[serde(flatten)]
    pub place: Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Nothing to do until the next hour closes.
    Done,
    /// More data is needed; call again shortly.
    Loading { pairs_left: usize },
}

pub struct TrendRanker {
    model: Model,
    source: Arc<dyn ExchangeAdapter>,
    /// Funding rates kept across restarts: a bot that restarts a few times in a
    /// row would otherwise use up the exchange's small budget for them.
    funding_file: Option<PathBuf>,
    state: RwLock<State>,
}

fn hour_of(now: DateTime<Utc>) -> i64 {
    now.timestamp_millis().div_euclid(HOUR_MS) * HOUR_MS
}

fn hour_bar(c: &Candle) -> HourBar {
    let f = |d: rust_decimal::Decimal| d.to_f64().unwrap_or(0.0);
    HourBar { t: c.open_time.timestamp_millis(), h: f(c.high), l: f(c.low), c: f(c.close), q: f(c.quote_volume) }
}

/// Adds bars closed by `hour`. Returns false when a gap would remain; the
/// history is then dropped so that the next call loads it in full.
fn merge(have: &mut Vec<HourBar>, new: &[Candle], hour: i64) -> bool {
    for b in new.iter().map(hour_bar).filter(|b| b.t + HOUR_MS <= hour) {
        match have.last() {
            Some(l) if b.t <= l.t => {}
            Some(l) if b.t != l.t + HOUR_MS && !have.is_empty() && new.len() < HISTORY_BARS / 2 => {
                have.clear();
                return false;
            }
            _ => have.push(b),
        }
    }
    let extra = have.len().saturating_sub(HISTORY_BARS);
    have.drain(..extra);
    true
}

/// True when the pair's own payment rhythm says one is due by `hour` but the
/// list does not have it yet. Times carry a few milliseconds of jitter.
fn settlement_missing(rates: &[(i64, f64)], hour: i64) -> bool {
    let slot = |t: i64| (t + HOUR_MS / 2).div_euclid(HOUR_MS);
    match rates {
        [.., a, b] => slot(b.0) + (slot(b.0) - slot(a.0)) <= slot(hour),
        _ => false,
    }
}

impl TrendRanker {
    pub fn new(source: Arc<dyn ExchangeAdapter>) -> Result<Self, DomainError> {
        Ok(Self::with_model(source, Model::builtin().map_err(DomainError::Validation)?))
    }

    /// For drills; the bot itself always uses the built-in model.
    pub fn with_model(source: Arc<dyn ExchangeAdapter>, model: Model) -> Self {
        Self { model, source, funding_file: None, state: RwLock::new(State::default()) }
    }

    /// Keeps the loaded funding rates in `file`. An unreadable file is ignored
    /// and written anew.
    pub fn keep_funding_in(mut self, file: PathBuf) -> Self {
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Funding>(&b).ok());
        self.state.get_mut().unwrap().funding = saved.unwrap_or_default();
        self.funding_file = Some(file);
        self
    }

    fn save_funding(&self) {
        let Some(file) = &self.funding_file else { return };
        let json = serde_json::to_vec(&self.state.read().unwrap().funding).unwrap_or_default();
        let tmp = file.with_extension("tmp");
        if let Err(e) = std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, file)) {
            warn!(error = %e, "Ranker could not save funding rates; a restart loads them again");
        }
    }

    /// Verdicts for the bar that closed at the start of the current hour.
    /// `None` until that hour has been ranked.
    pub fn current(&self, now: DateTime<Utc>) -> Option<HashMap<Symbol, Scored>> {
        let st = self.state.read().unwrap();
        st.ranked.as_ref().filter(|(h, _)| *h == hour_of(now)).map(|(_, m)| m.clone())
    }

    pub fn progress(&self, now: DateTime<Utc>) -> RankingProgress {
        let hour = hour_of(now);
        let st = self.state.read().unwrap();
        let ready = |s: &&Symbol| st.bars.get(*s).and_then(|b| b.last()).is_some_and(|b| b.t >= hour - HOUR_MS);
        let gave_up = |s: &&Symbol| st.tries.1.get(*s).copied().unwrap_or(0) >= MAX_TRIES;
        let started = st.pairs.0 == hour;
        let pairs_ready = if started { st.pairs.1.iter().filter(ready).count() } else { 0 };
        let phase = match &st.ranked {
            Some((h, _)) if *h == hour => "ranked",
            _ if !started => "waiting",
            _ if st.pairs.1.iter().any(|s| !ready(&s) && !gave_up(&s)) => "history",
            _ => "scoring",
        };
        RankingProgress {
            phase,
            total: st.pairs.1.len(),
            ready: pairs_ready,
            ranked_hour: st.ranked.as_ref().and_then(|(h, _)| DateTime::from_timestamp_millis(*h)),
        }
    }

    /// Read-only picture for the monitoring app. `tradable` answers for pairs
    /// that became candidates.
    pub fn view(&self, now: DateTime<Utc>, tradable: impl Fn(&Symbol) -> bool) -> RankingView {
        let at = self.progress(now);
        let st = self.state.read().unwrap();
        let mut candidates: Vec<RankedPair> = st
            .ranked
            .iter()
            .flat_map(|(_, m)| m)
            .map(|(s, r)| RankedPair {
                symbol: s.clone(),
                side: if r.cand.side > 0.0 { domain::Side::Long } else { domain::Side::Short },
                score: r.score,
                selected: r.selected(),
                tradable: tradable(s),
                close: r.cand.close,
                move_atr: r.cand.move_atr(),
                volume_ratio: r.cand.volume_ratio(),
            })
            .collect();
        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
        let liquid = st.places.iter().filter(|p| p.place.liquid);
        RankingView {
            phase: at.phase,
            pairs_total: at.total,
            pairs_ready: at.ready,
            ranked_hour: at.ranked_hour,
            pairs: st.places.len(),
            liquid: liquid.clone().count(),
            broke_out: liquid.filter(|p| p.place.broke_out()).count(),
            cut: st.ranked.as_ref().and_then(|(_, m)| m.values().next()?.cut),
            candidates,
        }
    }

    /// Why each candidate of the ranked hour got its score, strongest fact first.
    pub fn facts(&self) -> Vec<(Symbol, Vec<Fact>)> {
        let st = self.state.read().unwrap();
        let Some((_, ranked)) = &st.ranked else { return Vec::new() };
        let mut out: Vec<_> = ranked.iter().map(|(s, r)| (s.clone(), self.model.explain(r))).collect();
        out.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        out
    }

    /// The pairs that are looked at this hour.
    pub fn pairs(&self) -> std::collections::HashSet<Symbol> {
        self.state.read().unwrap().pairs.1.iter().cloned().collect()
    }

    /// The day the model's training data ends.
    pub fn trained_until(&self) -> &str {
        &self.model.trained_until
    }

    pub fn places(&self) -> Vec<PairPlace> {
        self.state.read().unwrap().places.clone()
    }

    /// The last `n` closed hourly bars of one pair.
    pub fn path(&self, sym: &Symbol, n: usize) -> Vec<HourBar> {
        let st = self.state.read().unwrap();
        st.bars.get(sym).map(|b| b[b.len().saturating_sub(n)..].to_vec()).unwrap_or_default()
    }

    /// Loads what is missing for the latest closed hour, then ranks it. Safe to
    /// call often: finished work is never repeated, and a pair that fails is
    /// tried at most `MAX_TRIES` times per hour.
    pub async fn step(&self, now: DateTime<Utc>) -> Result<Progress, DomainError> {
        let hour = hour_of(now);
        if self.state.read().unwrap().ranked.as_ref().is_some_and(|(h, _)| *h == hour) {
            return Ok(Progress::Done);
        }
        if now.timestamp_millis() - hour < SETTLE_MS {
            return Ok(Progress::Loading { pairs_left: 0 });
        }
        if self.state.read().unwrap().pairs.0 != hour {
            let pairs: Vec<Symbol> = self
                .source
                .fetch_contract_specs()
                .await?
                .into_iter()
                .filter(|s| {
                    s.status == ContractStatus::Trading
                        && !s.requires_tradfi_agreement
                        && s.symbol.as_str().ends_with("USDT")
                        && !opportunity::is_excluded_stable_or_fiat_pair(&s.symbol)
                })
                .map(|s| s.symbol)
                .collect();
            let mut st = self.state.write().unwrap();
            st.pairs = (hour, pairs);
            st.tries = (hour, HashMap::new());
        }
        let left = self.load_bars(hour).await;
        if left > 0 {
            return Ok(Progress::Loading { pairs_left: left });
        }
        let day = hour.div_euclid(DAY_MS) - 1;
        if self.state.read().unwrap().btc.last().is_none_or(|b| b.0 < day) {
            let c = self.source.fetch_candles(&Symbol::new("BTCUSDT"), Timeframe::D1, 90).await?;
            let btc: Vec<(i64, f64)> = c
                .iter()
                .map(|c| (c.open_time.timestamp_millis().div_euclid(DAY_MS), c.close.to_f64().unwrap_or(0.0)))
                .filter(|b| b.0 <= day)
                .collect();
            if btc.last().is_none_or(|b| b.0 < day) {
                return Err(DomainError::Exchange("BTC daily close not published yet".into()));
            }
            self.state.write().unwrap().btc = btc;
        }
        let calls = self.state.read().unwrap().funding_calls.len();
        let left = self.load_funding(hour, now.timestamp_millis()).await;
        if self.state.read().unwrap().funding_calls.len() != calls {
            self.save_funding();
        }
        if left > 0 {
            return Ok(Progress::Loading { pairs_left: left });
        }
        self.rank(hour);
        Ok(Progress::Done)
    }

    fn give_up_or_count(&self, sym: &Symbol) {
        *self.state.write().unwrap().tries.1.entry(sym.clone()).or_insert(0) += 1;
    }

    /// Returns how many pairs still need bars.
    async fn load_bars(&self, hour: i64) -> usize {
        let due: Vec<(Symbol, usize)> = {
            let st = self.state.read().unwrap();
            st.pairs
                .1
                .iter()
                .filter(|s| st.tries.1.get(*s).copied().unwrap_or(0) < MAX_TRIES)
                .filter_map(|s| match st.bars.get(s).and_then(|b| b.last()) {
                    Some(l) if l.t >= hour - HOUR_MS => None,
                    Some(l) if hour - l.t <= 90 * HOUR_MS => Some((s.clone(), ((hour - l.t) / HOUR_MS) as usize + 1)),
                    _ => Some((s.clone(), HISTORY_BARS)),
                })
                .collect()
        };
        let total = due.len();
        let mut results = futures_util::stream::iter(due.into_iter().map(|(sym, limit)| async move {
            let r = self.source.fetch_candles(&sym, Timeframe::H1, limit).await;
            (sym, r)
        }))
        .buffer_unordered(PARALLEL);
        let mut done = 0;
        while let Some((sym, r)) = results.next().await {
            match r {
                Ok(c) => {
                    let mut st = self.state.write().unwrap();
                    let bars = st.bars.entry(sym.clone()).or_default();
                    let whole = merge(bars, &c, hour);
                    let ready = whole && bars.last().is_some_and(|b| b.t >= hour - HOUR_MS);
                    drop(st);
                    if ready {
                        done += 1;
                    } else {
                        // Halted, delisted, or a gap that needs a full reload.
                        self.give_up_or_count(&sym);
                    }
                }
                // The minute's request budget is used up: continue next step.
                Err(DomainError::RateLimited { .. }) => return total - done,
                Err(e) => {
                    warn!(symbol = %sym, error = %e, "Ranker could not load hourly bars");
                    self.give_up_or_count(&sym);
                }
            }
        }
        let st = self.state.read().unwrap();
        st.pairs
            .1
            .iter()
            .filter(|s| {
                st.tries.1.get(*s).copied().unwrap_or(0) < MAX_TRIES
                    && st.bars.get(*s).and_then(|b| b.last()).is_none_or(|b| b.t < hour - HOUR_MS)
            })
            .count()
    }

    /// Funding is only needed for pairs that have a candidate. A pair whose
    /// rates cannot be loaded is left out of the ranking instead of being
    /// scored with a made-up zero.
    async fn load_funding(&self, hour: i64, now_ms: i64) -> usize {
        self.state.write().unwrap().funding_calls.retain(|t| *t >= now_ms - FUNDING_WINDOW_MS);
        let due: Vec<Symbol> = {
            let st = self.state.read().unwrap();
            let mut due: Vec<Symbol> = Vec::new();
            for s in &st.pairs.1 {
                if st.tries.1.get(s).copied().unwrap_or(0) >= MAX_TRIES {
                    continue;
                }
                let Some(bars) = st.bars.get(s) else { continue };
                let latest = candidates(s.as_str(), bars, &[], hour - LOOKBACK_MS).last().map(|c| c.close_ms);
                let loaded = st.funding.get(s).map(|f| f.0);
                if latest.is_some_and(|t| loaded.is_none_or(|l| l < t)) {
                    due.push(s.clone());
                }
            }
            due
        };
        let room = FUNDING_CALLS.saturating_sub(self.state.read().unwrap().funding_calls.len());
        let total = due.len();
        let mut results = futures_util::stream::iter(due.into_iter().take(room).map(|sym| async move {
            let r = self.source.fetch_funding_history(&sym, hour - LOOKBACK_MS - DAY_MS).await;
            (sym, r)
        }))
        .buffer_unordered(PARALLEL);
        let mut done = 0;
        while let Some((sym, r)) = results.next().await {
            self.state.write().unwrap().funding_calls.push_back(now_ms);
            match r {
                Ok(rates) => {
                    let rates: Vec<(i64, f64)> =
                        rates.iter().map(|(t, r)| (*t, r.to_f64().unwrap_or(0.0))).collect();
                    // A payment due at this very hour can take a moment to appear.
                    let complete = !settlement_missing(&rates, hour);
                    let loaded_for = if complete { hour } else { hour - HOUR_MS };
                    self.state.write().unwrap().funding.insert(sym.clone(), (loaded_for, rates));
                    if complete {
                        done += 1;
                    } else {
                        self.give_up_or_count(&sym);
                    }
                }
                Err(DomainError::RateLimited { .. }) => return total - done,
                Err(e) => {
                    warn!(symbol = %sym, error = %e, "Ranker could not load funding history");
                    self.give_up_or_count(&sym);
                    if self.state.read().unwrap().tries.1.get(&sym).copied().unwrap_or(0) >= MAX_TRIES {
                        done += 1;
                    }
                }
            }
        }
        total - done
    }

    fn rank(&self, hour: i64) {
        let st = self.state.read().unwrap();
        let all: Vec<_> = st
            .bars
            .iter()
            .filter_map(|(s, b)| Some((s, b, st.funding.get(s)?)))
            .flat_map(|(s, b, f)| candidates(s.as_str(), b, &f.1, hour - LOOKBACK_MS))
            .collect();
        let history = all.len();
        let now: HashMap<Symbol, Scored> = self
            .model
            .score_all(all, &st.btc)
            .into_iter()
            .filter(|s| s.cand.close_ms == hour)
            .map(|s| (Symbol::new(s.cand.symbol.clone()), s))
            .collect();
        let mut hits: Vec<String> = now
            .iter()
            .map(|(s, r)| {
                let side = if r.cand.side > 0.0 { "LONG" } else { "SHORT" };
                format!("{s}:{side}:{:.2}{}", r.score, if r.selected() { "*" } else { "" })
            })
            .collect();
        hits.sort();
        info!(
            hour = %DateTime::from_timestamp_millis(hour).unwrap_or_default(),
            pairs = st.bars.len(),
            candidates_31d = history,
            cut = now.values().next().and_then(|s| s.cut),
            candidates = ?hits,
            "Momentum ranked (* = selected)"
        );
        // Bars that end before this hour belong to halted or failed pairs.
        let mut places: Vec<PairPlace> = st
            .bars
            .iter()
            .filter(|(_, b)| b.last().is_some_and(|l| l.t + HOUR_MS == hour))
            .filter_map(|(s, b)| Some(PairPlace { symbol: s.clone(), place: place(b)? }))
            .collect();
        places.sort_by(|a, b| a.symbol.as_str().cmp(b.symbol.as_str()));
        drop(st);
        let mut st = self.state.write().unwrap();
        st.places = places;
        st.ranked = Some((hour, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn bar(t: i64) -> Candle {
        let at = DateTime::from_timestamp_millis(t).unwrap();
        let d = Decimal::from(100);
        Candle {
            symbol: Symbol::new("XUSDT"), timeframe: Timeframe::H1,
            open_time: at, close_time: at + chrono::Duration::hours(1),
            open: d, high: d, low: d, close: d, volume: d, quote_volume: d, trades: 1, is_closed: true,
        }
    }

    #[test]
    fn only_closed_bars_are_added_once_and_a_gap_forces_a_full_reload() {
        let h = |n: i64| 1_760_000_400_000 / HOUR_MS * HOUR_MS + n * HOUR_MS;
        let mut have = Vec::new();
        assert!(merge(&mut have, &[bar(h(0)), bar(h(1)), bar(h(2))], h(2)));
        assert_eq!(have.iter().map(|b| b.t).collect::<Vec<_>>(), [h(0), h(1)], "the running bar is left out");
        assert!(merge(&mut have, &[bar(h(1)), bar(h(2))], h(3)));
        assert_eq!(have.len(), 3);
        assert!(!merge(&mut have, &[bar(h(5))], h(6)));
        assert!(have.is_empty());
    }

    #[test]
    fn funding_survives_a_restart_and_a_broken_file_is_ignored() {
        let file = std::env::temp_dir().join(format!("qengine_funding_{}.json", uuid::Uuid::new_v4().simple()));
        let new = || {
            let paper = exchange_adapter::PaperExchangeAdapter::new(Decimal::ONE_HUNDRED, &["XUSDT".into()]);
            TrendRanker::new(Arc::new(paper)).unwrap().keep_funding_in(file.clone())
        };
        let first = new();
        first.state.write().unwrap().funding.insert(Symbol::new("XUSDT"), (7, vec![(1, -0.25)]));
        first.save_funding();
        assert_eq!(new().state.read().unwrap().funding[&Symbol::new("XUSDT")], (7, vec![(1, -0.25)]));
        std::fs::write(&file, b"{broken").unwrap();
        assert!(new().state.read().unwrap().funding.is_empty());
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn the_view_counts_how_the_field_narrows() {
        let paper = exchange_adapter::PaperExchangeAdapter::new(Decimal::ONE_HUNDRED, &["XUSDT".into()]);
        let r = TrendRanker::new(Arc::new(paper)).unwrap();
        let hour = 1_760_000_400_000 / HOUR_MS * HOUR_MS;
        let now = DateTime::from_timestamp_millis(hour + 5_000).unwrap();
        assert_eq!(r.view(now, |_| true).phase, "waiting");
        // 200 quiet bars between 99 and 101, then a last close given per pair.
        let bars = |close: f64, volume: f64| -> Vec<HourBar> {
            (0..200)
                .map(|i| {
                    let c = if i == 199 { close } else { 100.0 };
                    HourBar { t: hour - (200 - i) * HOUR_MS, h: 101.0f64.max(c), l: 99.0f64.min(c), c, q: volume }
                })
                .collect()
        };
        {
            let mut st = r.state.write().unwrap();
            for (s, b) in [
                ("UPUSDT", bars(103.0, 2e6)),
                ("DOWNUSDT", bars(98.0, 2e6)),
                ("INSIDEUSDT", bars(100.5, 2e6)),
                ("THINUSDT", bars(103.0, 1e3)),
            ] {
                st.pairs.1.push(Symbol::new(s));
                st.bars.insert(Symbol::new(s), b);
            }
            st.pairs.0 = hour;
        }
        assert_eq!(r.view(now, |_| true).phase, "scoring");
        r.rank(hour);
        let v = r.view(now, |_| true);
        assert_eq!((v.phase, v.pairs, v.liquid, v.broke_out), ("ranked", 4, 3, 2));
        let places = r.places();
        let up = places.iter().find(|p| p.symbol.as_str() == "UPUSDT").unwrap();
        assert!((up.place.in_range - 2.0).abs() < 1e-9 && (up.place.change_24h_pct - 3.0).abs() < 1e-9);
        assert_eq!(r.path(&Symbol::new("UPUSDT"), 3).len(), 3);
        // The next hour starts loading; the last result stays visible with its own hour.
        let next = r.view(now + chrono::Duration::hours(1), |_| true);
        assert_eq!((next.phase, next.pairs), ("waiting", 4));
        assert_eq!(next.ranked_hour.unwrap().timestamp_millis(), hour);
    }

    #[test]
    fn a_payment_due_this_hour_is_waited_for() {
        let h = |n: i64| n * HOUR_MS;
        let eight = [(h(480), 0.1), (h(488) + 3, 0.1)];
        assert!(!settlement_missing(&eight, h(495)));
        assert!(settlement_missing(&eight, h(496)));
        assert!(!settlement_missing(&[(h(480), 0.1), (h(488), 0.1), (h(496) + 2, 0.1)], h(496)));
        assert!(!settlement_missing(&[], h(496)));
    }
}
