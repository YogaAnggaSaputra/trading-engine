#!/usr/bin/env bash
set -euo pipefail

echo "=== VPS Capacity Baseline Benchmark (Target: 2 Core / 4 GB RAM / 60 GB Storage) ==="
echo "CPU cores: $(nproc)"
free -m
df -h /
echo ""
echo "Running Criterion quantitative pipeline micro-benchmarks..."
cargo bench --package engine-bench --bench quant_latency -- --warm-up-time 1 --measurement-time 3
echo ""
echo "Running full 15 Crisis Simulation & Property-Based Invariant Suite..."
cargo test --workspace
