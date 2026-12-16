//! Parquet 输出: 和 CSV 导出共用同一套流式解码, 但保留列的真实类型.
//!
//! 类型映射:
//! - String / 其他文字类型 → UTF8
//! - Int64 → INT64
//! - Double → DOUBLE
//! - Bool → BOOLEAN
//! - Decimal → DECIMAL(28, 4)(模型里就是放大 10^4 的整数)
//! - DateTime → TIMESTAMP(ms, UTC)(由 OLE 日序换算)

use std::fs::File;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Instant;

use arrow_array::{
    ArrayRef, BooleanArray, Decimal128Array, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampMillisecondArray,
};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::abf::Abf;
use crate::export::{Cell, ColumnStream, ExportOptions, ExportProgress, ExportStats};
use crate::metadata::{AmoType, ColumnInfo, TableInfo};
use crate::{Error, Result};

fn pearquet_err(err: impl std::fmt::Display) -> Error {
    Error::Format(format!("写 parquet 失败: {err}"))
}

fn arrow_type(ty: AmoType) -> DataType {
    match ty {
        AmoType::Int64 => DataType::Int64,
        AmoType::Double => DataType::Float64,
        AmoType::Decimal => DataType::Decimal128(28, 4),
        AmoType::DateTime => DataType::Timestamp(TimeUnit::Millisecond, None),
        AmoType::Bool => DataType::Boolean,
        // String / Binary / Automatic / Other 一律按文本存, 不丢数据
        _ => DataType::Utf8,
    }
}

fn cell_to_text(cell: &Cell) -> Option<String> {
    match cell {
        Cell::Null => None,
        Cell::Text(s) => Some(s.clone()),
        Cell::Int(i) => Some(i.to_string()),
        Cell::Real(f) => Some(crate::format::float_text(*f)),
        Cell::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Cell::TimestampMs(t) => Some(t.to_string()),
        Cell::Decimal(d) => Some(crate::format::decimal_text(*d)),
    }
}

fn make_array(ty: AmoType, cells: &[Cell]) -> Result<ArrayRef> {
    let arr: ArrayRef = match arrow_type(ty) {
        DataType::Int64 => {
            let values: Vec<Option<i64>> = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::Int(i) => Some(*i),
                    Cell::Real(f) => Some(f.round() as i64),
                    Cell::Bool(b) => Some(*b as i64),
                    Cell::Text(s) => s.parse::<i64>().ok(),
                    Cell::Decimal(d) => Some(*d / 10_000),
                    Cell::TimestampMs(t) => Some(*t),
                })
                .collect();
            std::sync::Arc::new(Int64Array::from(values))
        }
        DataType::Float64 => {
            let values: Vec<Option<f64>> = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::Real(f) => Some(*f),
                    Cell::Int(i) => Some(*i as f64),
                    Cell::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
                    Cell::Text(s) => s.parse::<f64>().ok(),
                    Cell::Decimal(d) => Some(*d as f64 / 10_000.0),
                    Cell::TimestampMs(t) => Some(*t as f64),
                })
                .collect();
            std::sync::Arc::new(Float64Array::from(values))
        }
        DataType::Boolean => {
            let values: Vec<Option<bool>> = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::Bool(b) => Some(*b),
                    Cell::Int(i) => Some(*i != 0),
                    Cell::Real(f) => Some(*f != 0.0),
                    Cell::Text(s) => match s.to_ascii_lowercase().as_str() {
                        "true" | "1" => Some(true),
                        "false" | "0" => Some(false),
                        _ => None,
                    },
                    Cell::Decimal(d) => Some(*d != 0),
                    Cell::TimestampMs(t) => Some(*t != 0),
                })
                .collect();
            std::sync::Arc::new(BooleanArray::from(values))
        }
        DataType::Timestamp(_, _) => {
            let values: Vec<Option<i64>> = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::TimestampMs(t) => Some(*t),
                    Cell::Int(i) => Some(*i),
                    Cell::Real(f) => Some(f.round() as i64),
                    Cell::Text(s) => s.parse::<i64>().ok(),
                    _ => None,
                })
                .collect();
            std::sync::Arc::new(TimestampMillisecondArray::from(values))
        }
        DataType::Decimal128(_, _) => {
            let values: Vec<Option<i128>> = cells
                .iter()
                .map(|c| match c {
                    Cell::Null => None,
                    Cell::Decimal(d) => Some(*d as i128),
                    Cell::Int(i) => Some(*i as i128),
                    Cell::Real(f) => Some((f * 10_000.0).round() as i128),
                    Cell::Text(s) => s.parse::<i128>().ok(),
                    _ => None,
                })
                .collect();
            let arr = Decimal128Array::from(values)
                .with_precision_and_scale(28, 4)
                .map_err(pearquet_err)?;
            std::sync::Arc::new(arr)
        }
        _ => {
            let values: Vec<Option<String>> = cells.iter().map(cell_to_text).collect();
            std::sync::Arc::new(StringArray::from(values))
        }
    };
    Ok(arr)
}

/// 把一张表流式写成 Parquet 文件.
///
/// `progress` 的语义和 CSV 导出一致: 建流阶段每列一次, 写数据阶段每批(最多 65536 行)一次.
pub fn export_parquet_table(
    abf: &Abf,
    data: &[u8],
    table: &TableInfo,
    opts: &ExportOptions,
    path: &Path,
    mut progress: impl FnMut(ExportProgress),
) -> Result<ExportStats> {
    let build_started = Instant::now();

    // 选列规则与 CSV 导出保持一致
    let mut wanted: Vec<&ColumnInfo> = Vec::new();
    for col in &table.columns {
        if !opts.include_hidden && col.hidden {
            continue;
        }
        if let Some(names) = &opts.columns {
            if !names.iter().any(|n| n == &col.name) {
                continue;
            }
        }
        wanted.push(col);
    }
    if wanted.is_empty() {
        return Err(Error::Format(format!(
            "表 {} 没有可导出的列(检查 --columns / --include-hidden)",
            table.name
        )));
    }
    if let Some(names) = &opts.columns {
        for n in names {
            if !wanted.iter().any(|c| &c.name == n) {
                return Err(Error::Format(format!("列 {n:?} 不存在或没有存储数据")));
            }
        }
    }

    let mut streams: Vec<ColumnStream> = Vec::with_capacity(wanted.len());
    for (ix, col) in wanted.iter().enumerate() {
        progress(ExportProgress::Preparing {
            column: ix + 1,
            columns: wanted.len(),
            name: col.name.clone(),
        });
        streams.push(ColumnStream::build(abf, data, col)?);
    }

    let seg_count = streams[0].segment_count();
    for s in &streams[1..] {
        if s.segment_count() != seg_count {
            return Err(Error::Format(format!(
                "表的列段数不一致: {} 有 {} 段, {} 有 {} 段",
                streams[0].col.name,
                seg_count,
                s.col.name,
                s.segment_count()
            )));
        }
    }

    let fields: Vec<Field> = wanted
        .iter()
        .map(|col| Field::new(col.name.clone(), arrow_type(col.ty), true))
        .collect();
    let schema = std::sync::Arc::new(Schema::new(fields));

    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_created_by(format!("pbix2csv {}", env!("CARGO_PKG_VERSION")))
        .build();
    let file = File::create(path)?;
    let mut writer = ArrowWriter::try_new(file, schema.clone(), Some(props)).map_err(pearquet_err)?;

    let build_elapsed = build_started.elapsed();
    let started = Instant::now();

    const CHUNK_ROWS: usize = 65_536;
    let mut rows: u64 = 0;
    let limit = opts.limit.unwrap_or(u64::MAX);
    let mut cancelled = false;

    'outer: for s in 0..seg_count {
        if let Some(flag) = &opts.cancel {
            if flag.load(Ordering::Relaxed) {
                cancelled = true;
                break 'outer;
            }
        }

        let mut segment: Vec<Vec<Cell>> = Vec::with_capacity(streams.len());
        for st in &mut streams {
            match st.next_segment_cells()? {
                Some(v) => segment.push(v),
                None => break 'outer,
            }
        }

        let seg_rows = segment[0].len();
        for v in &segment[1..] {
            if v.len() != seg_rows {
                return Err(Error::Format(format!(
                    "段 {s} 的行数不一致: {} 行 vs {} 行",
                    seg_rows,
                    v.len()
                )));
            }
        }

        let mut offset = 0usize;
        while offset < seg_rows {
            if rows >= limit {
                break 'outer;
            }
            if let Some(flag) = &opts.cancel {
                if flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'outer;
                }
            }

            let remain_limit = limit.saturating_sub(rows);
            let take = CHUNK_ROWS
                .min(seg_rows - offset)
                .min(remain_limit.min(usize::MAX as u64) as usize);
            if take == 0 {
                break 'outer;
            }

            let mut arrays: Vec<ArrayRef> = Vec::with_capacity(segment.len());
            for (ci, cells) in segment.iter().enumerate() {
                arrays.push(make_array(wanted[ci].ty, &cells[offset..offset + take])?);
            }
            let batch = RecordBatch::try_new(schema.clone(), arrays).map_err(pearquet_err)?;
            writer.write(&batch).map_err(pearquet_err)?;

            rows += take as u64;
            offset += take;
            progress(ExportProgress::Writing {
                rows,
                segment: s,
                segments: seg_count,
            });
        }

        progress(ExportProgress::Writing {
            rows,
            segment: s + 1,
            segments: seg_count,
        });
    }

    if cancelled {
        let _ = writer.close();
    } else {
        writer.close().map_err(pearquet_err)?;
    }

    Ok(ExportStats {
        rows,
        segments: seg_count,
        cancelled,
        build_elapsed,
        elapsed: started.elapsed(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::csv::CsvOptions;
    use crate::metadata::Model;
    use crate::verify::verify_parquet_file;
    use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
    use parquet::file::reader::{FileReader as _, SerializedFileReader};
    use std::path::PathBuf;

    #[test]
    fn parquet_roundtrip_sample() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/small.pbix");
        if !path.exists() {
            return;
        }
        let data = crate::xpress9::load_abf(&path, 256 << 20).unwrap();
        let abf = Abf::parse(data.as_slice()).unwrap();
        let entry = abf
            .find("metadata.sqlitedb")
            .into_iter()
            .next()
            .unwrap();
        let model = Model::open(abf.read(data.as_slice(), entry).unwrap()).unwrap();
        let table = model.tables.iter().find(|t| t.name == "GL_TEST").unwrap();
        let out = std::env::temp_dir().join(format!(
            "pbix2csv-test-{}.parquet",
            std::process::id()
        ));

        let opts = ExportOptions {
            columns: None,
            limit: Some(10),
            include_hidden: false,
            cancel: None,
            csv: CsvOptions::default(),
        };
        let stats = export_parquet_table(&abf, data.as_slice(), table, &opts, &out, |_| {}).unwrap();
        assert_eq!(stats.rows, 10);

        let reader = SerializedFileReader::new(std::fs::File::open(&out).unwrap()).unwrap();
        let cols = reader.metadata().file_metadata().schema_descr().num_columns();
        assert!(cols > 0);
        let report = verify_parquet_file(&out, cols, 10, |_, _| {}).unwrap();
        assert_eq!(report.rows, 10);
        assert_eq!(report.sha256.len(), 64);

        let builder =
            ParquetRecordBatchReaderBuilder::try_new(std::fs::File::open(&out).unwrap()).unwrap();
        let reader = builder.build().unwrap();
        let mut total = 0usize;
        for batch in reader {
            total += batch.unwrap().num_rows();
        }
        assert_eq!(total, 10);

        let _ = std::fs::remove_file(out);
    }
}