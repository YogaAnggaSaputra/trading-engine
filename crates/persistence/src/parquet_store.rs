use arrow_array::{Array, Float64Array, Int64Array, RecordBatch, StringArray, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use chrono::{DateTime, Duration, TimeZone, Utc};
use domain::{Candle, DomainError, Symbol, Timeframe};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Apache Parquet (Zstandard compressed) historical storage with rolling retention (PRD Doc 02 Sec 4).
#[derive(Clone)]
pub struct ParquetHistoricalStore {
    root_dir: PathBuf,
    retention_days: u64,
}

impl ParquetHistoricalStore {
    pub fn new(root_dir: impl AsRef<Path>, retention_days: u64) -> Result<Self, DomainError> {
        let dir = root_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)
            .map_err(|e| DomainError::Persistence(format!("create parquet dir: {e}")))?;
        Ok(Self {
            root_dir: dir,
            retention_days,
        })
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    fn candle_schema() -> Arc<Schema> {
        Arc::new(Schema::new(vec![
            Field::new("symbol", DataType::Utf8, false),
            Field::new("timeframe", DataType::Utf8, false),
            Field::new("open_time_ms", DataType::Int64, false),
            Field::new("close_time_ms", DataType::Int64, false),
            Field::new("open", DataType::Float64, false),
            Field::new("high", DataType::Float64, false),
            Field::new("low", DataType::Float64, false),
            Field::new("close", DataType::Float64, false),
            Field::new("volume", DataType::Float64, false),
            Field::new("quote_volume", DataType::Float64, false),
            Field::new("trades", DataType::UInt64, false),
        ]))
    }

    pub fn write_candles(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        partition_tag: &str,
        candles: &[Candle],
    ) -> Result<PathBuf, DomainError> {
        if candles.is_empty() {
            return Err(DomainError::Persistence("cannot write empty candle batch".into()));
        }
        let dir = self
            .root_dir
            .join("candles")
            .join(symbol.as_str())
            .join(timeframe.as_binance_str());
        std::fs::create_dir_all(&dir)
            .map_err(|e| DomainError::Persistence(format!("create partition dir: {e}")))?;
        let file_path = dir.join(format!("{partition_tag}.parquet"));

        // Merge with existing candles in the same partition (deduplicated by open_time_ms)
        // so frequent 120-bar refreshes accumulate full daily history instead of overwriting earlier bars.
        let mut merged_map: std::collections::BTreeMap<i64, Candle> =
            std::collections::BTreeMap::new();
        if file_path.exists() {
            if let Ok(existing) = self.read_candles(&file_path) {
                for c in existing {
                    merged_map.insert(c.open_time.timestamp_millis(), c);
                }
            }
        }
        for c in candles {
            merged_map.insert(c.open_time.timestamp_millis(), c.clone());
        }
        let merged: Vec<Candle> = merged_map.into_values().collect();
        let candles = &merged;

        let symbols: Vec<&str> = candles.iter().map(|c| c.symbol.as_str()).collect();
        let tfs: Vec<&str> = candles
            .iter()
            .map(|c| c.timeframe.as_binance_str())
            .collect();
        let open_ts: Vec<i64> = candles
            .iter()
            .map(|c| c.open_time.timestamp_millis())
            .collect();
        let close_ts: Vec<i64> = candles
            .iter()
            .map(|c| c.close_time.timestamp_millis())
            .collect();
        let opens: Vec<f64> = candles
            .iter()
            .map(|c| c.open.to_f64().unwrap_or(0.0))
            .collect();
        let highs: Vec<f64> = candles
            .iter()
            .map(|c| c.high.to_f64().unwrap_or(0.0))
            .collect();
        let lows: Vec<f64> = candles
            .iter()
            .map(|c| c.low.to_f64().unwrap_or(0.0))
            .collect();
        let closes: Vec<f64> = candles
            .iter()
            .map(|c| c.close.to_f64().unwrap_or(0.0))
            .collect();
        let vols: Vec<f64> = candles
            .iter()
            .map(|c| c.volume.to_f64().unwrap_or(0.0))
            .collect();
        let qvols: Vec<f64> = candles
            .iter()
            .map(|c| c.quote_volume.to_f64().unwrap_or(0.0))
            .collect();
        let trades: Vec<u64> = candles.iter().map(|c| c.trades).collect();

        let schema = Self::candle_schema();
        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![
                Arc::new(StringArray::from(symbols)),
                Arc::new(StringArray::from(tfs)),
                Arc::new(Int64Array::from(open_ts)),
                Arc::new(Int64Array::from(close_ts)),
                Arc::new(Float64Array::from(opens)),
                Arc::new(Float64Array::from(highs)),
                Arc::new(Float64Array::from(lows)),
                Arc::new(Float64Array::from(closes)),
                Arc::new(Float64Array::from(vols)),
                Arc::new(Float64Array::from(qvols)),
                Arc::new(UInt64Array::from(trades)),
            ],
        )
        .map_err(|e| DomainError::Persistence(format!("arrow batch: {e}")))?;

        let props = WriterProperties::builder()
            .set_compression(Compression::ZSTD(ZstdLevel::try_new(3).unwrap()))
            .build();
        let tmp_path = dir.join(format!(".{partition_tag}.parquet.tmp"));
        let file = File::create(&tmp_path)
            .map_err(|e| DomainError::Persistence(format!("create parquet file: {e}")))?;
        let mut writer = ArrowWriter::try_new(file, schema, Some(props))
            .map_err(|e| DomainError::Persistence(format!("parquet writer: {e}")))?;
        writer
            .write(&batch)
            .map_err(|e| DomainError::Persistence(format!("parquet write: {e}")))?;
        writer
            .close()
            .map_err(|e| DomainError::Persistence(format!("parquet close: {e}")))?;
        std::fs::rename(&tmp_path, &file_path)
            .map_err(|e| DomainError::Persistence(format!("rename parquet file: {e}")))?;
        Ok(file_path)
    }

    /// Reads historical candles across all daily Parquet partitions for a symbol & timeframe,
    /// sorted chronologically, deduplicated by `open_time`, and bounded to the most recent `max_bars`.
    pub fn read_candles_for_symbol(
        &self,
        symbol: &Symbol,
        timeframe: Timeframe,
        max_bars: usize,
    ) -> Result<Vec<Candle>, DomainError> {
        let dir = self
            .root_dir
            .join("candles")
            .join(symbol.as_str())
            .join(timeframe.as_binance_str());
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| DomainError::Persistence(format!("read parquet symbol dir: {e}")))?
            .filter_map(|e| e.ok().map(|x| x.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("parquet"))
            .collect();
        files.sort();

        let mut by_open: std::collections::BTreeMap<i64, Candle> =
            std::collections::BTreeMap::new();
        for f in files {
            if let Ok(batch) = self.read_candles(&f) {
                for c in batch {
                    by_open.insert(c.open_time.timestamp_millis(), c);
                }
            }
        }
        let mut all: Vec<Candle> = by_open.into_values().collect();
        if max_bars > 0 && all.len() > max_bars {
            let start = all.len() - max_bars;
            all.drain(0..start);
        }
        Ok(all)
    }

    pub fn read_candles(&self, file_path: impl AsRef<Path>) -> Result<Vec<Candle>, DomainError> {
        let file = File::open(file_path.as_ref())
            .map_err(|e| DomainError::Persistence(format!("open parquet: {e}")))?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| DomainError::Persistence(format!("parquet reader: {e}")))?;
        let reader = builder
            .build()
            .map_err(|e| DomainError::Persistence(format!("parquet build: {e}")))?;

        let mut out = Vec::new();
        for batch_res in reader {
            let batch = batch_res.map_err(|e| DomainError::Persistence(format!("batch: {e}")))?;
            let sym_col = batch
                .column(0)
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| DomainError::Persistence("invalid symbol col".into()))?;
            let tf_col = batch
                .column(1)
                .as_any()
                .downcast_ref::<StringArray>()
                .ok_or_else(|| DomainError::Persistence("invalid tf col".into()))?;
            let open_ts = batch
                .column(2)
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| DomainError::Persistence("invalid open_ts".into()))?;
            let close_ts = batch
                .column(3)
                .as_any()
                .downcast_ref::<Int64Array>()
                .ok_or_else(|| DomainError::Persistence("invalid close_ts".into()))?;
            let opens = batch.column(4).as_any().downcast_ref::<Float64Array>().unwrap();
            let highs = batch.column(5).as_any().downcast_ref::<Float64Array>().unwrap();
            let lows = batch.column(6).as_any().downcast_ref::<Float64Array>().unwrap();
            let closes = batch.column(7).as_any().downcast_ref::<Float64Array>().unwrap();
            let vols = batch.column(8).as_any().downcast_ref::<Float64Array>().unwrap();
            let qvols = batch.column(9).as_any().downcast_ref::<Float64Array>().unwrap();
            let trades = batch.column(10).as_any().downcast_ref::<UInt64Array>().unwrap();

            for i in 0..batch.num_rows() {
                let tf = match tf_col.value(i) {
                    "1m" => Timeframe::M1,
                    "5m" => Timeframe::M5,
                    "15m" => Timeframe::M15,
                    "1h" => Timeframe::H1,
                    "4h" => Timeframe::H4,
                    _ => Timeframe::D1,
                };
                out.push(Candle {
                    symbol: Symbol::new(sym_col.value(i)),
                    timeframe: tf,
                    open_time: Utc
                        .timestamp_millis_opt(open_ts.value(i))
                        .single()
                        .unwrap_or_else(Utc::now),
                    close_time: Utc
                        .timestamp_millis_opt(close_ts.value(i))
                        .single()
                        .unwrap_or_else(Utc::now),
                    open: Decimal::from_f64(opens.value(i)).unwrap_or(Decimal::ZERO),
                    high: Decimal::from_f64(highs.value(i)).unwrap_or(Decimal::ZERO),
                    low: Decimal::from_f64(lows.value(i)).unwrap_or(Decimal::ZERO),
                    close: Decimal::from_f64(closes.value(i)).unwrap_or(Decimal::ZERO),
                    volume: Decimal::from_f64(vols.value(i)).unwrap_or(Decimal::ZERO),
                    quote_volume: Decimal::from_f64(qvols.value(i)).unwrap_or(Decimal::ZERO),
                    trades: trades.value(i),
                    is_closed: true,
                });
            }
        }
        Ok(out)
    }

    /// Enforces rolling retention to guarantee VPS disk budget compliance (PRD Doc 05 Edge Case #12).
    pub fn enforce_rolling_retention(&self) -> Result<usize, DomainError> {
        let cutoff: DateTime<Utc> = Utc::now() - Duration::days(self.retention_days as i64);
        let mut removed = 0usize;
        self.prune_dir(&self.root_dir, cutoff, &mut removed)?;
        Ok(removed)
    }

    fn prune_dir(
        &self,
        dir: &Path,
        cutoff: DateTime<Utc>,
        removed: &mut usize,
    ) -> Result<(), DomainError> {
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)
            .map_err(|e| DomainError::Persistence(format!("read_dir: {e}")))?
        {
            let entry = entry.map_err(|e| DomainError::Persistence(e.to_string()))?;
            let path = entry.path();
            if path.is_dir() {
                self.prune_dir(&path, cutoff, removed)?;
            } else if path.extension().and_then(|e| e.to_str()) == Some("parquet") {
                if let Ok(meta) = entry.metadata() {
                    if let Ok(modified) = meta.modified() {
                        let dt: DateTime<Utc> = modified.into();
                        if dt < cutoff && std::fs::remove_file(&path).is_ok() {
                            *removed += 1;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
