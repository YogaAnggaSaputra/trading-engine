//! Pure, deterministic exchange-protection logic (Phase 1).
//! Decimal/tick/lot tolerances only — never float equality.
//! Locked order params (Shafina): Hard SL = STOP_MARKET reduce-only
//! explicit qty, MARK_PRICE, priceProtect, algoOrder CONDITIONAL,
//! client prefix HSL_; TP1_ TAKE_PROFIT_MARKET; WTP_ windfall ceiling.
//! No closePosition, no positionSide (one-way mode).
use domain::{ContractSpec, DomainError, OrderFill, OrderSide, OrderStatus, OrderType, Side, Symbol};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtectiveRole { HardSl, Tp1, WindfallCeiling }
impl ProtectiveRole {
    pub fn prefix(self) -> &'static str {
        match self { Self::HardSl => "HSL", Self::Tp1 => "TP1", Self::WindfallCeiling => "WTP" }
    }
    pub fn order_type(self) -> OrderType {
        match self { Self::HardSl => OrderType::StopMarket, _ => OrderType::TakeProfitMarket }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProtectiveIntent {
    pub role: ProtectiveRole,
    pub client_order_id: String,
    pub symbol: Symbol,
    pub side: OrderSide,
    pub quantity: Decimal,
    pub trigger_price: Decimal,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verification {
    VerifiedResting { exchange_order_id: String, exchange_algo_id: Option<String> },
    NotFound,
    Mismatch { reasons: Vec<String> },
}
impl Verification { pub fn is_verified(&self) -> bool { matches!(self, Self::VerifiedResting { .. }) } }

/// Single resting-verification predicate. Exact client id match; symbol,
/// side, order type, reduce-only, qty (<=1 lot), trigger (<=1 tick) and
/// resting status must all match. Unreported fields are mismatches —
/// API acceptance alone is never proof of protection.
pub fn verify_resting(intent: &ProtectiveIntent, orders: &[OrderFill], lot_size: Decimal, tick_size: Decimal) -> Verification {
    let Some(o) = orders.iter().find(|o| o.client_order_id == intent.client_order_id) else {
        return Verification::NotFound;
    };
    let mut reasons = Vec::new();
    if o.symbol != intent.symbol { reasons.push(format!("symbol {} != {}", o.symbol, intent.symbol)); }
    if o.side != intent.side { reasons.push(format!("side {:?} != {:?}", o.side, intent.side)); }
    match o.order_type {
        Some(t) if t == intent.role.order_type() => {}
        Some(t) => reasons.push(format!("order_type {t:?} != {:?}", intent.role.order_type())),
        None => reasons.push("order_type unreported".into()),
    }
    match o.reduce_only {
        Some(true) => {}
        Some(false) => reasons.push("reduce_only=false".into()),
        None => reasons.push("reduce_only unreported".into()),
    }
    // Remaining qty = requested - filled (partially filled protective order).
    let remaining = (o.requested_qty - o.filled_qty).max(Decimal::ZERO);
    if (remaining - intent.quantity).abs() > lot_size.abs() {
        reasons.push(format!("qty remaining {remaining} != {} (tol {lot_size})", intent.quantity));
    }
    match o.trigger_price {
        Some(tp) if tp > Decimal::ZERO && (tp - intent.trigger_price).abs() <= tick_size.abs() => {}
        Some(tp) => reasons.push(format!("trigger {tp} != {} (tol {tick_size})", intent.trigger_price)),
        None => reasons.push("trigger_price unreported".into()),
    }
    if !o.status.is_resting() { reasons.push(format!("status {:?} not resting", o.status)); }
    if reasons.is_empty() {
        Verification::VerifiedResting { exchange_order_id: o.exchange_order_id.clone(), exchange_algo_id: o.exchange_algo_id.clone() }
    } else {
        Verification::Mismatch { reasons }
    }
}

/// active_sl may only tighten toward profit/BE, never widen past hard_sl.
pub fn active_sl_is_valid(side: Side, hard_sl: Decimal, active_sl: Decimal) -> bool {
    match side { Side::Long => active_sl >= hard_sl, Side::Short => active_sl <= hard_sl }
}

/// -2021 retry trigger (Alfi geometry correction, 19-test module):
/// attempt 0 = base trigger; attempt 1 = one tick TOWARD entry
/// (tightening, never widening past the immutable hard_sl baseline).
/// If that still rejects, caller emergency-closes — widening beyond
/// baseline is never an option.
pub fn sl_retry_trigger(side: Side, base_trigger: Decimal, hard_sl_baseline: Decimal, tick_size: Decimal) -> Option<Decimal> {
    let tick = tick_size.abs();
    if tick <= Decimal::ZERO { return None; }
    let candidate = match side {
        Side::Long => base_trigger + tick,
        Side::Short => base_trigger - tick,
    };
    if candidate <= Decimal::ZERO { return None; }
    if active_sl_is_valid(side, hard_sl_baseline, candidate) { Some(candidate.normalize()) } else { None }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorClass { Transient, Ambiguous, Permanent, StateConflict, RateLimited, ImmediateTrigger }

pub fn classify_exchange_code(code: Option<i64>, http_status: Option<u16>) -> ErrorClass {
    match http_status {
        Some(429) | Some(418) => return ErrorClass::RateLimited,
        Some(s) if s >= 500 => return ErrorClass::Transient,
        _ => {}
    }
    match code {
        Some(-2021) => ErrorClass::ImmediateTrigger,
        // -4120: conditional order on wrong endpoint — permanent until fixed.
        Some(-4120) => ErrorClass::Permanent,
        Some(-1021) => ErrorClass::Transient, // clock drift: resync + retry
        Some(-2022) | Some(-2011) | Some(-2013) => ErrorClass::StateConflict,
        Some(-1003) => ErrorClass::RateLimited,
        Some(-1000) | Some(-1001) | Some(-1006) | Some(-1007) => ErrorClass::Ambiguous,
        Some(c) if (-4999..=-4000).contains(&c) || (-1999..=-1100).contains(&c) => ErrorClass::Permanent,
        Some(_) => ErrorClass::Permanent,
        None => ErrorClass::Ambiguous,
    }
}

pub fn classify_error(err: &DomainError) -> ErrorClass {
    match err {
        DomainError::RateLimited { .. } => ErrorClass::RateLimited,
        DomainError::StopLossRejected(_) => ErrorClass::ImmediateTrigger,
        DomainError::DuplicateOrder(_) => ErrorClass::StateConflict,
        DomainError::Validation(_) | DomainError::Config(_) | DomainError::RiskViolation(_)
        | DomainError::HardSlViolation(_) | DomainError::Security(_) => ErrorClass::Permanent,
        DomainError::Exchange(msg) => {
            let m = msg.to_lowercase();
            if m.contains("-2021") || m.contains("immediately trigger") { return ErrorClass::ImmediateTrigger; }
            if m.contains("-4120") { return ErrorClass::Permanent; }
            if m.contains("-1021") { return ErrorClass::Transient; }
            if m.contains("-2022") || m.contains("reduceonly") && m.contains("reject") { return ErrorClass::StateConflict; }
            if m.contains("429") || m.contains("418") || m.contains("rate limit") { return ErrorClass::RateLimited; }
            if m.contains("timeout") || m.contains("timed out") || m.contains("connection reset")
                || m.contains("connection closed") || m.contains("broken pipe") || m.contains("eof") {
                return ErrorClass::Ambiguous;
            }
            if m.contains("503") || m.contains("502") || m.contains("504") || m.contains("500") {
                return ErrorClass::Transient;
            }
            // Extract a Binance numeric code if present, e.g. {"code":-4164,...}
            if let Some(pos) = m.find("\"code\"") {
                let rest: String = m[pos..].chars().filter(|c| c.is_ascii_digit() || *c == '-').take(8).collect();
                if let Ok(code) = rest.trim_start_matches('-').parse::<i64>() {
                    return classify_exchange_code(Some(-code), None);
                }
            }
            ErrorClass::Ambiguous
        }
        _ => ErrorClass::Ambiguous,
    }
}

impl ErrorClass {
    /// Bounded retry allowed (after ambiguity resolution where required).
    pub fn is_retryable(self) -> bool {
        matches!(self, Self::Transient | Self::RateLimited | Self::Ambiguous | Self::ImmediateTrigger)
    }
}

/// Deterministic backoff: base * 2^attempt capped, + hash jitter (no RNG).
pub fn backoff_ms(attempt: u32, base_ms: u64, cap_ms: u64, jitter_seed: u64) -> u64 {
    let exp = base_ms.saturating_mul(1u64 << attempt.min(10));
    let capped = exp.min(cap_ms.max(base_ms));
    let jitter = if capped > 0 { jitter_seed % (capped / 4).max(1) } else { 0 };
    capped + jitter
}

/// Deterministic idempotency key from intent parts (hash, no Uuid).
pub fn deterministic_idempotency_key(parts: &[&str]) -> String {
    security::sha256_hex(parts.join("\u{1f}").as_bytes())
}

/// Deterministic client order id with v11 prefixes (HSL_/TP1_/WTP_/ENT_).
/// Generation 0 = hash(intent); generation only rises after reconciliation
/// proves the previous order absent/terminal.
pub fn deterministic_client_id(prefix: &str, intent_key: &str, generation: u32) -> String {
    if generation == 0 {
        format!("{prefix}_{}", &security::sha256_hex(intent_key.as_bytes())[..28])
    } else {
        let material = format!("{intent_key}\u{1f}gen{generation}");
        format!("{prefix}_{}", &security::sha256_hex(material.as_bytes())[..28])
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CloseOutcome {
    FullyClosed,
    PartiallyClosed { remaining_qty: Decimal },
    NoFill,
    Overfilled { excess_qty: Decimal },
}

/// Finalize/cancel-all is allowed ONLY on FullyClosed (+ flat re-query).
pub fn evaluate_close(position_qty_before: Decimal, filled_qty: Decimal, lot_size: Decimal) -> CloseOutcome {
    let lot = lot_size.abs();
    if filled_qty <= Decimal::ZERO { return CloseOutcome::NoFill; }
    if filled_qty > position_qty_before + lot {
        return CloseOutcome::Overfilled { excess_qty: filled_qty - position_qty_before };
    }
    let remaining = position_qty_before - filled_qty;
    if remaining <= lot { CloseOutcome::FullyClosed }
    else { CloseOutcome::PartiallyClosed { remaining_qty: remaining } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceSlOutcome {
    /// New verified resting; cancel old next.
    ReplaceVerifiedCancelOld,
    /// New failed, old still resting: keep old, alert, reschedule.
    KeepOldAndAlert,
    /// Neither verified resting: emergency close + halt + alert.
    UnprotectedEmergencyClose,
    /// Exchange state unknown: reconcile before any further submit.
    UnknownReconcileFirst,
}
pub fn evaluate_replace_sl(new_verification: &Verification, old_still_resting: Option<bool>) -> ReplaceSlOutcome {
    if new_verification.is_verified() { return ReplaceSlOutcome::ReplaceVerifiedCancelOld; }
    match old_still_resting {
        Some(true) => ReplaceSlOutcome::KeepOldAndAlert,
        Some(false) => ReplaceSlOutcome::UnprotectedEmergencyClose,
        None => ReplaceSlOutcome::UnknownReconcileFirst,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimeoutResolution {
    LandedVerified,
    ProvenAbsentSafeToRetry,
    StillUnknownDoNotRetry,
}
/// After a submit timeout: query first. `orders=None` = query failed.
pub fn resolve_submit_timeout(intent: &ProtectiveIntent, orders: Option<&[OrderFill]>, lot_size: Decimal, tick_size: Decimal) -> TimeoutResolution {
    match orders {
        None => TimeoutResolution::StillUnknownDoNotRetry,
        Some(list) => match verify_resting(intent, list, lot_size, tick_size) {
            Verification::VerifiedResting { .. } => TimeoutResolution::LandedVerified,
            Verification::NotFound => TimeoutResolution::ProvenAbsentSafeToRetry,
            Verification::Mismatch { .. } => TimeoutResolution::StillUnknownDoNotRetry,
        },
    }
}

/// TP-fail policy. Design choice (needs Yoga confirmation): hold + alert
/// while Hard SL is verified; reconciliation keeps restoring TP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TpFailurePolicy { #[default] HoldWithAlert, EmergencyClose }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TpFailureAction { HoldWithAlert, EmergencyClose }
pub fn decide_tp_failure(sl_verified: bool, policy: TpFailurePolicy) -> TpFailureAction {
    if !sl_verified { return TpFailureAction::EmergencyClose; }
    match policy {
        TpFailurePolicy::HoldWithAlert => TpFailureAction::HoldWithAlert,
        TpFailurePolicy::EmergencyClose => TpFailureAction::EmergencyClose,
    }
}

/// Reservation lifecycle (SQLite orders.status values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReservationState { New, Sent, Filled, Failed, Unknown }
impl ReservationState {
    pub fn as_status(self) -> &'static str {
        match self { Self::New => "NEW", Self::Sent => "SENT", Self::Filled => "FILLED", Self::Failed => "FAILED", Self::Unknown => "UNKNOWN" }
    }
    pub fn can_transition_to(self, next: Self) -> bool {
        use ReservationState::*;
        matches!((self, next),
            (New, Sent) | (New, Failed) | (New, Unknown)
            | (Sent, Filled) | (Sent, Failed) | (Sent, Unknown)
            | (Unknown, Sent) | (Unknown, Filled) | (Unknown, Failed))
    }
    pub fn for_error(class: ErrorClass) -> Self {
        match class {
            ErrorClass::Permanent | ErrorClass::ImmediateTrigger => Self::Failed,
            ErrorClass::Ambiguous | ErrorClass::Transient | ErrorClass::RateLimited => Self::Unknown,
            ErrorClass::StateConflict => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RestoreAction {
    Verified { role: ProtectiveRole, client_order_id: String },
    RestoreMissing { role: ProtectiveRole },
    ReplaceMismatch { role: ProtectiveRole, existing_client_order_id: String, reasons: Vec<String> },
    CancelOrphan { client_order_id: String },
}

/// Pure protection reconciliation for one position: expected intents vs
/// merged ordinary+algo open orders. Unknown HSL_/TP1_/WTP_ orders that
/// are not an expected intent are orphans/duplicates to cancel (caller
/// must install+verify replacement BEFORE cancelling a mismatched SL).
pub fn reconcile_protection(expected: &[ProtectiveIntent], orders: &[OrderFill], lot_size: Decimal, tick_size: Decimal) -> Vec<RestoreAction> {
    let mut actions = Vec::new();
    for intent in expected {
        match verify_resting(intent, orders, lot_size, tick_size) {
            Verification::VerifiedResting { .. } => actions.push(RestoreAction::Verified {
                role: intent.role, client_order_id: intent.client_order_id.clone() }),
            Verification::NotFound => {
                // A same-role order with a different cid may be the stale
                // one to replace rather than a pure missing restore.
                let prefix = format!("{}_", intent.role.prefix());
                if let Some(stale) = orders.iter().find(|o| o.symbol == intent.symbol
                    && o.client_order_id.starts_with(&prefix)
                    && o.client_order_id != intent.client_order_id) {
                    actions.push(RestoreAction::ReplaceMismatch {
                        role: intent.role,
                        existing_client_order_id: stale.client_order_id.clone(),
                        reasons: vec!["expected client id not resting; same-role order present".into()],
                    });
                } else {
                    actions.push(RestoreAction::RestoreMissing { role: intent.role });
                }
            }
            Verification::Mismatch { reasons } => actions.push(RestoreAction::ReplaceMismatch {
                role: intent.role, existing_client_order_id: intent.client_order_id.clone(), reasons }),
        }
    }
    let expected_ids: Vec<&str> = expected.iter().map(|i| i.client_order_id.as_str()).collect();
    for o in orders {
        let protective = ["HSL_", "TP1_", "WTP_"].iter().any(|p| o.client_order_id.starts_with(p));
        if protective && !expected_ids.contains(&o.client_order_id.as_str())
            && !actions.iter().any(|a| matches!(a, RestoreAction::ReplaceMismatch { existing_client_order_id, .. } if existing_client_order_id == &o.client_order_id)) {
            actions.push(RestoreAction::CancelOrphan { client_order_id: o.client_order_id.clone() });
        }
    }
    actions
}

/// Contract-spec freshness gate: stale specs (or silent hardcoded
/// fallbacks, which carry a fresh timestamp but default values) must
/// block live entry. Caller passes `is_fallback` when spec came from
/// `ContractSpec::default_usdt_perp` rather than exchangeInfo refresh
/// (6h cadence in runtime). Returns Err(reason) when blocked.
pub fn spec_freshness_gate(
    spec: &ContractSpec,
    now: chrono::DateTime<chrono::Utc>,
    max_age_secs: i64,
    is_hardcoded_fallback: bool,
    live: bool,
) -> Result<(), String> {
    if !live { return Ok(()); }
    if is_hardcoded_fallback {
        return Err(format!("spec for {} is hardcoded fallback, not exchangeInfo; live entry blocked", spec.symbol));
    }
    let age = (now - spec.updated_at).num_seconds();
    if age < 0 || age > max_age_secs {
        return Err(format!("spec for {} stale: age {age}s > {max_age_secs}s; live entry blocked", spec.symbol));
    }
    Ok(())
}

pub fn is_resting_status(s: OrderStatus) -> bool { s.is_resting() }

#[cfg(test)]
mod tests {
    use super::*;
    fn dec(v: i64, s: u32) -> Decimal { Decimal::new(v, s) }
    fn intent() -> ProtectiveIntent {
        ProtectiveIntent { role: ProtectiveRole::HardSl, client_order_id: "HSL_abc".into(),
            symbol: Symbol::new("BTCUSDT"), side: OrderSide::Sell, quantity: dec(15,1), trigger_price: dec(90000,0) }
    }
    fn order() -> OrderFill {
        OrderFill { client_order_id: "HSL_abc".into(), exchange_order_id: "1".into(),
            symbol: Symbol::new("BTCUSDT"), side: OrderSide::Sell, requested_qty: dec(15,1),
            filled_qty: Decimal::ZERO, avg_price: Decimal::ZERO, fee_usdt: Decimal::ZERO,
            status: OrderStatus::New, timestamp: chrono::Utc::now(),
            order_type: Some(OrderType::StopMarket), reduce_only: Some(true),
            trigger_price: Some(dec(90000,0)), exchange_algo_id: Some("99".into()) }
    }
    #[test] fn verify_exact_match() {
        assert!(verify_resting(&intent(), &[order()], dec(1,3), dec(1,1)).is_verified());
    }
    #[test] fn verify_mismatches() {
        let lot = dec(1,3); let tick = dec(1,1);
        assert_eq!(verify_resting(&intent(), &[], lot, tick), Verification::NotFound);
        let mut o = order(); o.requested_qty = dec(1,0);
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        let mut o = order(); o.trigger_price = Some(dec(89000,0));
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        let mut o = order(); o.side = OrderSide::Buy;
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        let mut o = order(); o.status = OrderStatus::Unknown;
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        let mut o = order(); o.reduce_only = None;
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        let mut o = order(); o.trigger_price = None;
        assert!(matches!(verify_resting(&intent(), &[o], lot, tick), Verification::Mismatch{..}));
        // within 1 lot / 1 tick passes
        let mut o = order(); o.requested_qty = dec(1501,3); o.trigger_price = Some(dec(900001,1));
        assert!(verify_resting(&intent(), &[o], lot, tick).is_verified());
    }
    #[test] fn retry_classification() {
        assert_eq!(classify_exchange_code(Some(-4120), None), ErrorClass::Permanent);
        assert_eq!(classify_exchange_code(Some(-2021), None), ErrorClass::ImmediateTrigger);
        assert_eq!(classify_exchange_code(None, Some(429)), ErrorClass::RateLimited);
        assert_eq!(classify_exchange_code(None, Some(503)), ErrorClass::Transient);
        assert_eq!(classify_error(&DomainError::Exchange("request timeout".into())), ErrorClass::Ambiguous);
        assert!(!ErrorClass::Permanent.is_retryable());
    }
    #[test] fn idempotency_deterministic() {
        let k1 = deterministic_idempotency_key(&["BTCUSDT","LONG","setup1"]);
        let k2 = deterministic_idempotency_key(&["BTCUSDT","LONG","setup1"]);
        assert_eq!(k1, k2);
        assert_eq!(deterministic_client_id("HSL", &k1, 0), deterministic_client_id("HSL", &k2, 0));
        assert_ne!(deterministic_client_id("HSL", &k1, 0), deterministic_client_id("HSL", &k1, 1));
        assert!(deterministic_client_id("HSL", &k1, 0).starts_with("HSL_"));
    }
    #[test] fn sl_retry_tightens_one_tick_never_widens() {
        assert_eq!(sl_retry_trigger(Side::Long, dec(90000,0), dec(90000,0), dec(10,0)), Some(dec(90010,0)));
        assert_eq!(sl_retry_trigger(Side::Short, dec(90000,0), dec(90000,0), dec(10,0)), Some(dec(89990,0)));
        // result always satisfies active_sl invariant vs baseline
        assert!(active_sl_is_valid(Side::Long, dec(90000,0), dec(90010,0)));
    }
    #[test] fn close_and_replace_and_timeout() {
        assert_eq!(evaluate_close(dec(10,0), dec(10,0), dec(1,3)), CloseOutcome::FullyClosed);
        assert!(matches!(evaluate_close(dec(10,0), dec(4,0), dec(1,3)), CloseOutcome::PartiallyClosed{..}));
        assert_eq!(evaluate_close(dec(10,0), Decimal::ZERO, dec(1,3)), CloseOutcome::NoFill);
        assert_eq!(evaluate_replace_sl(&Verification::NotFound, Some(true)), ReplaceSlOutcome::KeepOldAndAlert);
        assert_eq!(evaluate_replace_sl(&Verification::NotFound, Some(false)), ReplaceSlOutcome::UnprotectedEmergencyClose);
        assert_eq!(resolve_submit_timeout(&intent(), None, dec(1,3), dec(1,1)), TimeoutResolution::StillUnknownDoNotRetry);
        assert_eq!(resolve_submit_timeout(&intent(), Some(&[]), dec(1,3), dec(1,1)), TimeoutResolution::ProvenAbsentSafeToRetry);
        assert_eq!(decide_tp_failure(true, TpFailurePolicy::HoldWithAlert), TpFailureAction::HoldWithAlert);
        assert_eq!(decide_tp_failure(false, TpFailurePolicy::HoldWithAlert), TpFailureAction::EmergencyClose);
    }
    #[test] fn spec_freshness_gate_blocks_stale_and_fallback_live() {
        let mut spec = ContractSpec::default_usdt_perp("BTCUSDT");
        let now = chrono::Utc::now();
        assert!(spec_freshness_gate(&spec, now, 21600, false, true).is_ok());
        assert!(spec_freshness_gate(&spec, now, 21600, true, true).is_err());
        spec.updated_at = now - chrono::Duration::hours(7);
        assert!(spec_freshness_gate(&spec, now, 21600, false, true).is_err());
        assert!(spec_freshness_gate(&spec, now, 21600, true, false).is_ok());
    }
    #[test] fn reservation_transitions() {
        assert!(ReservationState::New.can_transition_to(ReservationState::Sent));
        assert!(ReservationState::Unknown.can_transition_to(ReservationState::Sent));
        assert!(!ReservationState::Filled.can_transition_to(ReservationState::Sent));
        assert_eq!(ReservationState::for_error(ErrorClass::Permanent), ReservationState::Failed);
    }

    // ---- Chaos / failure-injection additions (pure decision seams) ----
    fn intent_role(role: ProtectiveRole, cid: &str, qty: Decimal, trigger: Decimal) -> ProtectiveIntent {
        ProtectiveIntent { role, client_order_id: cid.into(), symbol: Symbol::new("BTCUSDT"),
            side: OrderSide::Sell, quantity: qty, trigger_price: trigger }
    }
    fn order_for(i: &ProtectiveIntent) -> OrderFill {
        OrderFill { client_order_id: i.client_order_id.clone(), exchange_order_id: "7".into(),
            symbol: i.symbol.clone(), side: i.side, requested_qty: i.quantity,
            filled_qty: Decimal::ZERO, avg_price: Decimal::ZERO, fee_usdt: Decimal::ZERO,
            status: OrderStatus::New, timestamp: chrono::Utc::now(),
            order_type: Some(i.role.order_type()), reduce_only: Some(true),
            trigger_price: Some(i.trigger_price), exchange_algo_id: Some("70".into()) }
    }

    /// Restart/reconciliation: SL+TP1 verified, WTP missing -> restore WTP
    /// only; an unknown duplicate HSL is an orphan to cancel, never adopted.
    #[test] fn chaos_reconcile_missing_wtp_and_orphan_duplicate() {
        let lot = dec(1, 3); let tick = dec(1, 1);
        let hsl = intent_role(ProtectiveRole::HardSl, "HSL_a", dec(15, 1), dec(90000, 0));
        let tp1 = intent_role(ProtectiveRole::Tp1, "TP1_a", dec(6, 1), dec(99000, 0));
        let wtp = intent_role(ProtectiveRole::WindfallCeiling, "WTP_a", dec(15, 1), dec(110000, 0));
        let mut dup = order_for(&hsl); dup.client_order_id = "HSL_dup".into();
        let actions = reconcile_protection(&[hsl.clone(), tp1.clone(), wtp],
            &[order_for(&hsl), order_for(&tp1), dup], lot, tick);
        assert!(actions.contains(&RestoreAction::Verified {
            role: ProtectiveRole::HardSl, client_order_id: "HSL_a".into() }));
        assert!(actions.contains(&RestoreAction::Verified {
            role: ProtectiveRole::Tp1, client_order_id: "TP1_a".into() }));
        assert!(actions.contains(&RestoreAction::RestoreMissing {
            role: ProtectiveRole::WindfallCeiling }));
        assert!(actions.contains(&RestoreAction::CancelOrphan {
            client_order_id: "HSL_dup".into() }));
        assert_eq!(actions.len(), 4, "no extra restore/cancel actions: {actions:?}");
    }

    /// Qty mismatch (partial fill shrank position): resting SL covers the
    /// old qty, expected is smaller -> ReplaceMismatch (resize), not
    /// Verified and not a blind second RestoreMissing alongside it.
    #[test] fn chaos_reconcile_qty_mismatch_is_resize_replace() {
        let hsl = intent_role(ProtectiveRole::HardSl, "HSL_a", dec(1, 0), dec(90000, 0));
        let mut resting = order_for(&hsl); resting.requested_qty = dec(15, 1);
        let actions = reconcile_protection(&[hsl], &[resting], dec(1, 3), dec(1, 1));
        assert_eq!(actions.len(), 1);
        assert!(matches!(&actions[0], RestoreAction::ReplaceMismatch {
            role: ProtectiveRole::HardSl, existing_client_order_id, reasons }
            if existing_client_order_id == "HSL_a"
                && reasons.iter().any(|r| r.contains("qty"))), "{actions:?}");
    }

    /// Expected cid absent but a same-role stale order rests: replace it
    /// (install+verify new BEFORE cancelling stale), and do not also emit
    /// CancelOrphan for the same order (double-action would strip cover).
    #[test] fn chaos_reconcile_stale_same_role_no_double_action() {
        let hsl = intent_role(ProtectiveRole::HardSl, "HSL_new", dec(15, 1), dec(90000, 0));
        let mut stale = order_for(&hsl); stale.client_order_id = "HSL_old".into();
        let actions = reconcile_protection(&[hsl], &[stale], dec(1, 3), dec(1, 1));
        assert_eq!(actions.len(), 1, "{actions:?}");
        assert!(matches!(&actions[0], RestoreAction::ReplaceMismatch {
            existing_client_order_id, .. } if existing_client_order_id == "HSL_old"));
    }

    /// Restart with open position and NO protective orders at all: every
    /// role is RestoreMissing (caller restores SL first / emergency-closes
    /// if restore fails) — nothing is silently treated as protected.
    #[test] fn chaos_reconcile_restart_no_protection_all_missing() {
        let expected = [
            intent_role(ProtectiveRole::HardSl, "HSL_a", dec(15, 1), dec(90000, 0)),
            intent_role(ProtectiveRole::Tp1, "TP1_a", dec(6, 1), dec(99000, 0)),
            intent_role(ProtectiveRole::WindfallCeiling, "WTP_a", dec(15, 1), dec(110000, 0)),
        ];
        let actions = reconcile_protection(&expected, &[], dec(1, 3), dec(1, 1));
        assert_eq!(actions, vec![
            RestoreAction::RestoreMissing { role: ProtectiveRole::HardSl },
            RestoreAction::RestoreMissing { role: ProtectiveRole::Tp1 },
            RestoreAction::RestoreMissing { role: ProtectiveRole::WindfallCeiling },
        ]);
    }

    /// Submit timeout, query finds the order resting -> LandedVerified
    /// (no duplicate submit). Query finds a mismatched order -> still
    /// unknown, do not retry-submit on top of it.
    #[test] fn chaos_timeout_landed_vs_mismatch() {
        let i = intent();
        assert_eq!(resolve_submit_timeout(&i, Some(&[order()]), dec(1, 3), dec(1, 1)),
            TimeoutResolution::LandedVerified);
        let mut bad = order(); bad.requested_qty = dec(1, 0);
        assert_eq!(resolve_submit_timeout(&i, Some(&[bad]), dec(1, 3), dec(1, 1)),
            TimeoutResolution::StillUnknownDoNotRetry);
    }

    /// 429 AND 418 (IP ban) classify RateLimited; -1003 too. Backoff is
    /// deterministic, grows, and stays capped (+ bounded jitter).
    #[test] fn chaos_rate_limit_429_418_and_backoff_bounds() {
        assert_eq!(classify_exchange_code(None, Some(418)), ErrorClass::RateLimited);
        assert_eq!(classify_exchange_code(Some(-1003), None), ErrorClass::RateLimited);
        assert!(ErrorClass::RateLimited.is_retryable());
        assert_eq!(classify_error(&DomainError::RateLimited { retry_after_ms: 60_000 }),
            ErrorClass::RateLimited);
        assert_eq!(backoff_ms(0, 250, 1000, 42), backoff_ms(0, 250, 1000, 42));
        assert!(backoff_ms(1, 250, 1000, 0) > backoff_ms(0, 250, 1000, 0));
        for attempt in 0..12 {
            let b = backoff_ms(attempt, 250, 1000, u64::MAX);
            assert!(b <= 1000 + 250, "attempt {attempt} backoff {b} exceeds cap+jitter");
        }
    }

    /// Message-form classification: -4120 permanent (never retry), 418
    /// rate-limited, embedded JSON codes extracted, -2021 immediate.
    #[test] fn chaos_classify_error_message_forms() {
        let perm = classify_error(&DomainError::Exchange(
            "{\"code\":-4120,\"msg\":\"Order type not supported for this endpoint\"}".into()));
        assert_eq!(perm, ErrorClass::Permanent);
        assert!(!perm.is_retryable());
        assert_eq!(classify_error(&DomainError::Exchange("HTTP 418 IP banned".into())),
            ErrorClass::RateLimited);
        assert_eq!(classify_error(&DomainError::Exchange(
            "{\"code\":-4164,\"msg\":\"min notional\"}".into())), ErrorClass::Permanent);
        assert_eq!(classify_error(&DomainError::Exchange(
            "-2021 Order would immediately trigger".into())), ErrorClass::ImmediateTrigger);
        assert_eq!(classify_error(&DomainError::Exchange("connection reset by peer".into())),
            ErrorClass::Ambiguous);
    }

    /// Close evaluation edges: overfill is flagged (never finalize as a
    /// clean close), dust within one lot is fully closed, a partial fill
    /// reports the exact remainder that must stay protected/open.
    #[test] fn chaos_close_overfill_dust_and_partial_remainder() {
        assert_eq!(evaluate_close(dec(10, 0), dec(11, 0), dec(1, 3)),
            CloseOutcome::Overfilled { excess_qty: dec(1, 0) });
        assert_eq!(evaluate_close(dec(10001, 3), dec(10, 0), dec(1, 3)),
            CloseOutcome::FullyClosed);
        assert_eq!(evaluate_close(dec(15, 1), dec(6, 1), dec(1, 3)),
            CloseOutcome::PartiallyClosed { remaining_qty: dec(9, 1) });
    }

    /// Reservation lifecycle: terminal states never resurrect; ambiguous /
    /// rate-limited outcomes park in Unknown (resumable after query),
    /// permanent / immediate-trigger fail closed.
    #[test] fn chaos_reservation_terminal_and_error_mapping() {
        for from in [ReservationState::Filled, ReservationState::Failed] {
            for to in [ReservationState::New, ReservationState::Sent,
                       ReservationState::Filled, ReservationState::Failed,
                       ReservationState::Unknown] {
                assert!(!from.can_transition_to(to), "{from:?} -> {to:?} must be illegal");
            }
        }
        assert!(ReservationState::Unknown.can_transition_to(ReservationState::Failed));
        assert_eq!(ReservationState::for_error(ErrorClass::Ambiguous), ReservationState::Unknown);
        assert_eq!(ReservationState::for_error(ErrorClass::RateLimited), ReservationState::Unknown);
        assert_eq!(ReservationState::for_error(ErrorClass::StateConflict), ReservationState::Unknown);
        assert_eq!(ReservationState::for_error(ErrorClass::ImmediateTrigger), ReservationState::Failed);
    }

    /// TP failure policy matrix: verified SL + HoldWithAlert holds (SL
    /// untouched); unverified SL always emergency-closes regardless of
    /// policy; explicit EmergencyClose policy closes even with SL.
    #[test] fn chaos_tp_failure_policy_matrix() {
        assert_eq!(decide_tp_failure(true, TpFailurePolicy::HoldWithAlert),
            TpFailureAction::HoldWithAlert);
        assert_eq!(decide_tp_failure(true, TpFailurePolicy::EmergencyClose),
            TpFailureAction::EmergencyClose);
        assert_eq!(decide_tp_failure(false, TpFailurePolicy::HoldWithAlert),
            TpFailureAction::EmergencyClose);
        assert_eq!(decide_tp_failure(false, TpFailurePolicy::EmergencyClose),
            TpFailureAction::EmergencyClose);
    }
}
