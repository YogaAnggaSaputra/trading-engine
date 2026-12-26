use domain::{ContractSpec, ContractStatus, MarketRegime, ScannerSection, Side, Symbol, Ticker24h};
use liquidity::LiquidityAnalysis;
use prediction::MultiScenarioPrediction;
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

/// Adaptive-momentum discovery/ranking/sizing (Phase 2-4, Gaby v1/v2):
/// ignition scoring with robust cross-sectional normalisation, lane
/// quotas 20/15/10/5, cap-relative feasibility, cost-counted-once
/// ranking with uncertainty split, and pre-tournament sizing
/// feasibility per setup with cached rejection reasons.
pub mod ignition {
    pub use momentum::discovery::*;
    pub use momentum::ranking::*;
    pub use momentum::regime::{effective_regime_uncertainty, trend_lane_multiplier};
    pub use momentum::sizing::*;
    pub use momentum::NoTradeReason;
}

/// Pegged stablecoin & fiat-pegged base assets permanently excluded from directional futures scanning.
const EXCLUDED_STABLE_OR_FIAT_BASES: &[&str] = &[
    "USDC", "FDUSD", "USDE", "BUSD", "TUSD", "USDP", "DAI", "PYUSD", "RLUSD", "USD1", "BFUSD",
    "USDS", "USDD", "GUSD", "FRAX", "LUSD", "CRVUSD", "GHO", "VAI", "SUSD", "USDT", "EUR", "AEUR",
    "EURI", "EURC", "GBP", "AUD", "CAD", "CHF", "JPY", "TRY", "BRL", "IDRT", "BIDR", "NGN", "RUB",
    "UAH", "ZAR",
];

/// Returns `true` if `symbol` is a USD/fiat-pegged stablecoin pair (e.g. `USDCUSDT`, `FDUSDUSDT`, `EURUSDT`).
pub fn is_excluded_stable_or_fiat_pair(symbol: &Symbol) -> bool {
    let raw = symbol.as_str();
    let base = raw.strip_suffix("USDT").unwrap_or(raw);
    EXCLUDED_STABLE_OR_FIAT_BASES.contains(&base)
}

/// Minimum 24h intraday high-low range (%) required to consider a pair actively moving.
const MIN_MOVING_RANGE_PCT_24H: f64 = 1.2;
/// Minimum absolute 24h price change (%) alternative threshold so directional drift isn't discarded.
const MIN_MOVING_ABS_CHANGE_PCT_24H: f64 = 0.4;

/// Cross-market breadth regime derived from the liquid Binance USDT-M Futures universe
/// (altcoin-rotation & market-regime-analysis skills).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BreadthRegime {
    /// Broad participation (>60% advancing, no BTC stress).
    RiskOnBroad,
    /// Selective altcoin rotation (35%..60% advancing or mixed RS vs BTC).
    SelectiveRotation,
    /// BTC outperforming most alts (<35% outperforming BTC without crash).
    BtcDominance,
    /// BTC stress selloff or broad market flush (<25% advancing or BTC shock).
    RiskOffStress,
}

/// Real-time market breadth & BTC stress snapshot computed from 24h futures tickers (zero extra API weight).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MarketBreadthContext {
    pub btc_change_pct_24h: f64,
    pub btc_range_pct_24h: f64,
    pub btc_stress_active: bool,
    pub liquid_universe_count: usize,
    pub advancing_pct: f64,
    pub outperforming_btc_pct: f64,
    pub breadth_regime: BreadthRegime,
}

impl Default for MarketBreadthContext {
    fn default() -> Self {
        Self {
            btc_change_pct_24h: 0.0,
            btc_range_pct_24h: 2.0,
            btc_stress_active: false,
            liquid_universe_count: 0,
            advancing_pct: 50.0,
            outperforming_btc_pct: 50.0,
            breadth_regime: BreadthRegime::SelectiveRotation,
        }
    }
}

/// Tier 1 Broad Scanner output (~300 -> ~50 candidates) enriched with Relative Strength vs BTC.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BroadScanCandidate {
    pub symbol: Symbol,
    pub last_price: Decimal,
    pub price_change_pct_24h: f64,
    pub quote_volume_24h: Decimal,
    /// 24h excess return relative to BTCUSDT (positive = RS leader, negative = RS laggard).
    pub relative_strength_vs_btc: f64,
    /// Liquidity stability metric favoring sustained volume over erratic pump-and-dump wicks.
    pub volume_to_range_efficiency: f64,
    pub broad_activity_score: f64,
    /// Strength of a one-way 24h move still at its extreme (0 = none).
    #[serde(default)]
    pub trend_score: f64,
}

/// Ticker-level precondition of a trend breakout, either side: liquid,
/// moved >= 3% and still in the outer fifth of its 24h range. Uses only
/// the ticker feed, so it covers the whole market without extra requests.
pub fn trend_ticker_score(t: &Ticker24h) -> f64 {
    let f = |d: Decimal| d.to_f64().unwrap_or(0.0);
    let (hi, lo, last) = (f(t.high_24h), f(t.low_24h), f(t.last_price));
    let chg = t.price_change_pct_24h;
    if f(t.quote_volume_24h) < 25_000_000.0 || hi <= lo || lo <= 0.0 || chg.abs() < 3.0 {
        return 0.0;
    }
    let position = (last - lo) / (hi - lo);
    let outer = if chg > 0.0 { position } else { 1.0 - position };
    if outer < 0.8 {
        return 0.0;
    }
    let range_pct = (hi - lo) / lo * 100.0;
    chg.abs() * (chg.abs() / range_pct).min(1.0)
}

/// Structured input for smart opportunity-cost ranking.
#[derive(Debug, Clone)]
pub struct OpportunityInput {
    pub prediction: MultiScenarioPrediction,
    pub liquidity: LiquidityAnalysis,
    pub max_corr_with_open: f64,
    pub est_rr: f64,
    pub relative_strength_vs_btc: f64,
}

/// Tier 3 Opportunity Cost Ranked Setup (PRD Doc 04 Sec 7.1 + altcoin-rotation & correlation deduplication).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct RankedOpportunity {
    pub symbol: Symbol,
    pub side: Side,
    pub regime: MarketRegime,
    pub calibrated_win_prob: f64,
    pub expected_net_return_r: f64,
    pub estimated_cost_bps: f64,
    pub correlation_penalty: f64,
    pub liquidity_quality_0_100: f64,
    pub relative_strength_vs_btc: f64,
    /// Rolling OLS sensitivity (`beta`) vs BTCUSDT on 5m returns.
    #[serde(default = "default_beta")]
    pub beta_to_btc: f64,
    /// Intraday idiosyncratic residual alpha (`r_alt - beta * r_btc`, %) on trailing 1h of 5m bars.
    #[serde(default)]
    pub idiosyncratic_alpha_pct: f64,
    pub breadth_regime: BreadthRegime,
    pub cluster_deduplicated: bool,
    pub opportunity_cost_score: f64,
    pub rationale: String,
}

fn default_beta() -> f64 {
    1.0
}

/// Hierarchical Market Scanner & Opportunity Cost Ranking Engine (PRD Doc 02 Sec 5.1 & Doc 04 Sec 7.1).
pub struct HierarchicalScanner {
    cfg: ScannerSection,
    /// Mirrors `exchange.allow_tradfi_perpetuals` (default false:
    /// TradFi perpetuals need a signed agreement, so they are excluded
    /// upstream unless explicitly allowed).
    allow_tradfi_perpetuals: bool,
}

impl HierarchicalScanner {
    pub fn new(cfg: ScannerSection) -> Self {
        Self {
            cfg,
            allow_tradfi_perpetuals: false,
        }
    }

    pub fn with_allow_tradfi_perpetuals(mut self, allow: bool) -> Self {
        self.allow_tradfi_perpetuals = allow;
        self
    }

    /// Computes universe-wide Market Breadth & BTC Stress Gate from 24h tickers.
    pub fn compute_market_breadth(
        &self,
        tickers: &[Ticker24h],
        btc_live_shock: bool,
    ) -> MarketBreadthContext {
        let btc = tickers.iter().find(|t| t.symbol.as_str() == "BTCUSDT");
        let btc_change = btc.map(|t| t.price_change_pct_24h).unwrap_or(0.0);
        let btc_range = btc
            .map(|t| {
                if t.low_24h > Decimal::ZERO {
                    ((t.high_24h - t.low_24h) / t.low_24h)
                        .to_f64()
                        .unwrap_or(0.0)
                        * 100.0
                } else {
                    0.0
                }
            })
            .unwrap_or(2.0);

        let liquid: Vec<&Ticker24h> = tickers
            .iter()
            .filter(|t| {
                !is_excluded_stable_or_fiat_pair(&t.symbol)
                    && t.quote_volume_24h >= self.cfg.min_24h_quote_volume_usdt
                    && t.last_price > Decimal::ZERO
            })
            .collect();
        let n = liquid.len();
        let advancing_pct = if n > 0 {
            (liquid.iter().filter(|t| t.price_change_pct_24h > 0.0).count() as f64 / n as f64)
                * 100.0
        } else {
            50.0
        };
        let outperforming_btc_pct = if n > 0 {
            (liquid
                .iter()
                .filter(|t| t.price_change_pct_24h > btc_change)
                .count() as f64
                / n as f64)
                * 100.0
        } else {
            50.0
        };

        let btc_stress_active = btc_live_shock || btc_change <= -5.0 || btc_range >= 10.0;
        let breadth_regime = if btc_stress_active || advancing_pct < 25.0 {
            BreadthRegime::RiskOffStress
        } else if advancing_pct >= 60.0 && outperforming_btc_pct >= 45.0 {
            BreadthRegime::RiskOnBroad
        } else if outperforming_btc_pct < 35.0 {
            BreadthRegime::BtcDominance
        } else {
            BreadthRegime::SelectiveRotation
        };

        MarketBreadthContext {
            btc_change_pct_24h: btc_change,
            btc_range_pct_24h: btc_range,
            btc_stress_active,
            liquid_universe_count: n,
            advancing_pct,
            outperforming_btc_pct,
            breadth_regime,
        }
    }

    /// Tier 1 (All Binance USDT-M Futures -> Top Liquid Broad) -> Tier 2 (Candidate ~50):
    /// - 100% Pure Market-Driven: ZERO hardcoded favorite pairs; all active pairs compete equally!
    /// - Scans ALL qualifying USDT perpetuals BEFORE truncating by `broad_limit` (never misses newer popular pairs #301+!)
    /// - Permanently excludes stablecoin & fiat-pegged pairs (`USDCUSDT`, `FDUSDUSDT`, `USDEUSDT`, `EURUSDT`, etc.)
    /// - Permanently excludes dead/flat pairs with negligible movement (`range_24h < 1.2%` AND `|change_24h| < 0.4%`)
    /// - Excludes halted / maintenance / pending-delisting contracts, and TradFi-agreement contracts unless `allow_tradfi_perpetuals` is enabled, when `active_specs` is provided
    /// - Filters out pairs whose `min_notional` exceeds the account's `max_affordable_notional` (e.g. skips BTC $100 min on $6 accounts while still using BTC for Breadth/RS!)
    /// - Applies smooth Tier-Aware Risk Feasibility weighting from Nano ($5) -> Micro -> Mini -> Small -> Standard -> Institutional
    ///   so smaller accounts prioritize tradable, well-behaved liquid pairs instead of wasting Top-10 slots on wild meme coins that fail `size_infeasible`
    /// - Filters extreme vertical pump-and-dump blowoffs (`|change| > 45%` & `range > 55%`)
    pub fn select_candidates_for_tier(
        &self,
        tickers: &[Ticker24h],
        active_specs: Option<&HashMap<Symbol, ContractSpec>>,
        max_affordable_notional: Option<Decimal>,
        per_trade_risk_budget_usdt: Option<f64>,
        btc_live_shock: bool,
    ) -> (Vec<BroadScanCandidate>, MarketBreadthContext) {
        let breadth = self.compute_market_breadth(tickers, btc_live_shock);

        // 1. Pre-filter ALL tickers first (hygiene + liquidity + tradability + affordability + movement)
        let mut eligible: Vec<(&Ticker24h, f64, f64)> = tickers
            .iter()
            .filter_map(|t| {
                if is_excluded_stable_or_fiat_pair(&t.symbol) {
                    return None;
                }
                let mut min_notional_f64 = 5.0_f64;
                if let Some(specs) = active_specs {
                    // Specs loaded from exchangeInfo exclude contracts
                    // the account cannot trade (e.g. TradFi perps without
                    // a signed agreement when allow_tradfi=false). A
                    // ticker with no spec is therefore not-signed /
                    // unknown and must never reach the tournament;
                    // previously it fell through with a default spec.
                    // >=100 specs = full exchangeInfo load (prod ~919);
                    // partial spec maps in tests/bootstrap don't trigger.
                    if specs.len() >= 100 && !specs.contains_key(&t.symbol) {
                        return None;
                    }
                    if let Some(sp) = specs.get(&t.symbol) {
                        if sp.status != ContractStatus::Trading
                            || (sp.requires_tradfi_agreement && !self.allow_tradfi_perpetuals)
                        {
                            return None;
                        }
                        if let Some(max_aff) = max_affordable_notional {
                            if sp.min_notional > max_aff {
                                return None;
                            }
                        }
                        min_notional_f64 = sp.min_notional.to_f64().unwrap_or(5.0).max(1.0);
                    }
                }
                // Volume floor relative to the notional cap when known
                // (200x cap sanity floor, Gaby v2 §2.3) instead of the
                // fixed 25-50M absolute filter that excluded igniting
                // small pairs on small equity. Fixed config floor is
                // only the fallback when no cap is supplied.
                let min_quote_volume = match max_affordable_notional {
                    // Absolute 5M floor (never above the configured one): on a
                    // Nano cap, 200x alone is ~$1.6k/day, i.e. untradable books.
                    Some(cap) if cap > Decimal::ZERO => (cap * Decimal::new(200, 0)).max(
                        Decimal::new(5_000_000, 0).min(self.cfg.min_24h_quote_volume_usdt),
                    ),
                    _ => self.cfg.min_24h_quote_volume_usdt,
                };
                if t.quote_volume_24h < min_quote_volume
                    || t.last_price <= Decimal::ZERO
                    || t.low_24h <= Decimal::ZERO
                    || t.high_24h < t.low_24h
                {
                    return None;
                }
                let range_pct = ((t.high_24h - t.low_24h) / t.low_24h)
                    .to_f64()
                    .unwrap_or(0.0)
                    * 100.0;
                let abs_chg = t.price_change_pct_24h.abs();

                // Dead / flat pair exclusion: discard pairs without tradable volatility/movement
                if range_pct < MIN_MOVING_RANGE_PCT_24H && abs_chg < MIN_MOVING_ABS_CHANGE_PCT_24H {
                    return None;
                }
                // Pump-and-dump vertical blowoff exclusion
                if abs_chg > 45.0 && range_pct > 55.0 {
                    return None;
                }
                Some((t, range_pct, min_notional_f64))
            })
            .collect();

        // 2. Score ALL eligible pairs first, then truncate by score.
        // (Previously sorted by 24h quote volume and truncated to
        // broad_limit before scoring, so a pair igniting intraday but
        // ranked below the volume cut never got scored — AUDIT §2.2.)

        // 3. Score broad universe by liquidity, directional movement, RS vs BTC, volume/range efficiency,
        //    and Tier-Aware Risk Feasibility (scales smoothly from Nano -> Micro -> Mini -> Small -> Standard -> Institutional)
        let mut candidates: Vec<BroadScanCandidate> = eligible
            .into_iter()
            .map(|(t, range_pct, min_notional_f64)| {
                let vol_log = t
                    .quote_volume_24h
                    .to_f64()
                    .unwrap_or(1.0)
                    .max(1.0)
                    .log10();
                let rs_vs_btc = t.price_change_pct_24h - breadth.btc_change_pct_24h;
                let vol_range_eff = vol_log / (1.0 + range_pct * 0.08);

                let movement_score = (t.price_change_pct_24h.abs().min(15.0) * 0.50)
                    + (range_pct.min(20.0) * 0.30)
                    + (rs_vs_btc.abs().min(12.0) * 0.45);
                let mut score = vol_log * 4.0 + movement_score + vol_range_eff * 0.6;
                if breadth.btc_stress_active && t.symbol.as_str() != "BTCUSDT" && rs_vs_btc > 3.0 {
                    score *= 0.85;
                }

                // Tier-Aware Feasibility Adjustment (Nano -> Institutional):
                // Estimate typical 5m ATR stop % from 24h high-low range (empirical crypto ratio ~range/4.2).
                // On Nano/Micro accounts ($5-$50), pairs whose minimum-notional stop risk exceeds per-trade risk budget
                // get softly deprioritized so actually-executable market leaders surface into Top-10 first,
                // while on Small/Standard/Institutional accounts (`load << 0.85`) every asset competes with zero penalty.
                if let Some(budget) = per_trade_risk_budget_usdt.filter(|&b| b > 0.0) {
                    let est_sl_pct = (range_pct / 100.0 / 4.2).max(0.006);
                    let est_min_risk_usdt = min_notional_f64 * est_sl_pct;
                    let risk_load = est_min_risk_usdt / budget;
                    if risk_load <= 0.75 {
                        score *= 1.06;
                    } else if risk_load <= 1.10 {
                        score *= 0.94;
                    } else if risk_load <= 1.60 {
                        score *= 0.72;
                    } else {
                        score *= 0.50;
                    }
                }

                BroadScanCandidate {
                    symbol: t.symbol.clone(),
                    last_price: t.last_price,
                    price_change_pct_24h: t.price_change_pct_24h,
                    quote_volume_24h: t.quote_volume_24h,
                    relative_strength_vs_btc: rs_vs_btc,
                    volume_to_range_efficiency: vol_range_eff,
                    broad_activity_score: score,
                    trend_score: trend_ticker_score(t),
                }
            })
            .collect();

        candidates.sort_by(|a, b| {
            b.broad_activity_score
                .partial_cmp(&a.broad_activity_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        // Real movers must survive the cut even when slow, high-volume
        // pairs outscore them: they take the lowest-scored places.
        let limit = self.cfg.candidate_limit.min(self.cfg.broad_limit);
        if candidates.len() > limit {
            let mut movers: Vec<BroadScanCandidate> = candidates
                .iter()
                .filter(|c| c.trend_score > 0.0)
                .cloned()
                .collect();
            movers.sort_by(|a, b| b.trend_score.total_cmp(&a.trend_score));
            movers.truncate(self.cfg.deep_limit.min(limit));
            candidates.truncate(limit);
            movers.retain(|m| candidates.iter().all(|c| c.symbol != m.symbol));
            for mover in movers {
                if let Some(slot) = candidates.iter().rposition(|c| c.trend_score <= 0.0) {
                    candidates.remove(slot);
                } else {
                    candidates.pop();
                }
                candidates.push(mover);
            }
        }
        (candidates, breadth)
    }

    /// Backward-compatible Tier 1 -> Tier 2 selector with affordability filtering.
    pub fn select_candidates_for_capital(
        &self,
        tickers: &[Ticker24h],
        active_specs: Option<&HashMap<Symbol, ContractSpec>>,
        max_affordable_notional: Option<Decimal>,
        btc_live_shock: bool,
    ) -> (Vec<BroadScanCandidate>, MarketBreadthContext) {
        self.select_candidates_for_tier(
            tickers,
            active_specs,
            max_affordable_notional,
            None,
            btc_live_shock,
        )
    }

    /// Backward-compatible Tier 1 -> Tier 2 selector with active contract filtering.
    pub fn select_candidates_filtered(
        &self,
        tickers: &[Ticker24h],
        active_specs: Option<&HashMap<Symbol, ContractSpec>>,
        btc_live_shock: bool,
    ) -> (Vec<BroadScanCandidate>, MarketBreadthContext) {
        self.select_candidates_for_capital(tickers, active_specs, None, btc_live_shock)
    }

    /// Tier 1 (Broad) -> Tier 2 (Candidate ~50) with RS vs BTC, Breadth & Stablecoin/Dead-Pair Hygiene.
    pub fn select_candidates_with_context(
        &self,
        tickers: &[Ticker24h],
        btc_live_shock: bool,
    ) -> (Vec<BroadScanCandidate>, MarketBreadthContext) {
        self.select_candidates_filtered(tickers, None, btc_live_shock)
    }

    /// Backward-compatible Tier 1 -> Tier 2 selector.
    pub fn select_candidates(&self, tickers: &[Ticker24h]) -> Vec<BroadScanCandidate> {
        self.select_candidates_with_context(tickers, false).0
    }

    /// Tier 2 (~50) -> Tier 3 Deep Intelligence (~10): selects highest-scoring setups.
    pub fn select_deep_symbols(&self, candidates: &[BroadScanCandidate]) -> Vec<Symbol> {
        candidates
            .iter()
            .take(self.cfg.deep_limit)
            .map(|c| c.symbol.clone())
            .collect()
    }

    /// Smart Opportunity Cost Intelligence with:
    /// - Relative Strength vs BTC alignment (leaders for Long, laggards for Short)
    /// - Market Breadth & BTC Stress Gate (protects against catching falling alt knives)
    /// - Pairwise Stress / Lower-Tail Dependence Cluster Deduplication (eliminates redundant correlated setups)
    /// - Non-blocking Funding Carry Tailwind Bonus (prioritizes setups where funding PAYS our side!)
    pub fn rank_opportunities_smart(
        &self,
        inputs: &[OpportunityInput],
        breadth: &MarketBreadthContext,
        pairwise_stress_corr: &HashMap<(Symbol, Symbol), f64>,
        taker_fee_bps: f64,
    ) -> Vec<RankedOpportunity> {
        self.rank_opportunities_smart_with_funding(
            inputs,
            breadth,
            pairwise_stress_corr,
            None,
            taker_fee_bps,
        )
    }

    pub fn rank_opportunities_smart_with_funding(
        &self,
        inputs: &[OpportunityInput],
        breadth: &MarketBreadthContext,
        pairwise_stress_corr: &HashMap<(Symbol, Symbol), f64>,
        funding_rates_bps: Option<&HashMap<Symbol, f64>>,
        taker_fee_bps: f64,
    ) -> Vec<RankedOpportunity> {
        self.rank_opportunities_smart_v3(
            inputs,
            breadth,
            pairwise_stress_corr,
            funding_rates_bps,
            None,
            taker_fee_bps,
        )
    }

    /// Deep Quant v3 Opportunity Ranking (backward-compatible wrapper around v4).
    pub fn rank_opportunities_smart_v3(
        &self,
        inputs: &[OpportunityInput],
        breadth: &MarketBreadthContext,
        pairwise_stress_corr: &HashMap<(Symbol, Symbol), f64>,
        funding_rates_bps: Option<&HashMap<Symbol, f64>>,
        alpha_context_map: Option<&HashMap<Symbol, (f64, f64, f64)>>,
        taker_fee_bps: f64,
    ) -> Vec<RankedOpportunity> {
        self.rank_opportunities_smart_v4(
            inputs,
            breadth,
            pairwise_stress_corr,
            funding_rates_bps,
            alpha_context_map,
            None,
            taker_fee_bps,
        )
    }

    /// Deep Quant v4 Opportunity Ranking adding:
    /// - Structural-Cue Side Inference (`inferred_side_map`) so `Sideways` & `Transition` setups
    ///   (Mean-Reversion, Liquidity Sweep Reclaim, Squeeze Reversal, Volatility Squeeze Expansion)
    ///   are NO LONGER dropped silently when 3-state `preferred_side == None`!
    /// - Rolling OLS Beta & Intraday Idiosyncratic Residual Alpha (`r_alt - beta * r_btc`)
    /// - BTC 15m Lead-Lag Momentum Alignment + Funding Carry Tailwind + Cluster Deduplication.
    #[allow(clippy::too_many_arguments)]
    pub fn rank_opportunities_smart_v4(
        &self,
        inputs: &[OpportunityInput],
        breadth: &MarketBreadthContext,
        pairwise_stress_corr: &HashMap<(Symbol, Symbol), f64>,
        funding_rates_bps: Option<&HashMap<Symbol, f64>>,
        alpha_context_map: Option<&HashMap<Symbol, (f64, f64, f64)>>,
        inferred_side_map: Option<&HashMap<Symbol, Side>>,
        taker_fee_bps: f64,
    ) -> Vec<RankedOpportunity> {
        let mut ranked = Vec::new();
        for item in inputs {
            let pred = &item.prediction;
            let liq = &item.liquidity;
            let (side, inferred_from_structure) = match pred.preferred_side {
                Some(s) => (s, false),
                None => match inferred_side_map.and_then(|m| m.get(&pred.symbol).copied()) {
                    Some(s) => (s, true),
                    None => continue,
                },
            };
            let raw_p = match side {
                Side::Long => pred.scenarios.bullish_continuation,
                Side::Short => pred.scenarios.bearish_reversal,
            };
            let p_win = if inferred_from_structure {
                // Range/sweep/squeeze setups naturally arise while `p_sideways` is high; avoid crushing E[R]
                (raw_p + pred.scenarios.sideways_consolidation * 0.35).clamp(0.35, 0.72)
            } else {
                raw_p
            };
            let slip_bps = liq.effective_slippage_bps();
            let est_cost_bps = taker_fee_bps * 2.0 + liq.spread_bps + slip_bps;
            let cost_r = (est_cost_bps / 100.0) * 0.25;
            let expected_net_r = (p_win * item.est_rr) - (1.0 - p_win) - cost_r;

            let liq_quality = (100.0 - liq.spread_bps * 4.0 - slip_bps * 2.5)
                .clamp(0.0, 100.0);
            let corr_penalty = item.max_corr_with_open.abs().clamp(0.0, 1.0) * 0.40;
            let uncertainty_penalty = pred.uncertainty_score * 0.50;

            // Relative Strength alignment: Long favors RS leaders vs BTC; Short favors RS laggards vs BTC
            let signed_rs = match side {
                Side::Long => item.relative_strength_vs_btc,
                Side::Short => -item.relative_strength_vs_btc,
            };
            let rs_mult = (1.0 + (signed_rs.clamp(-8.0, 8.0) * 0.022)).clamp(0.80, 1.18);

            // Intraday Beta-Adjusted Idiosyncratic Alpha + BTC Lead-Lag alignment (non-blocking)
            let (beta_btc, idio_alpha, btc_mom_15m) = alpha_context_map
                .and_then(|m| m.get(&pred.symbol).copied())
                .unwrap_or((1.0, 0.0, 0.0));
            let signed_alpha = match side {
                Side::Long => idio_alpha,
                Side::Short => -idio_alpha,
            };
            let alpha_mult = (1.0 + (signed_alpha.clamp(-3.0, 3.0) * 0.06)).clamp(0.84, 1.18);
            let btc_lead_mult = if pred.symbol.as_str() == "BTCUSDT" {
                1.0
            } else {
                match side {
                    Side::Long if btc_mom_15m <= -0.45 => 0.78,
                    Side::Short if btc_mom_15m >= 0.45 => 0.78,
                    Side::Long if btc_mom_15m >= 0.30 => 1.07,
                    Side::Short if btc_mom_15m <= -0.30 => 1.07,
                    _ => 1.0,
                }
            };

            // Funding Carry Tailwind Bonus (never blocks any trade; gently boosts setups where market pays us!)
            let funding_mult = funding_rates_bps
                .and_then(|m| m.get(&pred.symbol))
                .map(|&f_bps| {
                    let favorable_bps = match side {
                        Side::Long => (-f_bps).max(0.0),
                        Side::Short => f_bps.max(0.0),
                    };
                    (1.0 + favorable_bps.min(12.0) * 0.012).clamp(1.0, 1.14)
                })
                .unwrap_or(1.0);

            // Market Breadth & BTC Stress Gate
            let breadth_mult = if breadth.btc_stress_active
                && side == Side::Long
                && pred.symbol.as_str() != "BTCUSDT"
            {
                0.55
            } else {
                match (breadth.breadth_regime, side) {
                    (BreadthRegime::RiskOnBroad, Side::Long) => 1.06,
                    (BreadthRegime::RiskOffStress, Side::Short) => 1.06,
                    (BreadthRegime::BtcDominance, Side::Long)
                        if pred.symbol.as_str() != "BTCUSDT" =>
                    {
                        0.90
                    }
                    _ => 1.0,
                }
            };

            let base_score = (expected_net_r * (liq_quality / 100.0))
                * (1.0 - corr_penalty)
                * (1.0 - uncertainty_penalty);
            let total_mult = rs_mult * alpha_mult * btc_lead_mult * breadth_mult * funding_mult;
            let score = if base_score > 0.0 {
                base_score * total_mult
            } else {
                base_score / total_mult.max(0.5)
            };

            ranked.push(RankedOpportunity {
                symbol: pred.symbol.clone(),
                side,
                regime: pred.regime,
                calibrated_win_prob: p_win,
                expected_net_return_r: expected_net_r,
                estimated_cost_bps: est_cost_bps,
                correlation_penalty: corr_penalty,
                liquidity_quality_0_100: liq_quality,
                relative_strength_vs_btc: item.relative_strength_vs_btc,
                beta_to_btc: beta_btc,
                idiosyncratic_alpha_pct: idio_alpha,
                breadth_regime: breadth.breadth_regime,
                cluster_deduplicated: false,
                opportunity_cost_score: score,
                rationale: format!(
                    "E[R]={:+.2} (p={:.0}%, RR={:.2}, cost={:.1}bps, RS={:+.1}%, α_BTC={:+.2}%, β={:.2}, breadth={:?}){}",
                    expected_net_r,
                    p_win * 100.0,
                    item.est_rr,
                    est_cost_bps,
                    item.relative_strength_vs_btc,
                    idio_alpha,
                    beta_btc,
                    breadth.breadth_regime,
                    if inferred_from_structure { " [struct-cue]" } else { "" },
                ),
            });
        }

        ranked.sort_by(|a, b| {
            b.opportunity_cost_score
                .partial_cmp(&a.opportunity_cost_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        // Pairwise Tail-Dependence / Stress-Correlation Cluster Deduplication (watchlist-review & correlation-analysis)
        let mut accepted: Vec<(Symbol, Side)> = Vec::new();
        for opp in &mut ranked {
            let mut redundant_with: Option<(Symbol, f64)> = None;
            for (acc_sym, acc_side) in &accepted {
                if *acc_side != opp.side {
                    continue;
                }
                let pair_corr = pairwise_stress_corr
                    .get(&(opp.symbol.clone(), acc_sym.clone()))
                    .or_else(|| pairwise_stress_corr.get(&(acc_sym.clone(), opp.symbol.clone())))
                    .copied()
                    .unwrap_or(0.0);
                if pair_corr >= 0.80 {
                    redundant_with = Some((acc_sym.clone(), pair_corr));
                    break;
                }
            }
            if let Some((leader, c)) = redundant_with {
                opp.cluster_deduplicated = true;
                opp.opportunity_cost_score = if opp.opportunity_cost_score > 0.0 {
                    opp.opportunity_cost_score * 0.35
                } else {
                    opp.opportunity_cost_score * 1.35
                };
                opp.rationale.push_str(&format!(
                    " [cluster-dedup: stress_corr={:.2} with {}]",
                    c, leader
                ));
            } else {
                accepted.push((opp.symbol.clone(), opp.side));
            }
        }

        ranked.sort_by(|a, b| {
            b.opportunity_cost_score
                .partial_cmp(&a.opportunity_cost_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        ranked
    }

    /// Backward-compatible Opportunity Cost ranking wrapper.
    pub fn rank_opportunities(
        &self,
        inputs: &[(MultiScenarioPrediction, LiquidityAnalysis, f64, f64)],
        taker_fee_bps: f64,
    ) -> Vec<RankedOpportunity> {
        let converted: Vec<OpportunityInput> = inputs
            .iter()
            .map(|(pred, liq, corr, rr)| OpportunityInput {
                prediction: pred.clone(),
                liquidity: liq.clone(),
                max_corr_with_open: *corr,
                est_rr: *rr,
                relative_strength_vs_btc: 0.0,
            })
            .collect();
        self.rank_opportunities_smart(
            &converted,
            &MarketBreadthContext::default(),
            &HashMap::new(),
            taker_fee_bps,
        )
    }
}

#[cfg(test)]
mod tradfi_toggle_tests {
    use super::*;
    use chrono::Utc;
    use domain::EngineConfig;

    #[test]
    fn tradfi_exclusion_respects_allow_flag() {
        let cfg = EngineConfig::default_paper();
        assert!(!cfg.exchange.allow_tradfi_perpetuals, "intentional default: TradFi off");
        let mut spec = ContractSpec::default_usdt_perp("XAUUSDT");
        spec.requires_tradfi_agreement = true;
        let specs = HashMap::from([(Symbol::new("XAUUSDT"), spec)]);
        let tickers = vec![Ticker24h {
            symbol: Symbol::new("XAUUSDT"),
            last_price: Decimal::new(2_600, 0),
            price_change_pct_24h: 2.0,
            quote_volume_24h: Decimal::new(500_000_000, 0),
            high_24h: Decimal::new(2_650, 0),
            low_24h: Decimal::new(2_550, 0),
            timestamp: Utc::now(),
        }];
        let blocked = HierarchicalScanner::new(cfg.scanner.clone());
        assert!(blocked
            .select_candidates_for_tier(&tickers, Some(&specs), None, None, false)
            .0
            .is_empty());
        let allowed = HierarchicalScanner::new(cfg.scanner)
            .with_allow_tradfi_perpetuals(true);
        assert_eq!(
            allowed
                .select_candidates_for_tier(&tickers, Some(&specs), None, None, false)
                .0
                .len(),
            1
        );
    }
}
