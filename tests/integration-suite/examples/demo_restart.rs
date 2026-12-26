//! Crash-recovery drill on Binance Futures Demo Trading (virtual money).
//!
//!   cargo build -p daemon
//!   cargo run -p integration-suite --example demo_restart -- <trading-engine-daemon.exe> <work dir>
//!
//! Runs the real daemon against the demo exchange with every entry path switched off, kills the
//! process without warning, changes the exchange behind its back, starts it again and reads the
//! result from the exchange. Key file and host rules are the same as in demo_drill.rs.
use chrono::Utc;
use domain::*;
use exchange_adapter::{binance::BinanceFuturesAdapter, ExchangeAdapter};
use execution::ExecutionEngine;
use observability::InternalMetrics;
use persistence::SqliteStore;
use rust_decimal::Decimal;
use std::{path::PathBuf, process::{Child, Command, Stdio}, sync::Arc, time::{Duration, Instant}};
use uuid::Uuid;

const REST: &str = "https://demo-fapi.binance.com";
const WS: &str = "wss://demo-fstream.binance.com";
const SYMBOL: &str = "XRPUSDT";
type Res<T> = Result<T, String>;
fn s<E: std::fmt::Display>(e: E) -> String { e.to_string() }
fn bps(px: Decimal, n: i64) -> Decimal { px * Decimal::new(10_000 + n, 4) }

/// The bot scans every pair on each start and shares the request budget with this drill: wait, don't fail.
macro_rules! patient { ($call:expr) => { loop { match $call.await { Err(e) if e.to_string().contains("rate limited") => tokio::time::sleep(Duration::from_secs(2)).await, r => break r.map_err(s) } } } }

struct Rig { ex: Arc<BinanceFuturesAdapter>, key: (String, String), sym: Symbol, spec: ContractSpec, bin: PathBuf, dir: PathBuf, bot: Option<Child>, starts: u32, n: u32, ok: u32, bad: u32 }

impl Drop for Rig { fn drop(&mut self) { self.kill() } }

impl Rig {
    fn check(&mut self, name: &str, ok: bool, detail: impl std::fmt::Display) { if ok { self.ok += 1 } else { self.bad += 1 } println!("{}  {name} | {detail}", if ok { "LULUS" } else { "GAGAL" }); }
    fn db(&self) -> PathBuf { self.dir.join("demo.db") }
    fn log(&self) -> PathBuf { self.dir.join(format!("bot{}.log", self.starts)) }
    fn store(&self) -> Res<SqliteStore> { SqliteStore::open(self.db()).map_err(s) }
    fn eng(&self, st: SqliteStore) -> ExecutionEngine { ExecutionEngine::new(self.ex.clone(), st, InternalMetrics::shared(), 5_000, true) }

    /// Same config as config/default.toml, pointed at the demo host, with all entries blocked twice.
    fn write_config(&self) -> Res<()> {
        let mut t = std::fs::read_to_string("config/default.toml").map_err(s)?; let d = self.dir.to_string_lossy().replace('\\', "/");
        for (a, b) in [
            ("mode = \"paper\"", "mode = \"live\"".to_string()), ("\nshadow_mode = false", "\nshadow_mode = true".into()),
            ("https://testnet.binancefuture.com", REST.into()), ("wss://stream.binancefuture.com", WS.into()), ("\nuniverse = []", format!("\nuniverse = [\"{SYMBOL}\"]")),
            ("data/engine.db", format!("{d}/demo.db")), ("data/parquet", format!("{d}/parquet")), ("logs_dir = \"logs\"", format!("logs_dir = \"{d}/logs\"")), ("127.0.0.1:8080", "127.0.0.1:18080".into()),
        ] { if t.matches(a).count() != 1 { return Err(format!("config/default.toml berubah: {a:?}")) } t = t.replace(a, &b); }
        let p = self.dir.join("demo.toml"); std::fs::write(&p, t).map_err(s)?;
        let c = EngineConfig::from_file(&p).map_err(s)?; c.validate().map_err(s)?;
        if !c.exchange.testnet || c.exchange.active_rest_url() != REST || !c.engine.shadow_mode || c.engine.momentum_entries_enabled || c.engine.legacy_entries_enabled { return Err("config demo tidak aman".into()) }
        Ok(())
    }
    async fn start(&mut self) -> Res<f64> {
        self.starts += 1; let f = std::fs::File::create(self.log()).map_err(s)?; let t = Instant::now();
        self.bot = Some(Command::new(&self.bin).arg("--config").arg(self.dir.join("demo.toml")).env("BINANCE_FUTURES_API_KEY", &self.key.0).env("BINANCE_FUTURES_API_SECRET", &self.key.1)
            // Live mode refuses to start without local API credentials; these are random and die with the run.
            .env("MUSE_API_BEARER_TOKEN", format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())).env("MUSE_API_HMAC_SECRET", format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()))
            .stdin(Stdio::null()).stdout(f.try_clone().map_err(s)?).stderr(f).spawn().map_err(s)?);
        while t.elapsed() < Duration::from_secs(90) {
            if let Some(Ok(Some(c))) = self.bot.as_mut().map(|b| b.try_wait()) { return Err(format!("bot berhenti sendiri ({c}), lihat {}", self.log().display())) }
            if String::from_utf8_lossy(&std::fs::read(self.log()).unwrap_or_default()).contains("Private User Data Stream") { tokio::time::sleep(Duration::from_secs(4)).await; return Ok(t.elapsed().as_secs_f64()) }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Err(format!("bot tidak siap dalam 90 detik, lihat {}", self.log().display()))
    }
    /// TerminateProcess on Windows, SIGKILL elsewhere: no shutdown code runs.
    fn kill(&mut self) { if let Some(mut b) = self.bot.take() { let _ = b.kill(); let _ = b.wait(); } }

    async fn px(&self) -> Res<Decimal> { let b = patient!(self.ex.fetch_order_book(&self.sym, 5))?; b.bids.first().zip(b.asks.first()).map(|(b, a)| (b.price + a.price) / Decimal::TWO).ok_or("order book kosong".into()) }
    async fn held(&self) -> Res<Decimal> { Ok(patient!(self.ex.fetch_open_positions())?.iter().filter(|p| p.symbol == self.sym).map(|p| p.quantity).sum()) }
    async fn orders(&self) -> Res<Vec<OrderFill>> { patient!(self.ex.fetch_open_orders(Some(&self.sym))) }
    async fn stops(&self) -> Res<Vec<OrderFill>> { Ok(self.orders().await?.into_iter().filter(|o| o.order_type == Some(OrderType::StopMarket) && o.reduce_only == Some(true)).collect()) }
    fn known(&self) -> Res<Vec<Position>> { Ok(self.store()?.load_open_positions().map_err(s)?.into_iter().filter(|p| p.symbol == self.sym).collect()) }

    /// One stop on the exchange, full size, at the price the bot has on record.
    async fn protected(&self) -> Res<(bool, String)> {
        let (h, st, k) = (self.held().await?, self.stops().await?, self.known()?);
        let ok = h > Decimal::ZERO && st.len() == 1 && k.len() == 1 && st[0].requested_qty == h && k[0].remaining_quantity == h && st[0].trigger_price == Some(self.spec.round_price(k[0].active_sl));
        Ok((ok, format!("posisi {h}, {} stop {:?} di {:?}, catatan bot: {} posisi, stop {:?}", st.len(), st.first().map(|o| o.requested_qty.normalize()), st.first().and_then(|o| o.trigger_price.map(|t| t.normalize())), k.len(), k.first().map(|p| p.active_sl.normalize()))))
    }
    async fn until_protected(&self, secs: u64) -> Res<(bool, f64, String)> {
        let t = Instant::now();
        loop { let (ok, d) = self.protected().await?; if ok || t.elapsed() > Duration::from_secs(secs) { return Ok((ok, t.elapsed().as_secs_f64(), d)) } tokio::time::sleep(Duration::from_secs(2)).await; }
    }
    /// Opens through the engine and records it the way the daemon does, with the bot off.
    async fn open(&mut self, record: bool) -> Res<Position> {
        self.n += 1; let px = self.px().await?; let qty = self.spec.round_quantity(Decimal::new(25, 0) / px); let sl = self.spec.round_price(bps(px, -500)); let st = self.store()?; let run = format!("restart{}_{}", Utc::now().timestamp(), self.n);
        let r = self.eng(st.clone()).execute_entry_with_hard_sl(&self.sym, Side::Long, qty, Decimal::TWO, px, sl, &self.spec, &run, false).await.map_err(s)?;
        let (now, e) = (Utc::now(), r.fill.avg_price); let id = strategy::TREND_BREAKOUT_STRATEGY_ID;
        let p = Position {
            position_id: Uuid::new_v4(), symbol: self.sym.clone(), side: Side::Long, stage: LifecycleStage::PostEntry, strategy_id: id.into(), entry_price: e, quantity: r.fill.filled_qty, remaining_quantity: r.fill.filled_qty, leverage: Decimal::TWO, hard_sl: sl, active_sl: sl,
            tp_plan: TpPlan { tp1_price: bps(e, 2500), tp1_close_pct: Decimal::ZERO, tp1_first_passage_prob: 0.0, tp2_price: bps(e, 2500), tp2_close_pct: Decimal::ZERO, tp2_first_passage_prob: 0.0, tp3_price: bps(e, 2500), tp3_close_pct: Decimal::ZERO, tp3_first_passage_prob: 0.0, expected_rr: Decimal::ONE },
            tp1_hit: false, tp2_hit: false, windfall_harvested: false, peak_unrealized_pnl: Decimal::ZERO, mfe_r: Decimal::ZERO, mae_r: Decimal::ZERO, realized_pnl: Decimal::ZERO, fees_paid: Decimal::ZERO, funding_paid: Decimal::ZERO,
            exchange_sl_order_id: r.exchange_sl_order_id, exchange_tp1_order_id: None, tp_unprotected: false, tp1_exchange_status: None, reentry_seq_6h: 1, exchange_tp_ceiling_order_id: None,
            thesis: TradeThesis { thesis_id: Uuid::new_v4(), strategy_id: id.into(), regime_at_entry: MarketRegime::Trending, rationale: "drill".into(), structural_invalidation_price: sl, min_momentum_score: 0.0, min_order_flow_alignment: 0.0, max_hold_secs: 72 * 3600, created_at: now, current_health: ThesisHealth::Intact, invalidation_reasons: vec![] },
            opened_at: now, updated_at: now, closed_at: None,
        };
        if record { st.upsert_position(&p).map_err(s)?; }
        Ok(p)
    }
    async fn sell(&self, qty: Decimal) -> Res<()> { self.eng(SqliteStore::open_in_memory().map_err(s)?).execute_reduce_only_exit(&self.sym, Side::Long, qty, None, &self.spec, &format!("outside{}", Uuid::new_v4().simple()), PriorityLevel::P0).await.map(|_| ()).map_err(s) }
    async fn cancel_all(&self) -> Res<()> { patient!(self.ex.cancel_all_orders(&self.sym, PriorityLevel::P0)) }
    fn wipe(&self) { for x in ["", "-wal", "-shm"] { let _ = std::fs::remove_file(format!("{}{x}", self.db().display())); } }
    async fn clean(&mut self) -> Res<()> { self.kill(); let h = self.held().await?; if h > Decimal::ZERO { self.sell(h).await?; } self.cancel_all().await?; self.wipe(); if self.held().await? > Decimal::ZERO { Err("posisi demo masih terbuka".into()) } else { Ok(()) } }

    async fn story_same_position(&mut self) -> Res<()> {
        self.open(true).await?; let t = self.start().await?; let (ok, _, d) = self.until_protected(30).await?;
        self.check("1. Bot hidup dan mengenali posisinya", ok, format!("siap {t:.0} detik; {d}"));
        self.kill(); tokio::time::sleep(Duration::from_secs(5)).await; let (ok, d) = self.protected().await?;
        self.check("2. Bot mati paksa: stop tetap menjaga di Binance", ok, d);
        self.start().await?; let (ok, _, d) = self.until_protected(30).await?;
        self.check("3. Hidup lagi: posisi dilanjutkan, stop tidak dobel", ok, d);

        self.kill(); self.cancel_all().await?; self.start().await?; let (ok, _, d) = self.until_protected(60).await?;
        self.check("4. Stop hilang saat bot mati: dipasang lagi", ok, d);

        let mut slow = 0f64; let mut done = 0; let mut last = String::new();
        for _ in 0..6 { self.cancel_all().await?; tokio::time::sleep(Duration::from_millis(500)).await; let (ok, t, d) = self.until_protected(75).await?; last = d; if !ok { break } done += 1; slow = slow.max(t); }
        self.check("5. Stop dihapus 6 kali berturut-turut: selalu dipasang lagi", done == 6, format!("{done} dari 6, terlama {slow:.0} detik; {last}"));
        if done < 6 { self.kill(); let k = self.known()?; if let Some(p) = k.first() { let st = self.store()?; let _ = self.eng(st).install_exchange_sl_verified(&self.sym, p.side, self.held().await?, p.active_sl, p.hard_sl, None, &self.spec, &format!("rescue{}", Uuid::new_v4().simple())).await; } }

        self.kill(); let half = self.spec.round_quantity(self.held().await? / Decimal::TWO); self.sell(half).await?; self.start().await?; let (ok, _, d) = self.until_protected(60).await?;
        self.check("6. Setengah posisi terjual saat bot mati: jumlah stop ikut menyesuaikan", ok, d);

        self.kill(); let h = self.held().await?; self.sell(h).await?; self.start().await?; let t = Instant::now();
        while (!self.orders().await?.is_empty() || !self.known()?.is_empty()) && t.elapsed() < Duration::from_secs(60) { tokio::time::sleep(Duration::from_secs(1)).await; }
        let (o, k, tr) = (self.orders().await?.len(), self.known()?.len(), self.store()?.list_recent_trades(10).map_err(s)?.len());
        self.check("7. Posisi tertutup saat bot mati: dicatat, sisa order dibersihkan", o == 0 && k == 0 && tr == 1, format!("{o} order tersisa, {k} posisi di catatan, {tr} trade tercatat"));
        Ok(())
    }
    async fn story_lost_database(&mut self) -> Res<()> {
        let p = self.open(false).await?; self.start().await?; let (ok, _, d) = self.until_protected(60).await?; let k = self.known()?;
        self.check("8. Catatan bot hilang: posisi diambil alih, stop aslinya dipakai", ok && k.first().is_some_and(|x| x.active_sl >= p.active_sl), d);
        self.kill(); self.wipe(); self.cancel_all().await?; self.start().await?; let (ok, _, d) = self.until_protected(60).await?;
        self.check("9. Catatan dan stop hilang dua-duanya: tetap diberi stop baru", ok, d);
        Ok(())
    }
    /// As if it was bought higher, the stop vanished, and the price fell through it while the bot was off.
    async fn story_price_fell_through(&mut self) -> Res<()> {
        let mut p = self.open(false).await?; self.cancel_all().await?; let px = p.entry_price;
        p.entry_price = bps(px, 800); p.hard_sl = self.spec.round_price(bps(px, 300)); p.active_sl = p.hard_sl; p.exchange_sl_order_id = None; self.store()?.upsert_position(&p).map_err(s)?;
        let t = Instant::now(); self.start().await?;
        while self.held().await? > Decimal::ZERO && t.elapsed() < Duration::from_secs(120) { tokio::time::sleep(Duration::from_secs(1)).await; }
        let secs = t.elapsed().as_secs_f64(); let h = self.held().await?; tokio::time::sleep(Duration::from_secs(5)).await; let (o, k) = (self.orders().await?.len(), self.known()?.len());
        self.check("10. Harga sudah lewat batas stop saat bot mati: langsung ditutup", h == Decimal::ZERO && o == 0 && k == 0, format!("posisi {h}, {secs:.0} detik sejak bot dinyalakan, {o} order tersisa, {k} posisi di catatan"));
        Ok(())
    }
}

fn read_key() -> Res<(String, String)> {
    let p = std::env::var("DEMO_KEY_FILE").unwrap_or_else(|_| format!("{}/binance-demo.txt", std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()));
    let t = std::fs::read_to_string(&p).map_err(|_| format!("file key belum ada: {p}"))?;
    let v: Vec<&str> = t.lines().filter_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric()).find(|w| w.len() >= 32)).collect();
    if v.len() == 2 { Ok((v[0].into(), v[1].into())) } else { Err("isi file key harus 2 baris: baris 1 API key, baris 2 secret key".into()) }
}

async fn run() -> Res<bool> {
    let a: Vec<String> = std::env::args().collect(); if a.len() < 3 { return Err("pakai: demo_restart <trading-engine-daemon.exe> <folder kerja> [1-3 | bersihkan]".into()) }
    let only = a.get(3).cloned(); let key = read_key()?; let dir = PathBuf::from(&a[2]); std::fs::create_dir_all(&dir).map_err(s)?;
    let mut cfg = EngineConfig::from_file("config/default.toml").map_err(s)?.exchange; cfg.testnet = true; cfg.testnet_rest_base_url = REST.into(); cfg.testnet_ws_base_url = WS.into(); cfg.reserved_p0_weight = 200;
    let ex = Arc::new(BinanceFuturesAdapter::new(&cfg, Some(key.0.clone()), Some(key.1.clone())).map_err(s)?); ex.sync_clock_offset().await.map_err(s)?; ex.verify_one_way_mode().await.map_err(s)?;
    let sym = Symbol::new(SYMBOL); let spec = ex.fetch_contract_specs().await.map_err(s)?.into_iter().find(|x| x.symbol == sym).ok_or("XRPUSDT tidak ada")?;
    let mut r = Rig { ex, key, sym, spec, bin: PathBuf::from(&a[1]), dir, bot: None, starts: 0, n: 0, ok: 0, bad: 0 };
    if a.get(3).is_some_and(|x| x == "bersihkan") { r.clean().await?; println!("bersih"); return Ok(true) }
    if !patient!(r.ex.fetch_open_positions())?.is_empty() || !patient!(r.ex.fetch_open_orders(None))?.is_empty() { return Err("akun demo masih punya posisi/order; jalankan dengan argumen \"bersihkan\" dulu".into()) }
    r.write_config()?; r.wipe(); let mut cut = 0;
    for i in 1..=3 {
        if only.as_ref().is_some_and(|o| o != &i.to_string()) { continue }
        let e = match i { 1 => r.story_same_position().await, 2 => r.story_lost_database().await, _ => r.story_price_fell_through().await };
        if let Err(e) = e { cut += 1; println!("TERPUTUS  cerita {i}: {e}"); }
        r.clean().await?;
    }
    println!("\n{} lulus, {} gagal, {cut} cerita terputus. Bot dinyalakan {} kali. Posisi demo akhir: nol.", r.ok, r.bad, r.starts);
    Ok(r.bad == 0 && cut == 0)
}

#[tokio::main]
async fn main() { match run().await { Ok(true) => {} Ok(false) => std::process::exit(1), Err(e) => { println!("TIDAK JALAN: {e}"); std::process::exit(2) } } }
