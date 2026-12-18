use chrono::Utc;
use domain::{MarketRegime, Position, RiskHardLimits, TradeRecord};
use persistence::{SqliteStore, StoredNotification};
use rust_decimal::Decimal;
use tracing::info;
use uuid::Uuid;

/// Structured automatic trading report formatter implementing exact PRD Doc 01 Sec 7 templates
/// (`SETUP`, `UPDATE`, `CLOSE`).
pub struct NotificationService {
    store: SqliteStore,
    webhook_url: String,
    enabled: bool,
    client: reqwest::Client,
}

impl NotificationService {
    pub fn new(store: SqliteStore, webhook_url: String, enabled: bool) -> Self {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        Self {
            store,
            webhook_url,
            enabled,
            client,
        }
    }

    pub fn format_setup_report(
        pos: &Position,
        limits: &RiskHardLimits,
        regime: MarketRegime,
        confidence_0_100: f64,
        note: &str,
    ) -> String {
        format!(
            "#{}/USDT {} SETUP\n\
Entry: {}\n\
Leverage: {}X (Range kebijakan: {}X - {}X)\n\
Take-Profit Targets:\n\
  1. TP1: {} — Close {}%\n\
  2. TP2: {} — Close {}%\n\
  3. TP3: {} — Remaining {}%\n\
Stop Loss: {}\n\n\
Market Intelligence:\n\
- Market Regime: {}\n\
- Directional Confidence: {:.0}/100\n\
- Expected Risk-to-Reward: {}\n\
- Exit Mode: Predictive Adaptive\n\
- Note: {}",
            pos.symbol.base_asset(),
            pos.side,
            pos.entry_price,
            pos.leverage,
            limits.min_leverage_policy,
            limits.max_leverage_hard_cap,
            pos.tp_plan.tp1_price,
            pos.tp_plan.tp1_close_pct,
            pos.tp_plan.tp2_price,
            pos.tp_plan.tp2_close_pct,
            pos.tp_plan.tp3_price,
            pos.tp_plan.tp3_close_pct,
            pos.hard_sl,
            regime,
            confidence_0_100,
            pos.tp_plan.expected_rr,
            note
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn format_update_report(
        pos: &Position,
        status: &str,
        closed_pct: Decimal,
        remaining_pct: Decimal,
        continuation_score: f64,
        reversal_score: f64,
        action: &str,
        protection: &str,
        note: &str,
    ) -> String {
        format!(
            "#{}/USDT {} UPDATE\n\
Status: {}\n\
Closed: {}% | Remaining: {}%\n\
Continuation Score: {:.0}/100\n\
Reversal Score: {:.0}/100\n\
Action: {}\n\
Protection: {}\n\
Note: {}",
            pos.symbol.base_asset(),
            pos.side,
            status,
            closed_pct.round_dp(0),
            remaining_pct.round_dp(0),
            continuation_score,
            reversal_score,
            action,
            protection,
            note
        )
    }

    pub fn format_close_report(trade: &TradeRecord, detail: &str) -> String {
        let mins = trade.duration_secs / 60;
        let secs = trade.duration_secs % 60;
        format!(
            "#{}/USDT {} CLOSE\n\
Entry: {} | Final Exit: {}\n\
Leverage: {}X\n\
TP Source: {}\n\
Gross Profit: ${} | Net Profit (after fee ${}, funding ${}, slippage ${}): {}% (${})\n\
Alasan: {}\n\
Sisa / Status: [{}]\n\
Durasi: {}m {}s\n\n\
Post-Trade Intelligence:\n\
- {}\n\
- Learning: Saved to Statistical Experience Store",
            trade.symbol.base_asset(),
            trade.side,
            trade.entry_price,
            trade.final_exit_price,
            trade.leverage,
            trade.tp_source,
            trade.gross_pnl,
            trade.fees,
            trade.funding,
            trade.slippage_cost,
            trade.net_pnl_pct,
            trade.net_pnl,
            trade.exit_reason.as_report_reason(),
            trade.partial_summary,
            mins,
            secs,
            detail
        )
    }

    /// Persists report to SQLite outbox and fires optional non-blocking webhook (never blocks trading!).
    pub fn emit(&self, kind: &str, symbol: domain::Symbol, position_id: Option<Uuid>, body: String) {
        if !self.enabled {
            return;
        }
        info!(kind = kind, symbol = %symbol, "Trading Report:\n{body}");
        let rec = StoredNotification {
            notification_id: Uuid::new_v4(),
            kind: kind.to_string(),
            symbol,
            position_id,
            body: body.clone(),
            created_at: Utc::now(),
        };
        let _ = self.store.insert_notification(&rec);

        if !self.webhook_url.is_empty() {
            let client = self.client.clone();
            let url = self.webhook_url.clone();
            tokio::spawn(async move {
                let _ = client
                    .post(&url)
                    .json(&serde_json::json!({ "text": body }))
                    .send()
                    .await;
            });
        }
    }
}
