//! 流式导出(S7): 按 VertiPaq 段推进, 一边解码一边写 CSV.
//!
//! 关键约束: **一次只持有一个段的所有列**.段大小由引擎决定(大样本约 2 MiB
//! 解压后百万行量级), 所以峰值内存与表总行数无关.
//!
//! `.idf` 是段顺序排列的, 这里用游标按需取段, 不预先把整个文件切成结构体.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::abf::Abf;
use crate::column::{
    decode_segment_ids, next_idf_segment, parse_idfmeta, value_of, XM_DATA_ID_NULL,
};
use crate::csv::{CsvOptions, CsvSink};
use crate::dictionary::{Dictionary, Value};
use crate::format::render_value;
use crate::metadata::{AmoType, ColumnInfo, TableInfo};
use crate::{Error, Result};

#[derive(Debug, Clone, Default)]
pub struct ExportOptions {
    /// 只导这些列;None 表示全部可见列
    pub columns: Option<Vec<String>>,
    /// 最多导多少行
    pub limit: Option<u64>,
    /// 连隐藏列一起导
    pub include_hidden: bool,
    /// 置位后在下个段边界停下;已经写出的部分留给调用方处理(通常是删掉)
    pub cancel: Option<Arc<AtomicBool>>,
    pub csv: CsvOptions,
}

/// 导出过程中的一次进度回调.
///
/// 分两段: 先**建流**(每列读字典、解析 idfmeta, 大表上这一步能占十几秒到几十秒),
/// 再**写行**.之前只报写行, 建流那段时间界面上什么都不会变, 看起来像卡死.
#[derive(Debug, Clone)]
pub enum ExportProgress {
    /// 正在准备第 `column` 列(共 `columns` 列)
    Preparing {
        column: usize,
        columns: usize,
        name: String,
    },
    /// 已写 `rows` 行, 完成 `segment` / `segments` 段
    Writing {
        rows: u64,
        segment: usize,
        segments: usize,
    },
}

#[derive(Debug, Clone)]
pub struct ExportStats {
    pub rows: u64,
    pub segments: usize,
    /// 因为取消而提前结束;此时 CSV 是不完整的
    pub cancelled: bool,
    /// 建流(读字典、解析 idfmeta)耗时
    pub build_elapsed: Duration,
    /// 真正的解码 + 写盘耗时
    pub elapsed: Duration,
}

/// 一个分区的顺序游标.
struct PartCursor<'a> {
    idf: &'a [u8],
    pos: usize,
    metas: Vec<crate::column::SegmentMeta>,
    seg: usize,
}

/// 导出 Parquet 时用的带类型单元格(和 CSV 的文本单元格一一对应).
#[derive(Debug, Clone)]
pub(crate) enum Cell {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Bool(bool),
    /// DateTime: 自 1970-01-01 UTC 起的毫秒
    TimestampMs(i64),
    /// Decimal: 放大 10^4 的整数
    Decimal(i64),
}

const OLE_UNIX_OFFSET_MS: i64 = 25_569 * 86_400_000;

fn ole_days_to_unix_ms(days: f64) -> i64 {
    let total_ms = (days * 86_400_000.0).round();
    if !total_ms.is_finite() {
        return 0;
    }
    (total_ms as i128 - OLE_UNIX_OFFSET_MS as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn ticks_to_unix_ms(ticks: i64) -> i64 {
    let ms = (ticks as i128).div_euclid(10_000);
    (ms - OLE_UNIX_OFFSET_MS as i128).clamp(i64::MIN as i128, i64::MAX as i128) as i64
}

fn cell_from_value(ty: AmoType, v: Value<'_>) -> Cell {
    match (ty, v) {
        (AmoType::String, Value::Text(s)) => Cell::Text(s.to_string()),
        (AmoType::Int64, Value::Int(i)) => Cell::Int(i),
        (AmoType::Int64, Value::Real(f)) => Cell::Real(f),
        (AmoType::Double, Value::Real(f)) => Cell::Real(f),
        (AmoType::Double, Value::Int(i)) => Cell::Real(i as f64),
        (AmoType::Decimal, Value::Int(i)) => Cell::Decimal(i),
        (AmoType::Decimal, Value::Real(f)) => Cell::Decimal((f * 10_000.0).round() as i64),
        (AmoType::DateTime, Value::Real(f)) => Cell::TimestampMs(ole_days_to_unix_ms(f)),
        (AmoType::DateTime, Value::Int(i)) => Cell::TimestampMs(ticks_to_unix_ms(i)),
        (AmoType::Bool, Value::Int(i)) => Cell::Bool(i != 0),
        (AmoType::Bool, Value::Real(f)) => Cell::Bool(f != 0.0),
        // 其他类型或类型对不上时, 退化成和 CSV 一样的文本, 不丢数据
        (ty, v) => Cell::Text(render_value(ty, v)),
    }
}

pub(crate) struct ColumnStream<'a> {
    pub(crate) col: &'a ColumnInfo,
    dict: Option<Dictionary>,
    parts: Vec<PartCursor<'a>>,
    cur_part: usize,
}

impl<'a> ColumnStream<'a> {
    pub(crate) fn build(abf: &Abf, data: &'a [u8], col: &'a ColumnInfo) -> Result<Self> {
        let dict = match col.dictionary.as_deref() {
            Some(name) => {
                let entry = abf
                    .find(name)
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::Format(format!("ABF 里找不到字典 {name}")))?;
                // 带上列名: 一张表几十列, 报错只说"字典"没法定位是哪一列
                Some(
                    Dictionary::parse(abf.read(data, entry)?)
                        .map_err(|e| Error::Format(format!("列 {} 的字典: {e}", col.name)))?,
                )
            }
            None => None,
        };

        if col.data_files.is_empty() || col.meta_files.is_empty() {
            return Err(Error::Format(format!(
                "列 {} 没有 .idf/.idfmeta(可能是计算列或空列)",
                col.name
            )));
        }

        let mut parts = Vec::new();
        for (idf_name, meta_name) in col.data_files.iter().zip(col.meta_files.iter()) {
            let idf_entry = abf
                .find(idf_name)
                .into_iter()
                .next()
                .ok_or_else(|| Error::Format(format!("ABF 里找不到 {idf_name}")))?;
            let meta_entry = abf
                .find(meta_name)
                .into_iter()
                .next()
                .ok_or_else(|| Error::Format(format!("ABF 里找不到 {meta_name}")))?;

            let idf = abf.read(data, idf_entry)?;
            let metas = parse_idfmeta(abf.read(data, meta_entry)?)?;
            parts.push(PartCursor {
                idf,
                pos: 0,
                metas,
                seg: 0,
            });
        }

        Ok(Self {
            col,
            dict,
            parts,
            cur_part: 0,
        })
    }

    pub(crate) fn segment_count(&self) -> usize {
        self.parts.iter().map(|p| p.metas.len()).sum()
    }

    /// Parquet 用的带类型版本: 与 [`Self::next_segment`] 走同一套游标/解码,
    /// 只是把值保留成类型而不是先转成文本.
    pub(crate) fn next_segment_cells(&mut self) -> Result<Option<Vec<Cell>>> {
        loop {
            if self.cur_part >= self.parts.len() {
                return Ok(None);
            }
            if self.parts[self.cur_part].seg >= self.parts[self.cur_part].metas.len() {
                self.cur_part += 1;
                continue;
            }

            let part = &mut self.parts[self.cur_part];
            let meta = part.metas[part.seg].clone();
            part.seg += 1;

            let Some(seg) = next_idf_segment(part.idf, &mut part.pos)? else {
                return Ok(None);
            };

            let ids = decode_segment_ids(&seg, &meta);
            let mut out = Vec::with_capacity(ids.len());

            match &self.dict {
                Some(dict) => {
                    for id in ids {
                        out.push(match dict.lookup(id) {
                            Some(v) => cell_from_value(self.col.ty, v),
                            None => Cell::Null,
                        });
                    }
                }
                None => {
                    for id in ids {
                        if id == XM_DATA_ID_NULL {
                            out.push(Cell::Null);
                        } else {
                            out.push(match value_of(id, self.col.base_id, self.col.magnitude) {
                                Some(raw) => cell_from_value(self.col.ty, Value::Real(raw)),
                                None => Cell::Null,
                            });
                        }
                    }
                }
            }

            return Ok(Some(out));
        }
    }

    /// 解下一段;走到末尾返回 None.
    fn next_segment(&mut self) -> Result<Option<Vec<Option<String>>>> {
        loop {
            if self.cur_part >= self.parts.len() {
                return Ok(None);
            }
            if self.parts[self.cur_part].seg >= self.parts[self.cur_part].metas.len() {
                self.cur_part += 1;
                continue;
            }

            let part = &mut self.parts[self.cur_part];
            let meta = part.metas[part.seg].clone();
            part.seg += 1;

            let Some(seg) = next_idf_segment(part.idf, &mut part.pos)? else {
                return Ok(None);
            };

            let ids = decode_segment_ids(&seg, &meta);
            let mut out = Vec::with_capacity(ids.len());

            match &self.dict {
                Some(dict) => {
                    for id in ids {
                        out.push(dict.lookup(id).map(|v| render_value(self.col.ty, v)));
                    }
                }
                None => {
                    for id in ids {
                        if id == XM_DATA_ID_NULL {
                            out.push(None);
                        } else {
                            out.push(
                                value_of(id, self.col.base_id, self.col.magnitude)
                                    .map(|raw| render_value(self.col.ty, Value::Real(raw))),
                            );
                        }
                    }
                }
            }

            return Ok(Some(out));
        }
    }
}

/// 预览结果: 第一段里前 `limit` 行, 文本规则与导出完全一致.
#[derive(Debug, Clone)]
pub struct PreviewData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub total_rows: u64,
}

/// 预览一张表的前 `limit` 行(只解第一段, 不写盘).
///
/// 取值走和导出相同的 [`ColumnStream::next_segment`] / [`render_value`], 保证
/// "预览看到的 = 导出得到的". 取消标志在逐列建流时检查.
pub fn preview_table(
    abf: &Abf,
    data: &[u8],
    table: &TableInfo,
    columns: &[String],
    limit: usize,
    cancel: Option<&AtomicBool>,
    mut progress: impl FnMut(ExportProgress),
) -> Result<PreviewData> {
    let mut wanted: Vec<&ColumnInfo> = Vec::new();
    for col in &table.columns {
        if columns.iter().any(|n| n == &col.name) {
            wanted.push(col);
        }
    }
    if wanted.is_empty() {
        return Err(Error::Format("没有可预览的列".into()));
    }
    let names: Vec<String> = wanted.iter().map(|c| c.name.clone()).collect();
    if table.rows == 0 {
        return Ok(PreviewData {
            columns: names,
            rows: Vec::new(),
            total_rows: 0,
        });
    }

    let mut streams: Vec<ColumnStream> = Vec::with_capacity(wanted.len());
    for (ix, col) in wanted.iter().enumerate() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok(PreviewData {
                columns: names,
                rows: Vec::new(),
                total_rows: table.rows,
            });
        }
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

    let limit = limit.max(1);
    let mut rows: Vec<Vec<Option<String>>> = Vec::with_capacity(limit.min(1024));
    'outer: for _ in 0..seg_count {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let mut segment: Vec<Vec<Option<String>>> = Vec::with_capacity(streams.len());
        for st in &mut streams {
            match st.next_segment()? {
                Some(v) => segment.push(v),
                None => break 'outer,
            }
        }
        let seg_rows = segment[0].len();
        for v in &segment[1..] {
            if v.len() != seg_rows {
                return Err(Error::Format(format!(
                    "预览段行数不一致: {seg_rows} 行 vs {} 行",
                    v.len()
                )));
            }
        }
        for r in 0..seg_rows {
            if rows.len() >= limit {
                break 'outer;
            }
            let mut row = Vec::with_capacity(segment.len());
            for col_values in &segment {
                row.push(col_values[r].clone());
            }
            rows.push(row);
        }
    }

    Ok(PreviewData {
        columns: names,
        rows,
        total_rows: table.rows,
    })
}

/// 把一张表流式写成 CSV.
///
/// `progress` 在建流阶段每列调用一次、写行阶段每个段边界调用一次.
pub fn export_table<W: Write>(
    abf: &Abf,
    data: &[u8],
    table: &TableInfo,
    opts: &ExportOptions,
    out: W,
    mut progress: impl FnMut(ExportProgress),
) -> Result<ExportStats> {
    let build_started = Instant::now();

    // 1) 选列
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

    // 2) 建流(读字典可能很慢, 所以逐列检查取消, 别让用户等到全部解完)
    let mut streams: Vec<ColumnStream> = Vec::with_capacity(wanted.len());
    for (ix, col) in wanted.iter().enumerate() {
        if let Some(flag) = &opts.cancel {
            if flag.load(Ordering::Relaxed) {
                return Ok(ExportStats {
                    rows: 0,
                    segments: 0,
                    cancelled: true,
                    build_elapsed: build_started.elapsed(),
                    elapsed: Duration::ZERO,
                });
            }
        }
        progress(ExportProgress::Preparing {
            column: ix + 1,
            columns: wanted.len(),
            name: col.name.clone(),
        });
        streams.push(ColumnStream::build(abf, data, col)?);
    }

    // 3) 段数必须一致, 否则行会错位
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
    let build_elapsed = build_started.elapsed();
    let started = Instant::now();

    // 4) 写
    let mut sink = CsvSink::new(out, opts.csv.clone());
    let names: Vec<&str> = wanted.iter().map(|c| c.name.as_str()).collect();
    sink.write_header(&names)?;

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

        let mut segment: Vec<Vec<Option<String>>> = Vec::with_capacity(streams.len());
        for st in &mut streams {
            match st.next_segment()? {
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

        // 一段有一百万行, 老机器写一段要好几秒; 只在段边界报进度会让界面看起来卡死.
        // 按行数节流: 每 32768 行补报一次(大机器约 20ms, 老机器约 0.2s 一次).
        const PROGRESS_ROW_STEP: u64 = 32_768;
        let mut next_emit: u64 = PROGRESS_ROW_STEP;

        for r in 0..seg_rows {
            if rows >= limit {
                break 'outer;
            }
            let mut row: Vec<Option<&str>> = Vec::with_capacity(segment.len());
            for col_values in &segment {
                row.push(col_values[r].as_deref());
            }
            sink.write_row(&row)?;
            rows += 1;
            if rows >= next_emit {
                next_emit = rows + PROGRESS_ROW_STEP;
                progress(ExportProgress::Writing {
                    rows,
                    segment: s,
                    segments: seg_count,
                });
            }
        }

        progress(ExportProgress::Writing {
            rows,
            segment: s + 1,
            segments: seg_count,
        });
    }

    sink.flush()?;

    Ok(ExportStats {
        rows,
        segments: seg_count,
        cancelled,
        build_elapsed,
        elapsed: started.elapsed(),
    })
}