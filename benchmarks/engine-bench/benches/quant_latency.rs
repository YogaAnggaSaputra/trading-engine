use criterion::{black_box, criterion_group, criterion_main, Criterion};
use domain::Timeframe;
use market_data::RingBuffer;
use market_structure::analyze_market_structure;
use quantitative::compute_shared_features;
use regime::assess_regime;
use simulation::generate_synthetic_candles;

fn bench_quant_pipeline(c: &mut Criterion) {
    let candles = generate_synthetic_candles("BTCUSDT", Timeframe::M5, 120, 90_000.0, 0.0005, 0.003);

    c.bench_function("shared_quant_features_120_bars", |b| {
        b.iter(|| compute_shared_features(black_box(&candles)))
    });

    c.bench_function("full_quant_structure_regime_pass", |b| {
        b.iter(|| {
            let f = compute_shared_features(black_box(&candles));
            let s = analyze_market_structure(black_box(&candles), black_box(&candles));
            let r = assess_regime(&f, black_box(&candles));
            black_box((f, s, r))
        })
    });

    c.bench_function("ring_buffer_512_push", |b| {
        let mut rb = RingBuffer::new(512);
        b.iter(|| {
            for i in 0..512usize {
                rb.push(black_box(i));
            }
        })
    });
}

criterion_group!(benches, bench_quant_pipeline);
criterion_main!(benches);
