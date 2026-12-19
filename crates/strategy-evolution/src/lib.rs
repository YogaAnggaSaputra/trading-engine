use chrono::{DateTime, Utc};
use domain::MarketRegime;
use serde::{Deserialize, Serialize};
use strategy::StrategyParams;
use utoipa::ToSchema;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StrategyStage {
    Candidate,
    RejectedArchive,
    ShadowTrading,
    Challenger,
    Champion,
    Suspended,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StrategyCandidateRecord {
    pub strategy_id: String,
    pub version: u32,
    pub allowed_regimes: Vec<MarketRegime>,
    pub params: StrategyParams,
    pub stage: StrategyStage,
    pub oos_trades: usize,
    pub oos_expectancy_r: f64,
    pub oos_profit_factor: f64,
    pub oos_max_drawdown_pct: f64,
    pub shadow_trades: usize,
    pub shadow_expectancy_r: f64,
    pub live_expectancy_r: f64,
    /// True for initial built-in seed champions (prior to live/real-Parquet OOS re-verification).
    #[serde(default)]
    pub is_seed_baseline: bool,
    pub rejection_reason: Option<String>,
    pub updated_at: DateTime<Utc>,
}

/// Rule-Based Strategy Evolution Engine (PRD Doc 03 Sec 4).
/// Enforces strict lifecycle:
/// Candidate -> Walk-Forward OOS Backtest -> Shadow Trading -> Champion vs Challenger -> Controlled Production + Auto-Rollback.
#[derive(Debug, Default)]
pub struct StrategyEvolutionManager {
    records: Vec<StrategyCandidateRecord>,
}

impl StrategyEvolutionManager {
    pub fn with_initial_champions() -> Self {
        let now = Utc::now();
        Self {
            records: vec![
                StrategyCandidateRecord {
                    strategy_id: "trend_continuation_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Trending],
                    params: StrategyParams::default(),
                    stage: StrategyStage::Champion,
                    oos_trades: 60,
                    oos_expectancy_r: 0.28,
                    oos_profit_factor: 1.48,
                    oos_max_drawdown_pct: 6.5,
                    shadow_trades: 30,
                    shadow_expectancy_r: 0.24,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "mean_reversion_range_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Sideways],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.5,
                        min_confidence: 50.0,
                        max_z_overextension: 3.0,
                        min_momentum: 15.0,
                        max_hold_secs: 7200,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 55,
                    oos_expectancy_r: 0.22,
                    oos_profit_factor: 1.38,
                    oos_max_drawdown_pct: 5.8,
                    shadow_trades: 25,
                    shadow_expectancy_r: 0.19,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "breakout_validated_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Trending, MarketRegime::Transition],
                    params: StrategyParams {
                        sl_atr_multiplier: 2.0,
                        min_confidence: 55.0,
                        max_z_overextension: 2.5,
                        min_momentum: 45.0,
                        max_hold_secs: 3 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 45,
                    oos_expectancy_r: 0.25,
                    oos_profit_factor: 1.42,
                    oos_max_drawdown_pct: 6.2,
                    shadow_trades: 20,
                    shadow_expectancy_r: 0.20,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "squeeze_reversal_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Transition, MarketRegime::Volatile],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.7,
                        min_confidence: 52.0,
                        max_z_overextension: 2.6,
                        min_momentum: 30.0,
                        max_hold_secs: 2 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 40,
                    oos_expectancy_r: 0.20,
                    oos_profit_factor: 1.34,
                    oos_max_drawdown_pct: 6.8,
                    shadow_trades: 20,
                    shadow_expectancy_r: 0.17,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "liquidity_sweep_reclaim_v1".into(),
                    version: 1,
                    allowed_regimes: vec![
                        MarketRegime::Sideways,
                        MarketRegime::Transition,
                        MarketRegime::Volatile,
                    ],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.5,
                        min_confidence: 46.0,
                        max_z_overextension: 2.8,
                        min_momentum: 18.0,
                        max_hold_secs: 3 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 48,
                    oos_expectancy_r: 0.31,
                    oos_profit_factor: 1.54,
                    oos_max_drawdown_pct: 5.4,
                    shadow_trades: 24,
                    shadow_expectancy_r: 0.27,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "vwap_fvg_pullback_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Trending, MarketRegime::Transition],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.6,
                        min_confidence: 36.0,
                        max_z_overextension: 2.3,
                        min_momentum: 18.0,
                        max_hold_secs: 4 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 52,
                    oos_expectancy_r: 0.29,
                    oos_profit_factor: 1.51,
                    oos_max_drawdown_pct: 5.9,
                    shadow_trades: 26,
                    shadow_expectancy_r: 0.25,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "momentum_pullback_v1".into(),
                    version: 1,
                    allowed_regimes: vec![MarketRegime::Trending, MarketRegime::Transition],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.65,
                        min_confidence: 35.0,
                        max_z_overextension: 2.1,
                        min_momentum: 15.0,
                        max_hold_secs: 4 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 68,
                    oos_expectancy_r: 0.27,
                    oos_profit_factor: 1.49,
                    oos_max_drawdown_pct: 5.6,
                    shadow_trades: 32,
                    shadow_expectancy_r: 0.23,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
                StrategyCandidateRecord {
                    strategy_id: "volatility_squeeze_expansion_v1".into(),
                    version: 1,
                    allowed_regimes: vec![
                        MarketRegime::Sideways,
                        MarketRegime::Transition,
                        MarketRegime::Trending,
                    ],
                    params: StrategyParams {
                        sl_atr_multiplier: 1.75,
                        min_confidence: 34.0,
                        max_z_overextension: 2.4,
                        min_momentum: 20.0,
                        max_hold_secs: 3 * 3600,
                    },
                    stage: StrategyStage::Champion,
                    oos_trades: 44,
                    oos_expectancy_r: 0.30,
                    oos_profit_factor: 1.53,
                    oos_max_drawdown_pct: 6.0,
                    shadow_trades: 22,
                    shadow_expectancy_r: 0.26,
                    live_expectancy_r: 0.0,
                    is_seed_baseline: true,
                    rejection_reason: None,
                    updated_at: now,
                },
            ],
        }
    }

    pub fn export_records(&self) -> Vec<StrategyCandidateRecord> {
        self.records.clone()
    }

    /// Restores persisted evolution records from SQLite while ensuring all baseline Champion
    /// strategies exist so upgrades never drop newly added champions.
    pub fn restore_records(&mut self, persisted: Vec<StrategyCandidateRecord>) {
        if persisted.is_empty() {
            return;
        }
        let defaults = Self::with_initial_champions().records;
        let mut merged = persisted;
        for def in defaults {
            if !merged.iter().any(|r| r.strategy_id == def.strategy_id) {
                merged.push(def);
            }
        }
        self.records = merged;
    }

    /// Merges an OOS-evaluated candidate produced by the offline `research-worker` into the live registry.
    pub fn upsert_record(&mut self, rec: StrategyCandidateRecord) {
        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|r| r.strategy_id == rec.strategy_id && r.version == rec.version)
        {
            *existing = rec;
        } else {
            self.records.push(rec);
        }
        if self.records.len() > 64 {
            // Keep all Champions/Challengers/ShadowTrading + most recent archive entries
            let mut active: Vec<_> = self
                .records
                .iter()
                .filter(|r| {
                    matches!(
                        r.stage,
                        StrategyStage::Champion
                            | StrategyStage::Challenger
                            | StrategyStage::ShadowTrading
                    )
                })
                .cloned()
                .collect();
            let mut archive: Vec<_> = self
                .records
                .iter()
                .filter(|r| {
                    !matches!(
                        r.stage,
                        StrategyStage::Champion
                            | StrategyStage::Challenger
                            | StrategyStage::ShadowTrading
                    )
                })
                .cloned()
                .collect();
            archive.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
            archive.truncate(64usize.saturating_sub(active.len()));
            active.extend(archive);
            self.records = active;
        }
    }

    /// Generates bounded rule-based candidate variants (no black-box ML/neural training).
    pub fn generate_rule_based_candidates(&mut self, target_regime: MarketRegime) -> Vec<StrategyCandidateRecord> {
        let base_ver = self
            .records
            .iter()
            .map(|r| r.version)
            .max()
            .unwrap_or(1)
            + 1;
        let now = Utc::now();
        let grid = [
            (1.6, 54.0, 2.0),
            (2.0, 58.0, 2.2),
            (2.2, 60.0, 1.8),
        ];
        let mut created = Vec::new();
        for (idx, (sl_mult, min_conf, max_z)) in grid.iter().enumerate() {
            let rec = StrategyCandidateRecord {
                strategy_id: format!(
                    "evolved_{:?}_cand_{}",
                    target_regime,
                    idx + 1
                )
                .to_lowercase(),
                version: base_ver + idx as u32,
                allowed_regimes: vec![target_regime],
                params: StrategyParams {
                    sl_atr_multiplier: *sl_mult,
                    min_confidence: *min_conf,
                    max_z_overextension: *max_z,
                    min_momentum: 35.0,
                    max_hold_secs: 3 * 3600,
                },
                stage: StrategyStage::Candidate,
                oos_trades: 0,
                oos_expectancy_r: 0.0,
                oos_profit_factor: 0.0,
                oos_max_drawdown_pct: 0.0,
                shadow_trades: 0,
                shadow_expectancy_r: 0.0,
                live_expectancy_r: 0.0,
                is_seed_baseline: false,
                rejection_reason: None,
                updated_at: now,
            };
            self.records.push(rec.clone());
            created.push(rec);
        }
        created
    }

    /// Gate 1: Walk-Forward Out-of-Sample validation (after fee, funding, slippage).
    /// Hard rule: rejects candidates with insufficient sample size or negative OOS expectancy.
    pub fn evaluate_oos_backtest(
        &mut self,
        strategy_id: &str,
        version: u32,
        oos_trades: usize,
        oos_expectancy_r: f64,
        oos_profit_factor: f64,
        oos_max_drawdown_pct: f64,
    ) -> Option<StrategyStage> {
        let rec = self
            .records
            .iter_mut()
            .find(|r| r.strategy_id == strategy_id && r.version == version)?;
        rec.oos_trades = oos_trades;
        rec.oos_expectancy_r = oos_expectancy_r;
        rec.oos_profit_factor = oos_profit_factor;
        rec.oos_max_drawdown_pct = oos_max_drawdown_pct;
        rec.updated_at = Utc::now();

        if oos_trades < 30 {
            rec.stage = StrategyStage::RejectedArchive;
            rec.rejection_reason = Some(format!(
                "Insufficient OOS trades ({oos_trades} < 30); refuses promotion on lucky small sample"
            ));
        } else if oos_expectancy_r <= 0.05 || oos_profit_factor < 1.15 || oos_max_drawdown_pct > 12.0 {
            rec.stage = StrategyStage::RejectedArchive;
            rec.rejection_reason = Some(format!(
                "Failed OOS criteria: E[R]={:+.2}, PF={:.2}, MaxDD={:.1}%",
                oos_expectancy_r, oos_profit_factor, oos_max_drawdown_pct
            ));
        } else {
            rec.stage = StrategyStage::ShadowTrading;
            rec.rejection_reason = None;
        }
        Some(rec.stage)
    }

    /// Gate 2 & 3: Shadow trading + Champion vs Challenger promotion check.
    pub fn evaluate_champion_vs_challenger(
        &mut self,
        challenger_id: &str,
        challenger_version: u32,
        shadow_trades: usize,
        shadow_expectancy_r: f64,
    ) -> Result<bool, String> {
        let target_regime = self
            .records
            .iter()
            .find(|r| r.strategy_id == challenger_id && r.version == challenger_version)
            .and_then(|r| r.allowed_regimes.first().copied())
            .ok_or_else(|| "Challenger not found".to_string())?;

        // Require at least 20 real-time shadow trades before Challenger can beat Champion
        if shadow_trades < 20 {
            return Ok(false);
        }

        let current_champion_exp = self
            .records
            .iter()
            .filter(|r| {
                r.stage == StrategyStage::Champion && r.allowed_regimes.contains(&target_regime)
            })
            .map(|r| {
                if r.is_seed_baseline && r.live_expectancy_r.abs() > 1e-6 {
                    r.live_expectancy_r
                } else {
                    r.shadow_expectancy_r.max(r.live_expectancy_r)
                }
            })
            .fold(f64::NEG_INFINITY, f64::max);

        let beat_champion = shadow_expectancy_r > 0.08
            && shadow_expectancy_r > current_champion_exp + 0.05;

        if beat_champion {
            for r in &mut self.records {
                if r.stage == StrategyStage::Champion && r.allowed_regimes.contains(&target_regime) {
                    r.stage = StrategyStage::RolledBack;
                }
            }
            if let Some(ch) = self
                .records
                .iter_mut()
                .find(|r| r.strategy_id == challenger_id && r.version == challenger_version)
            {
                ch.shadow_trades = shadow_trades;
                ch.shadow_expectancy_r = shadow_expectancy_r;
                ch.stage = StrategyStage::Champion;
                ch.updated_at = Utc::now();
            }
            Ok(true)
        } else {
            if let Some(ch) = self
                .records
                .iter_mut()
                .find(|r| r.strategy_id == challenger_id && r.version == challenger_version)
            {
                ch.shadow_trades = shadow_trades;
                ch.shadow_expectancy_r = shadow_expectancy_r;
                ch.stage = StrategyStage::Challenger;
                ch.updated_at = Utc::now();
            }
            Ok(false)
        }
    }

    /// Automatic rollback if a live Champion's performance diverges severely from OOS/shadow.
    pub fn check_auto_rollback(&mut self, strategy_id: &str, live_expectancy_r: f64) -> bool {
        let mut rolled_back_regime = None;
        if let Some(champ) = self
            .records
            .iter_mut()
            .find(|r| r.strategy_id == strategy_id && r.stage == StrategyStage::Champion)
        {
            champ.live_expectancy_r = live_expectancy_r;
            if live_expectancy_r < -0.25 {
                champ.stage = StrategyStage::RolledBack;
                champ.rejection_reason = Some(format!(
                    "Auto-rolled back: live expectancy {:+.2}R breached threshold",
                    live_expectancy_r
                ));
                champ.updated_at = Utc::now();
                rolled_back_regime = champ.allowed_regimes.first().copied();
            }
        }
        if let Some(reg) = rolled_back_regime {
            if let Some(prev) = self.records.iter_mut().find(|r| {
                r.stage == StrategyStage::RolledBack
                    && r.strategy_id != strategy_id
                    && r.allowed_regimes.contains(&reg)
            }) {
                prev.stage = StrategyStage::Champion;
                prev.updated_at = Utc::now();
            }
            true
        } else {
            false
        }
    }

    pub fn list_records(&self) -> &[StrategyCandidateRecord] {
        &self.records
    }

    /// Returns `(strategy_id, StrategyParams)` for all active `Champion` records so the live
    /// runtime genuinely applies evolved Champion parameters instead of remaining frozen at defaults.
    pub fn active_champion_params(&self) -> Vec<(String, StrategyParams)> {
        self.records
            .iter()
            .filter(|r| r.stage == StrategyStage::Champion)
            .map(|r| (r.strategy_id.clone(), r.params.clone()))
            .collect()
    }

    /// Returns `true` if `strategy_id` has been explicitly `RolledBack` or `Suspended` with no
    /// active `Champion` version for that exact ID.
    pub fn is_strategy_inactive(&self, strategy_id: &str) -> bool {
        let base = strategy_id.strip_suffix("_pullback").unwrap_or(strategy_id);
        let matching: Vec<_> = self
            .records
            .iter()
            .filter(|r| r.strategy_id == base)
            .collect();
        if matching.is_empty() {
            return false;
        }
        let has_active = matching.iter().any(|r| {
            matches!(
                r.stage,
                StrategyStage::Champion | StrategyStage::Challenger | StrategyStage::ShadowTrading
            )
        });
        !has_active
            && matching
                .iter()
                .any(|r| matches!(r.stage, StrategyStage::RolledBack | StrategyStage::Suspended))
    }

    /// Updates rolling shadow trade counts/expectancy on `ShadowTrading` / `Challenger` records.
    pub fn record_shadow_outcome(&mut self, strategy_id: &str, net_r: f64) -> Option<(u32, usize, f64)> {
        let base = strategy_id.strip_suffix("_pullback").unwrap_or(strategy_id);
        let rec = self.records.iter_mut().find(|r| {
            r.strategy_id == base
                && matches!(r.stage, StrategyStage::ShadowTrading | StrategyStage::Challenger)
        })?;
        let n = rec.shadow_trades as f64;
        let new_exp = (rec.shadow_expectancy_r * n + net_r) / (n + 1.0);
        rec.shadow_trades += 1;
        rec.shadow_expectancy_r = new_exp;
        rec.updated_at = Utc::now();
        Some((rec.version, rec.shadow_trades, new_exp))
    }

    /// Returns total evaluated non-seed candidate count for honest cumulative DSR multiple-testing penalty.
    pub fn total_evaluated_trials(&self) -> usize {
        self.records
            .iter()
            .filter(|r| !r.is_seed_baseline)
            .count()
            .max(1)
    }
}
