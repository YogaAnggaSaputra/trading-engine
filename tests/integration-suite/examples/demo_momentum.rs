//! Momentum drill on Binance Futures Demo Trading (virtual money): the bot's whole path from the
//! ranker to a closed trade, with real orders at the demo exchange.
//!
//!   cargo run -p integration-suite --example demo_momentum -- <empty work dir> [minutes to wait]
//!
//! Everything is what the daemon runs, except that the ranker's cut-off is lowered so that nearly
//! every breakout is taken; the real cut-off leaves a few trades a day. It therefore tests order
//! handling, not profit. Once the exchange shows the position with its stop, the holding time is
//! declared over and the bot has to close it by itself. Stop any other bot on the account first.
use chrono::{Duration as Days, Utc};
use domain::*;
use exchange_adapter::{BinanceFuturesAdapter, ExchangeAdapter};
use momentum::ranker::Model;
use persistence::{ParquetHistoricalStore, SqliteStore};
use runtime::{trend_ranker::TrendRanker, EngineRuntime};
use rust_decimal::Decimal;
use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

type Res<T> = Result<T, String>;
fn s<E: std::fmt::Display>(e: E) -> String { e.to_string() }
macro_rules! patient { ($call:expr) => { loop { match $call.await { Err(e) if e.to_string().contains("rate limited") => tokio::time::sleep(Duration::from_secs(2)).await, r => break r.map_err(s) } } } }

fn key() -> Res<(String, String)> {
    let p = std::env::var("DEMO_KEY_FILE").unwrap_or_else(|_| format!("{}/binance-demo.txt", std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap_or_default()));
    let t = std::fs::read_to_string(&p).map_err(|_| format!("file key belum ada: {p}"))?;
    let v: Vec<&str> = t.lines().filter_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric()).find(|w| w.len() >= 32)).collect();
    if v.len() == 2 { Ok((v[0].into(), v[1].into())) } else { Err("isi file key harus 2 baris".into()) }
}

async fn run() -> Res<bool> {
    let dir = PathBuf::from(std::env::args().nth(1).ok_or("beri folder kerja kosong")?);
    let minutes: u64 = std::env::args().nth(2).and_then(|m| m.parse().ok()).unwrap_or(75);
    std::fs::create_dir_all(&dir).map_err(s)?;
    let mut cfg = EngineConfig::from_file("config/demo-momentum.toml").map_err(s)?;
    cfg.storage.sqlite_path = dir.join("drill.db").to_string_lossy().into();
    cfg.storage.parquet_dir = dir.join("parquet").to_string_lossy().into();
    cfg.validate().map_err(s)?;
    if !cfg.exchange.is_demo_exchange() { return Err("bukan bursa demo".into()) }
    let _guard = observability::init_logging(dir.join("logs"), false);
    let (k, secret) = key()?;
    let ex = Arc::new(BinanceFuturesAdapter::new(&cfg.exchange, Some(k), Some(secret)).map_err(s)?);
    ex.sync_clock_offset().await.map_err(s)?;
    if !patient!(ex.fetch_open_positions())?.is_empty() { return Err("akun demo masih punya posisi, tutup dulu".into()) }
    let before = patient!(ex.fetch_account_balance())?.total_wallet_balance;

    let store = SqliteStore::open(&cfg.storage.sqlite_path).map_err(s)?;
    let parquet = ParquetHistoricalStore::new(&cfg.storage.parquet_dir, 7).map_err(s)?;
    let rt = EngineRuntime::new(cfg.clone(), ex.clone(), store.clone(), parquet).map_err(s)?;
    let mut public = cfg.exchange.clone();
    public.testnet = false;
    let json = include_str!("../../../crates/momentum/src/ranker_model.json");
    let loose = json.replace("\"top_quantile\":0.9", "\"top_quantile\":0.0");
    if loose == json { return Err("isi model berubah".into()) }
    rt.use_trend_ranker(Arc::new(TrendRanker::with_model(Arc::new(BinanceFuturesAdapter::new(&public, None, None).map_err(s)?), Model::parse(&loose)?)));
    rt.bootstrap().await.map_err(s)?;
    let loops = rt.spawn_background_loops();

    let (mut ok, mut bad) = (0, 0);
    let mut check = |name: &str, pass: bool, detail: String| { if pass { ok += 1 } else { bad += 1 } println!("{}  {name} | {detail}", if pass { "LULUS" } else { "GAGAL" }); };
    println!("MENUNGGU sinyal, paling lama {minutes} menit");
    let t = Instant::now();
    let pos = loop {
        if let Some(p) = rt.portfolio.read().unwrap().open_positions.values().next().cloned() { break Some(p) }
        if t.elapsed() > Duration::from_secs(minutes * 60) { break None }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let Some(first) = pos else { loops.iter().for_each(|h| h.abort()); return Err("tidak ada sinyal dalam waktu tunggu".into()) };
    // One reconciliation later the bot's record and the exchange must agree.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let sym = first.symbol.clone();
    let pos = rt.portfolio.read().unwrap().open_positions.get(&sym).cloned().unwrap_or(first);
    let held = patient!(ex.fetch_open_positions())?.into_iter().find(|p| p.symbol == sym);
    let orders = patient!(ex.fetch_open_orders(Some(&sym)))?;
    let stops: Vec<_> = orders.iter().filter(|o| o.order_type == Some(OrderType::StopMarket) && o.reduce_only == Some(true)).collect();
    check("masuk lewat pemilih momentum", pos.strategy_id == strategy::TREND_BREAKOUT_STRATEGY_ID, format!("{sym} {} {} di {} | {}", pos.side, pos.quantity.normalize(), pos.entry_price.normalize(), pos.thesis.rationale));
    check("posisi di bursa sama dengan catatan bot", held.as_ref().is_some_and(|h| h.quantity == pos.remaining_quantity && h.side == Some(pos.side)), format!("bursa {:?}, bot {}", held.as_ref().map(|h| h.quantity.normalize()), pos.remaining_quantity.normalize()));
    check("tepat satu stop di bursa, seukuran posisi, harga sama", stops.len() == 1 && stops[0].requested_qty == pos.remaining_quantity && stops[0].trigger_price == Some(pos.active_sl), format!("{} stop, {:?} di {:?}, catatan {}", stops.len(), stops.first().map(|o| o.requested_qty.normalize()), stops.first().and_then(|o| o.trigger_price.map(|p| p.normalize())), pos.active_sl.normalize()));
    let risk = (pos.entry_price - pos.hard_sl).abs() * pos.quantity;
    let wide = (pos.entry_price - pos.hard_sl).abs() / pos.entry_price * Decimal::ONE_HUNDRED;
    check("stop di sisi rugi dan risikonya di bawah batas", (pos.hard_sl < pos.entry_price) == (pos.side == Side::Long) && risk <= before * cfg.risk.max_risk_per_trade_pct / Decimal::ONE_HUNDRED, format!("jarak {:.2}%, risiko {:.2} dari {:.2} USDT", wide, risk, before));

    // Every open trade is over its holding time, including one that opens meanwhile.
    let mut others = std::collections::HashSet::new();
    let (t, mut quiet) = (Instant::now(), 0);
    while quiet < 20 && t.elapsed() < Duration::from_secs(90) {
        quiet += 1;
        for p in rt.portfolio.write().unwrap().open_positions.values_mut() {
            p.opened_at = Utc::now() - Days::seconds(p.thesis.max_hold_secs + 60);
            others.insert(p.symbol.clone());
            quiet = 0;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    let secs = t.elapsed().as_secs_f64() - 6.0;
    let left = patient!(ex.fetch_open_positions())?;
    check("bot menutup sendiri saat waktunya habis", left.is_empty() && rt.portfolio.read().unwrap().open_positions.is_empty(), format!("{} posisi ditutup dalam {secs:.1} detik, sisa di bursa {}", others.len(), left.len()));
    let mut rest = 0;
    for o in &others { rest += patient!(ex.fetch_open_orders(Some(o)))?.len(); }
    check("tidak ada order tertinggal", rest == 0, format!("{rest} order"));
    let trades = store.list_recent_trades(10).map_err(s)?;
    let after = patient!(ex.fetch_account_balance())?.total_wallet_balance;
    check("trade tercatat di database", trades.iter().any(|t| t.symbol == sym), format!("{} trade, saldo {:.4} -> {:.4} USDT", trades.len(), before, after));
    loops.iter().for_each(|h| h.abort());
    println!("\n{ok} lulus, {bad} gagal");
    Ok(bad == 0)
}

#[tokio::main]
async fn main() {
    match run().await { Ok(true) => {} Ok(false) => std::process::exit(1), Err(e) => { println!("TIDAK JALAN: {e}"); std::process::exit(2) } }
}
