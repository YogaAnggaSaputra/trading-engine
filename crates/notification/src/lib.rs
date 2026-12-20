use chrono::Utc;
use domain::{MarketRegime, Position, RiskHardLimits, TradeRecord};
use persistence::{SqliteStore, StoredNotification};
use rust_decimal::Decimal;
use tracing::{info, warn};
use uuid::Uuid;

/// Structured automatic trading report formatter implementing exact PRD Doc 01 Sec 7 templates
/// (`SETUP`, `UPDATE`, `CLOSE`, `DAILY_RECAP`) with native Slack, Discord, and Telegram Bot delivery.
pub struct NotificationService {
    store: SqliteStore,
    webhook_url: String,
    telegram_bot_token: String,
    telegram_chat_id: String,
    enabled: bool,
    client: reqwest::Client,
}

impl NotificationService {
    pub fn new(store: SqliteStore, webhook_url: String, enabled: bool) -> Self {
        let tg_token = std::env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default();
        let tg_chat = std::env::var("TELEGRAM_CHAT_ID").unwrap_or_default();
        Self::new_with_channels(store, webhook_url, tg_token, tg_chat, enabled)
    }

    pub fn new_with_channels(
        store: SqliteStore,
        webhook_url: String,
        telegram_bot_token: String,
        telegram_chat_id: String,
        enabled: bool,
    ) -> Self {
        let client = reqwest::Client::builder()
            .use_rustls_tls()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        let eff_token = if !telegram_bot_token.trim().is_empty() {
            telegram_bot_token
        } else {
            std::env::var("TELEGRAM_BOT_TOKEN").unwrap_or_default()
        };
        let eff_chat = if !telegram_chat_id.trim().is_empty() {
            telegram_chat_id
        } else {
            std::env::var("TELEGRAM_CHAT_ID").unwrap_or_default()
        };
        Self {
            store,
            webhook_url,
            telegram_bot_token: eff_token,
            telegram_chat_id: eff_chat,
            enabled,
            client,
        }
    }

    pub fn telegram_configured(&self) -> bool {
        !self.telegram_bot_token.trim().is_empty() && !self.telegram_chat_id.trim().is_empty()
    }

    pub fn webhook_configured(&self) -> bool {
        !self.webhook_url.trim().is_empty()
    }

    /// Builds channel-native webhook JSON payload:
    /// - Discord (`discord.com/api/webhooks` / `discordapp.com/api/webhooks`): `{"content": ...}` (<= 1950 chars)
    /// - Slack / generic webhook: `{"text": ...}`
    pub fn build_webhook_payload(webhook_url: &str, body: &str) -> serde_json::Value {
        let lower = webhook_url.to_lowercase();
        if lower.contains("discord.com/api/webhooks") || lower.contains("discordapp.com/api/webhooks") {
            let safe: String = body.chars().take(1950).collect();
            serde_json::json!({ "content": safe })
        } else {
            serde_json::json!({ "text": body })
        }
    }

    /// Formats a clean 00:00 UTC Daily Performance Recap for Telegram / Discord / Observatory outbox.
    #[allow(clippy::too_many_arguments)]
    pub fn format_daily_recap(
        equity_usdt: Decimal,
        tier_label: &str,
        trades_today: u32,
        total_trades: usize,
        win_rate_pct: f64,
        net_pnl_usdt: Decimal,
        daily_dd_pct: Decimal,
        open_positions: usize,
    ) -> String {
        format!(
            "DAILY RECAP (00:00 UTC)\n\
Equity: ${} (Tier: {})\n\
Open Positions: {} | Trades Today: {}\n\
Total Closed: {} | Win Rate: {:.1}%\n\
Cumulative Net PnL: ${} | Daily DD: {}%",
            equity_usdt.round_dp(2),
            tier_label,
            open_positions,
            trades_today,
            total_trades,
            win_rate_pct,
            net_pnl_usdt.round_dp(2),
            daily_dd_pct.round_dp(2)
        )
    }

    pub fn format_setup_report(
        pos: &Position,
        limits: &RiskHardLimits,
        regime: MarketRegime,
        confidence_0_100: f64,
        note: &str,
    ) -> String {
        let tp1_status_label = match pos.tp1_exchange_status.as_deref() {
            Some("resting") => format!("TERPASANG DI EXCHANGE @ {} (verified resting)", pos.tp_plan.tp1_price),
            Some("internal_only") => "INTERNAL SAJA (Shadow/Paper — tidak ada order exchange)".into(),
            Some("unprotected") | Some("failed") => "GAGAL TERPASANG di exchange (tp_unprotected — ALARM!)".into(),
            _ if pos.exchange_tp1_order_id.is_some() => {
                format!("TERPASANG DI EXCHANGE @ {}", pos.tp_plan.tp1_price)
            }
            _ => "INTERNAL SAJA (belum terverifikasi di exchange)".into(),
        };
        let wtp_label = if pos.exchange_tp_ceiling_order_id.is_some() {
            format!("TERPASANG @ {}", pos.windfall_ceiling_price())
        } else {
            "TIDAK TERPASANG / internal".into()
        };
        format!(
            "#{}/USDT {} SETUP\n\
Entry: {}\n\
Leverage: {}X (Range kebijakan: {}X - {}X)\n\
Take-Profit Targets:\n\
  1. TP1: {} — Close {}% [{}]\n\
  2. TP2: {} — Close {}%\n\
  3. TP3: {} — Remaining {}%\n\
  Windfall Ceiling (4.5R): [{}]\n\
Stop Loss: {} [{}]\n\n\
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
            tp1_status_label,
            pos.tp_plan.tp2_price,
            pos.tp_plan.tp2_close_pct,
            pos.tp_plan.tp3_price,
            pos.tp_plan.tp3_close_pct,
            wtp_label,
            pos.hard_sl,
            if pos.exchange_sl_order_id.is_some() { "RESTING" } else { "INTERNAL" },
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
        if let Err(e) = self.store.insert_notification(&rec) {
            warn!(kind = kind, symbol = %rec.symbol, error = %e, "Failed persisting notification to SQLite outbox");
        }

        if !self.webhook_url.trim().is_empty() {
            let client = self.client.clone();
            let url = self.webhook_url.clone();
            let payload = Self::build_webhook_payload(&url, &body);
            let kind_owned = kind.to_string();
            let sym_owned = rec.symbol.clone();
            tokio::spawn(async move {
                for attempt in 0..2u8 {
                    match client.post(&url).json(&payload).send().await {
                        Ok(resp) if resp.status().is_success() => return,
                        Ok(resp) => {
                            let status = resp.status();
                            warn!(kind = %kind_owned, symbol = %sym_owned, attempt, %status, "Webhook delivery returned non-success status");
                            if !status.is_server_error() && status.as_u16() != 429 {
                                return;
                            }
                        }
                        Err(e) => {
                            warn!(kind = %kind_owned, symbol = %sym_owned, attempt, error = %e, "Webhook delivery failed");
                        }
                    }
                    if attempt == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    }
                }
            });
        }

        if self.telegram_configured() {
            let client = self.client.clone();
            let url = format!(
                "https://api.telegram.org/bot{}/sendMessage",
                self.telegram_bot_token.trim()
            );
            let chat_id = self.telegram_chat_id.trim().to_string();
            let safe_text: String = body.chars().take(4000).collect();
            let kind_owned = kind.to_string();
            let sym_owned = rec.symbol.clone();
            tokio::spawn(async move {
                let payload = serde_json::json!({
                    "chat_id": chat_id,
                    "text": safe_text,
                    "disable_web_page_preview": true
                });
                for attempt in 0..2u8 {
                    match client.post(&url).json(&payload).send().await {
                        Ok(resp) if resp.status().is_success() => return,
                        Ok(resp) => {
                            let status = resp.status();
                            warn!(kind = %kind_owned, symbol = %sym_owned, attempt, %status, "Telegram delivery returned non-success status");
                            if !status.is_server_error() && status.as_u16() != 429 {
                                return;
                            }
                        }
                        Err(e) => {
                            warn!(kind = %kind_owned, symbol = %sym_owned, attempt, error = %e, "Telegram delivery failed");
                        }
                    }
                    if attempt == 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    }
                }
            });
        }
    }
}
