//! Order-safety drill on Binance Futures Demo Trading (virtual money).
//!
//!   cargo run -p integration-suite --example demo_drill            # demo exchange
//!   cargo run -p integration-suite --example demo_drill -- --paper # local simulator, no network
//!
//! DRILL_USDT sets the order size (default 25; 5.05 = the smallest order, as on a $5 account).
//! Key file: %USERPROFILE%\binance-demo.txt (or DEMO_KEY_FILE), line 1 API key, line 2 secret.
//! The demo host is hardcoded, so this program cannot reach a real account. It tests order
//! handling through the same ExecutionEngine the daemon uses, not strategy profit.
use chrono::Utc;
use domain::*;
use exchange_adapter::{binance::{BinanceFuturesAdapter, BinanceUserDataEvent}, paper::PaperExchangeAdapter, ExchangeAdapter};
use execution::ExecutionEngine;
use observability::InternalMetrics;
use persistence::SqliteStore;
use rust_decimal::Decimal;
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};
use uuid::Uuid;

const REST: &str = "https://demo-fapi.binance.com";
const WS: &str = "wss://demo-fstream.binance.com";
const SYMBOL: &str = "XRPUSDT";
type Ex = Arc<dyn ExchangeAdapter>;
type Res<T> = Result<T, String>;

struct Drill { ex: Ex, eng: ExecutionEngine, paper: Option<Arc<PaperExchangeAdapter>>, sym: Symbol, spec: ContractSpec, run: String, passed: u32, failed: u32 }

fn bps(px: Decimal, n: i64) -> Decimal { px * Decimal::new(10_000 + n, 4) }

impl Drill {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) {
        if ok { self.passed += 1 } else { self.failed += 1 }
        println!("{}  {name} | {detail}", if ok { "LULUS" } else { "GAGAL" });
    }
    async fn px(&self) -> Res<Decimal> {
        let b = self.ex.fetch_order_book(&self.sym, 5).await.map_err(|e| e.to_string())?;
        match (b.bids.first(), b.asks.first()) { (Some(b), Some(a)) => Ok((b.price + a.price) / Decimal::TWO), _ => Err("order book kosong".into()) }
    }
    async fn held(&self) -> Res<Option<(Side, Decimal, Decimal)>> {
        let v = self.ex.fetch_open_positions().await.map_err(|e| e.to_string())?;
        Ok(v.into_iter().find(|p| p.symbol == self.sym && p.quantity > Decimal::ZERO).map(|p| (p.side.unwrap_or(Side::Long), p.quantity, p.entry_price)))
    }
    async fn resting(&self) -> Res<Vec<OrderFill>> { self.ex.fetch_open_orders(Some(&self.sym)).await.map_err(|e| e.to_string()) }
    /// Reads the stops back from the exchange, independent of what the engine reported.
    async fn stops(&self) -> Res<Vec<OrderFill>> { Ok(self.resting().await?.into_iter().filter(|o| o.order_type == Some(OrderType::StopMarket) && o.reduce_only == Some(true)).collect()) }

    async fn enter(&self, side: Side, sl_bps: i64, tag: &str) -> Res<(execution::ExecutionReport, Decimal)> {
        let px = self.px().await?;
        let usdt = std::env::var("DRILL_USDT").ok().and_then(|v| v.parse().ok()).unwrap_or(Decimal::new(25, 0));
        let mut qty = self.spec.round_quantity(usdt / px);
        if qty * px < usdt { qty += self.spec.lot_size }
        let sl = self.spec.round_price(bps(px, sl_bps));
        let r = self.eng.execute_entry_with_hard_sl(&self.sym, side, qty, Decimal::TWO, px, sl, &self.spec, &format!("{}_{tag}", self.run), false).await.map_err(|e| e.to_string())?;
        Ok((r, sl))
    }
    fn position(&self, side: Side, r: &execution::ExecutionReport, sl: Decimal) -> Position {
        let (now, e) = (Utc::now(), r.fill.avg_price); let far = bps(e, if side == Side::Long { 400 } else { -400 });
        Position {
            position_id: Uuid::new_v4(), symbol: self.sym.clone(), side, stage: LifecycleStage::PostEntry, strategy_id: "demo_drill".into(),
            entry_price: e, quantity: r.fill.filled_qty, remaining_quantity: r.fill.filled_qty, leverage: Decimal::TWO, hard_sl: sl, active_sl: sl,
            tp_plan: TpPlan { tp1_price: far, tp1_close_pct: Decimal::new(50, 0), tp1_first_passage_prob: 0.0, tp2_price: far, tp2_close_pct: Decimal::new(25, 0), tp2_first_passage_prob: 0.0, tp3_price: far, tp3_close_pct: Decimal::new(25, 0), tp3_first_passage_prob: 0.0, expected_rr: Decimal::ONE },
            tp1_hit: false, tp2_hit: false, windfall_harvested: false, peak_unrealized_pnl: Decimal::ZERO, mfe_r: Decimal::ZERO, mae_r: Decimal::ZERO, realized_pnl: Decimal::ZERO, fees_paid: Decimal::ZERO, funding_paid: Decimal::ZERO,
            exchange_sl_order_id: r.exchange_sl_order_id.clone(), exchange_tp1_order_id: None, tp_unprotected: false, tp1_exchange_status: None, reentry_seq_6h: 0, exchange_tp_ceiling_order_id: None,
            thesis: TradeThesis { thesis_id: Uuid::new_v4(), strategy_id: "demo_drill".into(), regime_at_entry: MarketRegime::Trending, rationale: "drill".into(), structural_invalidation_price: sl, min_momentum_score: 0.0, min_order_flow_alignment: 0.0, max_hold_secs: 600, created_at: now, current_health: ThesisHealth::Intact, invalidation_reasons: vec![] },
            opened_at: now, updated_at: now, closed_at: None,
        }
    }
    async fn flatten(&self) -> Res<()> {
        for i in 0..3 {
            let Some((side, qty, _)) = self.held().await? else { self.ex.cancel_all_orders(&self.sym, PriorityLevel::P0).await.map_err(|e| e.to_string())?; return Ok(()) };
            let _ = self.eng.emergency_close_verified(&self.sym, side, qty, &self.spec, &format!("{}_clean{i}", self.run)).await;
        }
        if self.held().await?.is_some() { Err("posisi demo masih terbuka".into()) } else { Ok(()) }
    }

    async fn long_story(&mut self, seen: &Arc<Mutex<Vec<String>>>) -> Res<()> {
        let (r, sl) = self.enter(Side::Long, -500, "long").await?;
        let held = self.held().await?;
        self.check("1. Posisi long terbuka", held.as_ref().is_some_and(|h| h.0 == Side::Long && h.1 == r.fill.filled_qty), format!("{} {SYMBOL} @ {}", r.fill.filled_qty, r.fill.avg_price));
        let s = self.stops().await?;
        self.check("2. Stop loss ada di exchange, jumlahnya penuh", r.protection_status == "sl_verified" && s.len() == 1 && s[0].requested_qty == r.fill.filled_qty && s[0].trigger_price == Some(sl), format!("{} stop, trigger {:?}, status engine {}", s.len(), s.first().and_then(|o| o.trigger_price), r.protection_status));

        // The engine's own guard is in the risk crate ("Position already open"); the simulator has none.
        if self.paper.is_none() {
            let again = self.enter(Side::Long, -500, "long2").await; let after = self.held().await?;
            self.check("3. Binance menolak order kedua di koin yang sama", again.is_err() && after.as_ref().map(|h| h.1) == held.as_ref().map(|h| h.1), again.err().unwrap_or_else(|| "order kedua diterima!".into()));
        }

        let mut pos = self.position(Side::Long, &r, sl);
        let spec = self.spec.clone();
        let tp = self.eng.install_or_replace_exchange_tp1(&mut pos, &spec, "drill").await.map_err(|e| e.to_string())?;
        let n = self.resting().await?.iter().filter(|o| o.order_type == Some(OrderType::TakeProfitMarket)).count();
        self.check("4. Take profit ada di exchange", tp && n == 1, format!("{n} take profit"));

        let old = pos.exchange_sl_order_id.clone(); let tight = spec.round_price(bps(r.fill.avg_price, -300)); let q = pos.remaining_quantity;
        let up = self.eng.replace_protective_sl(&mut pos, &spec, tight, q, "trail").await; let s = self.stops().await?;
        self.check("5. Stop digeser naik, yang lama hilang", up.is_ok() && s.len() == 1 && s[0].trigger_price == Some(tight) && Some(&s[0].client_order_id) != old.as_ref(), format!("{} stop, trigger {:?} {}", s.len(), s.first().and_then(|o| o.trigger_price), up.err().map(|e| e.to_string()).unwrap_or_default()));

        let wide = self.eng.replace_protective_sl(&mut pos, &spec, spec.round_price(bps(r.fill.avg_price, -900)), q, "widen").await; let s = self.stops().await?;
        self.check("6. Stop tidak bisa dilonggarkan", wide.is_err() && s.len() == 1 && s[0].trigger_price == Some(tight), format!("stop tetap {:?}", s.first().and_then(|o| o.trigger_price)));

        println!("       menunggu harga menyentuh stop (maksimal 6 menit)...");
        seen.lock().unwrap().clear(); let t = Instant::now(); let mut i = 0;
        while self.held().await?.is_some() && t.elapsed() < Duration::from_secs(360) {
            let near = spec.round_price(bps(self.px().await?, -3));
            if near > pos.active_sl { let _ = self.eng.replace_protective_sl(&mut pos, &spec, near, q, &format!("near{i}")).await; }
            if let Some(p) = &self.paper { p.set_price(&self.sym, bps(near, -5)); }
            for _ in 0..10 { if self.held().await?.is_none() { break } tokio::time::sleep(Duration::from_secs(if self.paper.is_some() { 0 } else { 2 })).await; }
            i += 1;
        }
        let flat = self.held().await?.is_none();
        self.check("7. Exchange menutup posisi sendiri saat stop kena", flat, format!("{:.0} detik, stop terakhir {}", t.elapsed().as_secs_f64(), pos.active_sl));
        tokio::time::sleep(Duration::from_secs(if self.paper.is_some() { 0 } else { 3 })).await;
        let ev = seen.lock().unwrap().clone();
        if self.paper.is_none() { self.check("8. Kabar penutupan masuk lewat jalur akun pribadi", ev.iter().any(|e| e.contains("FILLED")), if ev.is_empty() { "tidak ada kabar".into() } else { ev.join(" ; ") }); }
        self.flatten().await?; let left = self.resting().await?.len();
        self.check("9. Sisa order dibersihkan", left == 0, format!("{left} order tersisa"));
        // Flat with no open orders: only the reserved key can stop this resend.
        let e = self.enter(Side::Long, -500, "long").await.err().unwrap_or_else(|| "order ganda diterima!".into()); let h = self.held().await?;
        self.check("10. Perintah yang sama tidak dikirim dua kali", e.contains("already reserved") && h.is_none(), e);
        Ok(())
    }

    async fn short_story(&mut self) -> Res<()> {
        let (r, sl) = self.enter(Side::Short, 500, "short").await?; let (h, s) = (self.held().await?, self.stops().await?);
        self.check("11. Posisi short terbuka dengan stop di atas harga", h.as_ref().is_some_and(|h| h.0 == Side::Short) && s.len() == 1 && s[0].trigger_price == Some(sl) && s[0].requested_qty == r.fill.filled_qty, format!("{} @ {}, trigger {:?}", r.fill.filled_qty, r.fill.avg_price, s.first().and_then(|o| o.trigger_price)));
        let c = self.eng.emergency_close_verified(&self.sym, Side::Short, r.fill.filled_qty, &self.spec, &format!("{}_emg", self.run)).await; let (h, left) = (self.held().await?, self.resting().await?.len());
        self.check("12. Tutup darurat: posisi nol, tidak ada order tersisa", c.is_ok() && h.is_none() && left == 0, format!("{left} order tersisa {}", c.err().map(|e| e.to_string()).unwrap_or_default()));
        Ok(())
    }

    /// The stop is on the wrong side of the price, so the exchange must refuse it.
    async fn refused_stop(&mut self) -> Res<()> {
        let r = self.enter(Side::Long, 200, "badsl").await; let (h, left) = (self.held().await?, self.resting().await?.len());
        let closed = r.as_ref().is_ok_and(|x| x.0.emergency_closed_due_to_sl_failure);
        self.check("13. Stop ditolak exchange: posisi langsung ditutup", closed && h.is_none() && left == 0, match r { Ok(x) => format!("status {}", x.0.protection_status), Err(e) => e });
        Ok(())
    }
}

fn read_key() -> Res<(String, String)> {
    let p = std::env::var("DEMO_KEY_FILE").unwrap_or_else(|_| format!("{}/binance-demo.txt", std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()));
    let t = std::fs::read_to_string(&p).map_err(|_| format!("file key belum ada: {p}"))?;
    // A label in front ("API key: ...") is fine: take the long token of each line, API key first.
    let v: Vec<&str> = t.lines().filter_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric()).find(|w| w.len() >= 32)).collect();
    if v.len() == 2 { Ok((v[0].into(), v[1].into())) }
    else { Err("isi file key harus 2 baris: baris 1 API key, baris 2 secret key".into()) }
}

async fn run() -> Res<bool> {
    let sim = std::env::args().any(|a| a == "--paper"); let sym = Symbol::new(SYMBOL); let seen = Arc::new(Mutex::new(Vec::new()));
    let (ex, paper): (Ex, _) = if sim {
        let p = Arc::new(PaperExchangeAdapter::new(Decimal::new(1000, 0), &[SYMBOL.to_string()])); p.set_price(&sym, Decimal::new(2, 0)); (p.clone(), Some(p))
    } else {
        let (k, s) = read_key()?;
        let mut cfg = EngineConfig::from_file("config/default.toml").map_err(|e| e.to_string())?.exchange;
        cfg.testnet = true; cfg.testnet_rest_base_url = REST.into(); cfg.testnet_ws_base_url = WS.into();
        let a = Arc::new(BinanceFuturesAdapter::new(&cfg, Some(k), Some(s)).map_err(|e| e.to_string())?);
        a.sync_clock_offset().await.map_err(|e| e.to_string())?;
        a.verify_one_way_mode().await.map_err(|e| format!("akun demo belum siap: {e}"))?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(256); let log = seen.clone(); let (up_tx, up_rx) = tokio::sync::oneshot::channel();
        BinanceFuturesAdapter::spawn_user_data_stream(WS.into(), a.clone(), tx);
        tokio::spawn(async move { let mut up = Some(up_tx); while let Some(e) = rx.recv().await { match e {
            BinanceUserDataEvent::Connected => if let Some(u) = up.take() { let _ = u.send(()); },
            BinanceUserDataEvent::OrderTradeUpdate { client_order_id, order_status, order_type, avg_price, .. } => log.lock().unwrap().push(format!("{order_type} {order_status} @ {avg_price} ({client_order_id})")),
            _ => {} } } });
        println!("{}", if tokio::time::timeout(Duration::from_secs(20), up_rx).await.is_ok() { "jalur akun pribadi tersambung" } else { "PERINGATAN: jalur akun pribadi tidak tersambung dalam 20 detik" });
        (a, None)
    };
    let bal = ex.fetch_account_balance().await.map_err(|e| e.to_string())?; println!("saldo {}: {} USDT", if sim { "simulasi" } else { "demo" }, bal.total_wallet_balance.round_dp(2));
    if bal.available_balance < Decimal::new(50, 0) { return Err("saldo Futures demo kurang dari 50 USDT; isi dulu di demo.binance.com/futures (Assets > Futures > Reset)".into()) }
    let spec = ex.fetch_contract_specs().await.map_err(|e| e.to_string())?.into_iter().find(|s| s.symbol == sym).ok_or("XRPUSDT tidak ada")?;
    let eng = ExecutionEngine::new(ex.clone(), SqliteStore::open_in_memory().map_err(|e| e.to_string())?, InternalMetrics::shared(), 5_000, true);
    let mut d = Drill { ex, eng, paper, sym, spec, run: format!("drill{}", Utc::now().timestamp()), passed: 0, failed: 0 };
    if d.held().await?.is_some() || !d.resting().await?.is_empty() { return Err(format!("sudah ada posisi/order {SYMBOL} di akun demo; tutup dulu supaya tidak tercampur")) }
    let mut errs = vec![];
    if let Err(e) = d.long_story(&seen).await { errs.push(format!("long: {e}")) }
    d.flatten().await?;
    if let Err(e) = d.short_story().await { errs.push(format!("short: {e}")) }
    d.flatten().await?;
    if let Err(e) = d.refused_stop().await { errs.push(format!("stop ditolak: {e}")) }
    d.flatten().await?;
    for e in &errs { println!("BERHENTI  {e}") }
    println!("\n{} lulus, {} gagal, {} cerita terputus. Posisi demo akhir: nol.", d.passed, d.failed, errs.len());
    Ok(d.failed == 0 && errs.is_empty())
}

#[tokio::main]
async fn main() {
    match run().await { Ok(true) => {} Ok(false) => std::process::exit(1), Err(e) => { println!("TIDAK JALAN: {e}"); std::process::exit(2) } }
}
