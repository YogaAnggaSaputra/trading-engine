//! Records the market part of the phone app's example: one hourly choice with
//! its reasons, and two minutes of real prices. Reads public data only: no key,
//! no bot loops, no orders. Takes about seven minutes.
//!
//!   cargo run --release -p runtime --example record_sample -- out.json

use chrono::Utc;
use domain::EngineConfig;
use exchange_adapter::{BinanceFuturesAdapter, ExchangeAdapter};
use runtime::trend_ranker::{Progress, TrendRanker};
use rust_decimal::prelude::ToPrimitive;
use serde_json::json;
use std::{sync::Arc, time::Duration};

const FRAMES: usize = 60;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args().nth(1).ok_or("usage: record_sample <out.json>")?;
    let mut ex = EngineConfig::default_paper().exchange;
    ex.testnet = false;
    let source: Arc<dyn ExchangeAdapter> = Arc::new(BinanceFuturesAdapter::new(&ex, None, None)?);
    let ranker = TrendRanker::new(source.clone())?;
    loop {
        let wait = match ranker.step(Utc::now()).await {
            Ok(Progress::Done) => break,
            Ok(Progress::Loading { pairs_left }) => {
                eprintln!("{pairs_left} pairs left");
                3
            }
            Err(e) => {
                eprintln!("{e}, retrying");
                15
            }
        };
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
    let now = Utc::now();
    let pairs = ranker.pairs();
    let places = ranker.places();
    let mut liquid: Vec<_> = places.iter().filter(|p| p.place.liquid).map(|p| p.symbol.clone()).collect();
    liquid.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    let (mut frames, mut market) = (Vec::new(), Vec::new());
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    for i in 0..FRAMES {
        tick.tick().await;
        let all = source.fetch_24h_tickers().await?;
        let price = |s: &domain::Symbol| all.iter().find(|t| t.symbol == *s).and_then(|t| t.last_price.to_f64());
        frames.push(liquid.iter().map(price).collect::<Vec<_>>());
        if i % 12 == 0 {
            let rows: Vec<_> = all
                .iter()
                .filter(|t| pairs.contains(&t.symbol))
                .map(|t| (t.symbol.clone(), t.last_price, t.price_change_pct_24h, t.quote_volume_24h.round().to_f64()))
                .collect();
            market.push(rows);
        }
    }
    let doc = json!({
        "recorded_at": now, "ranking": ranker.view(now, |_| true), "places": places, "facts": ranker.facts(),
        "trained_until": ranker.trained_until(), "market": market, "pairs": liquid, "frames": frames,
    });
    std::fs::write(&out, serde_json::to_vec(&doc)?)?;
    eprintln!("written: {} candidates, {} liquid pairs", doc["facts"].as_array().map_or(0, |f| f.len()), liquid.len());
    Ok(())
}
