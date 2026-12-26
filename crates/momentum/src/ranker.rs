//! Learned ranking of momentum breakouts (docs/BACKTEST-RUN16-RANKER.md).
//!
//! Every pair that breaks its 96h extreme becomes a candidate. A model trained
//! on past candidates scores it from 23 facts known at the close, and only
//! scores in the top tenth of the previous 30 days are traded. Pure code: no
//! network, no clock. The features are the ones the research tool exports;
//! `research/trend_stop replay` checks the two against each other.

use crate::trend::{TrendConfig, TrendReject, TrendSignal};
use domain::Side;
use serde::{Deserialize, Serialize};

pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;
/// Scores are compared with those of this many earlier days.
pub const WINDOW_MS: i64 = 30 * DAY_MS;
/// Hourly bars needed so that the oldest candidate of the window, and the
/// breadth of the day before it, are computed from full history.
pub const HISTORY_BARS: usize = (31 * 24) + 720 + 24;
const OWN: usize = 16;
const FEATURES: usize = OWN + 7;
const MIN_QUOTE_VOLUME: f64 = 25_000_000.0;
const MIN_WINDOW: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HourBar {
    /// Open time.
    pub t: i64,
    pub h: f64,
    pub l: f64,
    pub c: f64,
    pub q: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub symbol: String,
    pub close_ms: i64,
    /// +1 long, -1 short.
    pub side: f64,
    pub close: f64,
    pub atr: f64,
    own: [f64; OWN],
}

impl Candidate {
    pub fn move_atr(&self) -> f64 {
        self.own[0]
    }
    pub fn volume_ratio(&self) -> f64 {
        self.own[6]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scored {
    pub cand: Candidate,
    pub score: f64,
    /// Score needed at that hour; `None` while the window is too thin.
    pub cut: Option<f64>,
    facts: [f64; FEATURES],
}

/// One fact behind a score, for showing why. Trading never reads it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Fact {
    pub name: &'static str,
    pub value: f64,
    /// Place among the candidates the model was trained on, 0..1.
    pub rank: f64,
    /// How much lower the score would be if this fact were an average one.
    /// Below zero it held the score down. Facts work together, so the effects
    /// do not add up to the score.
    pub effect: f64,
}

impl Scored {
    pub fn selected(&self) -> bool {
        self.cut.is_some_and(|c| self.score >= c)
    }
}

/// Where a pair stands at its last closed bar, before any scoring. Only for
/// showing how the field narrows; trading never reads it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Place {
    /// 0 at the lowest and 1 at the highest price of the 96 bars before;
    /// outside of that range the pair has broken out.
    pub in_range: f64,
    pub change_24h_pct: f64,
    /// Enough volume in 24 hours to be considered at all.
    pub liquid: bool,
    /// Range of the last 96 closed bars: what the next close has to pass.
    pub high: f64,
    pub low: f64,
}

impl Place {
    pub fn broke_out(&self) -> bool {
        self.in_range > 1.0 || self.in_range < 0.0
    }
}

pub fn place(bars: &[HourBar]) -> Option<Place> {
    let (last, before) = bars.split_last()?;
    let range = &before[before.len().checked_sub(96)?..];
    let hi = range.iter().map(|b| b.h).fold(f64::MIN, f64::max);
    let lo = range.iter().map(|b| b.l).fold(f64::MAX, f64::min);
    let day_ago = before[before.len() - 24].c;
    let next = &bars[bars.len() - 96..];
    if hi <= lo || day_ago <= 0.0 {
        return None;
    }
    Some(Place {
        in_range: (last.c - lo) / (hi - lo),
        change_24h_pct: (last.c / day_ago - 1.0) * 100.0,
        liquid: bars[bars.len() - 24..].iter().map(|b| b.q).sum::<f64>() >= MIN_QUOTE_VOLUME,
        high: next.iter().map(|b| b.h).fold(f64::MIN, f64::max),
        low: next.iter().map(|b| b.l).fold(f64::MAX, f64::min),
    })
}

/// Loose breakout candidates whose bar closed at or after `from_ms`.
/// `funding`: settled rates as (time, rate), oldest first.
pub fn candidates(symbol: &str, bars: &[HourBar], funding: &[(i64, f64)], from_ms: i64) -> Vec<Candidate> {
    let n = bars.len();
    let (mut atr, mut ema, mut q24) = (vec![0.0; n], vec![0.0; n], vec![0.0; n]);
    let (mut a, mut e, mut q) = (0.0f64, 0.0f64, 0.0f64);
    for (i, b) in bars.iter().enumerate() {
        let pc = if i > 0 { bars[i - 1].c } else { b.c };
        let tr = (b.h - b.l).max((b.h - pc).abs()).max((b.l - pc).abs());
        a = if i == 0 { tr } else { a + (tr - a) / 24.0 };
        e = if i == 0 { b.c } else { e + (b.c - e) * 2.0 / 21.0 };
        q += b.q;
        if i >= 24 {
            q -= bars[i - 24].q;
        }
        (atr[i], ema[i], q24[i]) = (a, e, q);
    }
    let mut out = Vec::new();
    for i in 169..n {
        let b = bars[i];
        let close_ms = b.t + HOUR_MS;
        let a = atr[i];
        if close_ms < from_ms
            || b.t - bars[i - 168].t != 168 * HOUR_MS
            || q24[i] < MIN_QUOTE_VOLUME
            || a <= 0.0
            || a / b.c < 0.002
            || b.h - b.l > 3.0 * a
        {
            continue;
        }
        let path: f64 = bars[i - 12..=i].windows(2).map(|w| (w[1].c - w[0].c).abs()).sum();
        let vol = b.q / (q24[i] / 24.0).max(1.0);
        if vol < 1.2 || path <= 0.0 {
            continue;
        }
        // Level that a close must pass, over the `n` bars before bar `j`.
        let edge = |j: usize, sd: f64| {
            let p = &bars[j - 96..j];
            if sd > 0.0 {
                p.iter().map(|z| z.h).fold(f64::MIN, f64::max)
            } else {
                p.iter().map(|z| z.l).fold(f64::MAX, f64::min)
            }
        };
        for sd in [1.0, -1.0] {
            let back = |k: usize| sd * (b.c - bars[i - k].c) / a;
            let ext = sd * (b.c - ema[i]) / a;
            let eff = sd * (b.c - bars[i - 12].c) / path;
            if ext < 0.0 || eff < 0.2 || back(24) < 2.0 {
                continue;
            }
            let beyond = sd * (b.c - edge(i, sd)) / a;
            if beyond <= 0.0 {
                continue;
            }
            let range = (b.h - b.l).max(1e-12);
            let month = &bars[i.saturating_sub(720)..=i];
            let hi = month.iter().map(|z| z.h).fold(f64::MIN, f64::max);
            let lo = month.iter().map(|z| z.l).fold(f64::MAX, f64::min);
            let span = (hi - lo).max(1e-12);
            let week = bars[i - 167..=i].iter().map(|z| z.q).sum::<f64>() / 7.0;
            let fresh = (1..=48)
                .filter(|k| i - k >= 96 && sd * (bars[i - k].c - edge(i - k, sd)) > 0.0)
                .count();
            let paid = funding[..funding.partition_point(|f| f.0 <= close_ms)].last();
            let own = [
                back(24),
                back(4),
                back(72),
                back(168),
                ext,
                eff,
                vol,
                range / a,
                if sd > 0.0 { (b.c - b.l) / range } else { (b.h - b.c) / range },
                a / b.c * 100.0,
                q24[i].log10(),
                (q24[i] / week.max(1.0)).ln(),
                beyond,
                if sd > 0.0 { (b.c - lo) / span } else { (hi - b.c) / span },
                fresh as f64,
                paid.map_or(0.0, |f| sd * f.1 * 1e4),
            ]
            // The model was trained on values written with four decimals.
            .map(|x: f64| (x * 1e4).round() / 1e4);
            out.push(Candidate { symbol: symbol.into(), close_ms, side: sd, close: b.c, atr: a, own });
            break;
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
struct Tree {
    /// Split feature, -1 for a leaf.
    f: Vec<i32>,
    t: Vec<f64>,
    l: Vec<u32>,
    r: Vec<u32>,
    v: Vec<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Model {
    pub trained_until: String,
    features: Vec<String>,
    quantiles: Vec<Vec<f64>>,
    ridge_coef: Vec<f64>,
    ridge_intercept: f64,
    /// Mean and standard deviation of each half on the training set.
    ridge_scale: (f64, f64),
    trees_scale: (f64, f64),
    trees_base: f64,
    trees: Vec<Tree>,
    top_quantile: f64,
}

const NAMES: [&str; FEATURES] = [
    "mv24", "mv4", "mv72", "mv168", "ema", "eff", "vol", "range", "close_pos", "atr_pct", "logq",
    "q_growth", "beyond", "pos30", "fresh", "funding", "btc1", "btc3", "btc7", "btc_ma50",
    "btc_vol", "breadth", "crowd",
];

impl Model {
    /// The model shipped with the engine.
    pub fn builtin() -> Result<Self, String> {
        Self::parse(include_str!("ranker_model.json"))
    }

    /// Refuses a file whose features or tree links do not fit this code.
    pub fn parse(json: &str) -> Result<Self, String> {
        let m: Self = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let ordered = |q: &Vec<f64>| q.len() >= 2 && q.windows(2).all(|w| w[0] <= w[1]);
        let sound = |t: &Tree| {
            let n = t.f.len();
            n > 0
                && [t.t.len(), t.l.len(), t.r.len(), t.v.len()] == [n; 4]
                && (0..n).all(|i| {
                    t.f[i] < 0
                        || ((t.f[i] as usize) < FEATURES
                            && (t.l[i] as usize) > i
                            && (t.r[i] as usize) > i
                            && (t.l[i].max(t.r[i]) as usize) < n)
                })
        };
        if m.features != NAMES
            || m.quantiles.len() != FEATURES
            || !m.quantiles.iter().all(ordered)
            || m.ridge_coef.len() != FEATURES
            || !m.trees.iter().all(sound)
            || !(m.ridge_scale.1 > 0.0 && m.trees_scale.1 > 0.0)
            || !(0.0..1.0).contains(&m.top_quantile)
        {
            return Err("ranker model does not match this engine version".into());
        }
        Ok(m)
    }

    /// Rank of `x` among the training values, 0..1 (scikit-learn's uniform
    /// QuantileTransformer: ties take the middle of their range).
    fn rank_of(&self, feature: usize, x: f64) -> f64 {
        let q = &self.quantiles[feature];
        let n = q.len();
        if x <= q[0] {
            return 0.0;
        }
        if x >= q[n - 1] {
            return 1.0;
        }
        let step = 1.0 / (n - 1) as f64;
        let after = q.partition_point(|v| *v <= x);
        let first = q.partition_point(|v| *v < x);
        if first < after {
            return (first + after - 1) as f64 / 2.0 * step;
        }
        let (lo, hi) = (q[after - 1], q[after]);
        ((after - 1) as f64 + (x - lo) / (hi - lo)) * step
    }

    fn score(&self, x: &[f64; FEATURES]) -> f64 {
        let ridge = self.ridge_intercept
            + (0..FEATURES).map(|i| self.ridge_coef[i] * (self.rank_of(i, x[i]) - 0.5)).sum::<f64>();
        let trees = self.trees_base
            + self
                .trees
                .iter()
                .map(|t| {
                    let mut i = 0;
                    while t.f[i] >= 0 {
                        i = if x[t.f[i] as usize] <= t.t[i] { t.l[i] } else { t.r[i] } as usize;
                    }
                    t.v[i]
                })
                .sum::<f64>();
        (ridge - self.ridge_scale.0) / self.ridge_scale.1 + (trees - self.trees_scale.0) / self.trees_scale.1
    }

    /// What moved this score, strongest first: each fact is swapped for the
    /// middle one of the training set and the score is computed again.
    pub fn explain(&self, s: &Scored) -> Vec<Fact> {
        let mut out: Vec<Fact> = (0..FEATURES)
            .map(|i| {
                let mut x = s.facts;
                let q = &self.quantiles[i];
                x[i] = q[q.len() / 2];
                Fact { name: NAMES[i], value: s.facts[i], rank: self.rank_of(i, s.facts[i]), effect: s.score - self.score(&x) }
            })
            .collect();
        out.sort_by(|a, b| b.effect.abs().total_cmp(&a.effect.abs()));
        out
    }

    /// Scores candidates of all pairs together: breadth and the cut-off come
    /// from strictly earlier hours. `btc`: daily closes as (day number, close),
    /// consecutive days. Candidates without enough BTC history are dropped.
    pub fn score_all(&self, mut cands: Vec<Candidate>, btc: &[(i64, f64)]) -> Vec<Scored> {
        cands.sort_by(|a, b| a.close_ms.cmp(&b.close_ms).then_with(|| a.symbol.cmp(&b.symbol)));
        let times: Vec<i64> = cands.iter().map(|c| c.close_ms).collect();
        let mut longs = vec![0usize];
        for c in &cands {
            longs.push(longs[longs.len() - 1] + usize::from(c.side > 0.0));
        }
        let mut out: Vec<Scored> = Vec::with_capacity(cands.len());
        for (i, c) in cands.iter().enumerate() {
            let Some(market) = btc_features(btc, c.close_ms.div_euclid(DAY_MS) - 1, c.side) else { continue };
            let lo = times.partition_point(|t| *t < c.close_ms - DAY_MS);
            let hi = times[..=i].partition_point(|t| *t < c.close_ms);
            let n = hi - lo;
            let up = longs[hi] - longs[lo];
            let same = if c.side > 0.0 { up } else { n - up };
            let breadth = if n > 0 { same as f64 / n as f64 } else { 0.5 };
            let mut x = [0.0; FEATURES];
            x[..OWN].copy_from_slice(&c.own);
            x[OWN..OWN + 5].copy_from_slice(&market);
            x[OWN + 5] = breadth;
            x[OWN + 6] = (n as f64).ln_1p();
            out.push(Scored { cand: c.clone(), score: self.score(&x), cut: None, facts: x });
        }
        let mut i = 0;
        while i < out.len() {
            let t = out[i].cand.close_ms;
            let end = i + out[i..].partition_point(|s| s.cand.close_ms == t);
            let start = out.partition_point(|s| s.cand.close_ms < t - WINDOW_MS);
            if i - start >= MIN_WINDOW {
                let mut past: Vec<f64> = out[start..i].iter().map(|s| s.score).collect();
                past.sort_by(f64::total_cmp);
                let at = self.top_quantile * (past.len() - 1) as f64;
                let k = at.floor() as usize;
                let next = past[(k + 1).min(past.len() - 1)];
                let cut = past[k] + (next - past[k]) * (at - k as f64);
                out[i..end].iter_mut().for_each(|s| s.cut = Some(cut));
            }
            i = end;
        }
        out
    }
}

/// BTC 1/3/7-day return and distance to its 50-day mean, signed by the trade,
/// and its 14-day volatility, all as of the close of `day`.
fn btc_features(btc: &[(i64, f64)], day: i64, side: f64) -> Option<[f64; 5]> {
    let i = btc.binary_search_by_key(&day, |b| b.0).ok()?;
    if i < 49 || btc[i].0 - btc[i - 49].0 != 49 {
        return None;
    }
    let ret = |k: usize| side * (btc[i].1 / btc[i - k].1 - 1.0);
    let mean = btc[i - 49..=i].iter().map(|b| b.1).sum::<f64>() / 50.0;
    let daily: Vec<f64> = btc[i - 14..=i].windows(2).map(|w| w[1].1 / w[0].1 - 1.0).collect();
    let m = daily.iter().sum::<f64>() / 14.0;
    let vol = (daily.iter().map(|r| (r - m).powi(2)).sum::<f64>() / 13.0).sqrt();
    Some([ret(1), ret(3), ret(7), side * (btc[i].1 / mean - 1.0), vol])
}

/// Turns a selected candidate into an entry at the live price, under the same
/// no-chase and freshness limits as the fixed rule.
pub fn to_signal(s: &Scored, live_price: f64, now_ms: i64, cfg: &TrendConfig) -> Result<TrendSignal, TrendReject> {
    let c = &s.cand;
    if !(0..=cfg.max_signal_age_ms).contains(&(now_ms - c.close_ms)) {
        return Err(TrendReject::StaleSignal);
    }
    if !s.selected() {
        return Err(TrendReject::LowRank);
    }
    if live_price <= 0.0 {
        return Err(TrendReject::InsufficientHistory);
    }
    let drift = c.side * (live_price - c.close) / c.atr;
    if drift > cfg.max_chase_atr {
        return Err(TrendReject::PriceRanAway);
    }
    if drift < -cfg.max_chase_atr {
        return Err(TrendReject::BreakoutFailed);
    }
    let hard_sl = live_price - c.side * cfg.stop_atr * c.atr;
    if hard_sl <= 0.0 {
        return Err(TrendReject::NoVolatility);
    }
    Ok(TrendSignal {
        side: if c.side > 0.0 { Side::Long } else { Side::Short },
        entry_price: live_price,
        hard_sl,
        atr: c.atr,
        move_atr: c.move_atr(),
        volume_ratio: c.volume_ratio(),
        bar_close_ms: c.close_ms,
        rank: s.score,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scores_equal_the_training_code() {
        let m = Model::builtin().unwrap();
        let mut n = 0;
        for line in include_str!("ranker_golden.csv").lines() {
            let v: Vec<f64> = line.split(',').map(|x| x.parse().unwrap()).collect();
            let x: [f64; FEATURES] = v[..FEATURES].try_into().unwrap();
            assert!((m.score(&x) - v[FEATURES]).abs() < 1e-9, "{line}");
            n += 1;
        }
        assert_eq!(n, 60);
    }

    #[test]
    fn a_model_that_does_not_fit_is_refused() {
        let good = include_str!("ranker_model.json");
        assert!(Model::parse(good).is_ok());
        assert!(Model::parse(&good.replacen("mv24", "mv25", 1)).is_err());
        assert!(Model::parse(&good.replacen("\"r\":[", "\"r\":[0,", 1)).is_err());
    }

    fn cand(i: i64, own0: f64) -> Candidate {
        let mut own = [1.0; OWN];
        own[0] = own0;
        Candidate { symbol: format!("P{i}"), close_ms: i * HOUR_MS, side: 1.0, close: 100.0, atr: 1.0, own }
    }

    #[test]
    fn only_the_top_tenth_of_earlier_scores_is_chosen() {
        let m = Model::builtin().unwrap();
        let btc: Vec<(i64, f64)> = (0..400).map(|d| (d, 100.0 + (d % 7) as f64)).collect();
        let start = 100 * 24;
        let all: Vec<Candidate> = (0..200).map(|k| cand(start + k, 2.0 + (k * 37 % 101) as f64 / 10.0)).collect();
        let s = m.score_all(all.clone(), &btc);
        assert!(s[..50].iter().all(|x| x.cut.is_none() && !x.selected()), "too few to compare with");
        for (i, x) in s.iter().enumerate().skip(50) {
            let better = s[..i].iter().filter(|p| p.score > x.score).count();
            assert_eq!(x.selected(), x.score >= x.cut.unwrap());
            assert!(!x.selected() || better as f64 <= 0.1 * i as f64 + 1.0, "hour {i}");
        }
        // A later hour never changes an earlier verdict.
        assert_eq!(m.score_all(all[..120].to_vec(), &btc), s[..120]);
        // Without the BTC day the pair is left out instead of guessed.
        assert!(m.score_all(vec![cand(start + 24 * 400, 5.0)], &btc).is_empty());
    }

    #[test]
    fn a_score_is_explained_by_the_facts_it_came_from() {
        let m = Model::builtin().unwrap();
        let btc: Vec<(i64, f64)> = (0..400).map(|d| (d, 100.0 + (d % 7) as f64)).collect();
        let s = m.score_all(vec![cand(2400, 5.0)], &btc).remove(0);
        let facts = m.explain(&s);
        assert_eq!(facts.len(), FEATURES);
        assert!(facts.windows(2).all(|w| w[0].effect.abs() >= w[1].effect.abs()));
        let f = facts.iter().find(|f| f.name == "mv24").unwrap();
        assert_eq!(f.value, 5.0);
        // Swapping the fact back in gives the score that was really used.
        let mut x = s.facts;
        x[0] = m.quantiles[0][m.quantiles[0].len() / 2];
        assert!((m.score(&x) + f.effect - s.score).abs() < 1e-12);
        assert!(facts.iter().all(|f| (0.0..=1.0).contains(&f.rank)));
    }

    #[test]
    fn the_range_for_the_next_close_includes_the_last_bar() {
        let bar = |t: i64, c: f64| HourBar { t: t * HOUR_MS, h: c + 1.0, l: c - 1.0, c, q: 2e6 };
        let mut bars: Vec<HourBar> = (0..100).map(|t| bar(t, 100.0)).collect();
        bars.push(bar(100, 110.0));
        let p = place(&bars).unwrap();
        assert!(p.broke_out() && p.liquid);
        assert_eq!((p.high, p.low), (111.0, 99.0));
    }

    #[test]
    fn entries_follow_the_no_chase_limits() {
        let cfg = TrendConfig::default();
        let s = |cut| Scored { cand: cand(1000, 5.0), score: 2.0, cut, facts: [0.0; FEATURES] };
        let t = 1000 * HOUR_MS;
        let ok = to_signal(&s(Some(1.5)), 100.1, t + 60_000, &cfg).unwrap();
        assert_eq!((ok.side, ok.rank), (Side::Long, 2.0));
        assert!((ok.hard_sl - (100.1 - cfg.stop_atr)).abs() < 1e-9);
        let e = |cut, px, at| to_signal(&s(cut), px, at, &cfg).unwrap_err();
        assert_eq!(e(None, 100.1, t + 60_000), TrendReject::LowRank);
        assert_eq!(e(Some(2.1), 100.1, t + 60_000), TrendReject::LowRank);
        assert_eq!(e(Some(1.5), 100.1, t + cfg.max_signal_age_ms + 1), TrendReject::StaleSignal);
        assert_eq!(e(Some(1.5), 101.0 + cfg.max_chase_atr, t + 60_000), TrendReject::PriceRanAway);
        assert_eq!(e(Some(1.5), 99.0 - cfg.max_chase_atr, t + 60_000), TrendReject::BreakoutFailed);
    }
}
