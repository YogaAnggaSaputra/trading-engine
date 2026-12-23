//! Deterministic adaptive-momentum layer (Phase 2-4): discovery ignition,
//! momentum features + early/established/exhausted classification, three
//! symmetric entry setups, risk-adjusted ranking, pre-tournament sizing
//! feasibility, and shadow rehabilitation eligibility.
//!
//! Integrated from Gaby's standalone `trading-momentum` Phase 3 crate
//! (37 tests) and adapted to host types (`domain::Side`, `domain::Candle`
//! via [`types::Bar`]); see AUDIT.md §9 and Gaby design v1 §2-4 / v2.
//! No LLM/ML, no network, no async, nothing here can place an order or
//! start the engine. Thresholds are starting points for backtest/paper
//! validation, not validated production values.
//!
//! Wiring (runtime, 5s cycle): `discovery::score_universe` ->
//! `discovery::check_feasibility` -> `discovery::select_funnel` (quotas
//! 20/15/10/5) -> `bundle::compute_features` + `momentum::classify` ->
//! `strategy` structure detectors -> `entry::evaluate_*` ->
//! `entry::SignalDedup`/`Cooldowns` -> `sizing::check_sizing` ->
//! `ranking::rank` -> risk/execution (other owners).

pub mod bundle;
pub mod discovery;
pub mod entry;
pub mod features;
pub mod momentum;
pub mod ranking;
pub mod regime;
pub mod reasons;
pub mod rehab;
pub mod sizing;
pub mod types;

pub use bundle::{compute_features, FeatureConfig, MomentumFeatures};
pub use momentum::{EntryPermission, MomentumClass, MomentumStage, StageConfig};
pub use reasons::NoTradeReason;
pub use types::{Bar, Side};
