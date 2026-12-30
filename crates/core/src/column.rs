//! 列数据解码(S4): `.idfmeta` 段表 + `.idf` 的 RLE/位打包 + 值编码.
//!
//! `.idfmeta`(每个分区一个, Kaitai 结构, 见参考实现 `IdfmetaParser`): 
//!
//! ```text
//! "<1:CP\0" u8 n
//!   n × CS: "<1:CS\0" u8 records, u8 base_id,
//!            [非子段] u32 compression_class, u32 sub_compression_class,
//!                    [若 compression_class == 703066] u64×3 + u8,
//!                    u32 first_run_value,
//!                    SS("<1:SS\0" u64 distinct, u32 min_data_id, u32 max_data_id,
//!                       u32 orig_min, i64 rle_sort_order, u64 row_count,
//!                       u8 has_nulls, u64 rle_runs, u64 others_rle_runs "SS:1>\0"),
//!            u8 has_subsegment [递归 CS],
//!            "CS:1>\0"
//! "CP:1>\0"
//! [可选] SDOs: "<1:SDOs\0" n × CSDOs("<1:CSDOs\0" i64 size, i64 offset …) "SDOs:1>\0"
//! ```
//!
//! `.idf`(顺序排列的段): 
//!
//! ```text
//! u64 primary_count
//! primary_count × { u32 data_value, u32 repeat_value }
//! u64 sub_count
//! sub_count × u64(位打包的 64 位字)
//! ```
//!
//! 解码规则(RLE + 位打包混合): 
//! - `data_value + 已消费的位打包个数 == 0xFFFFFFFF` 时, 这一段取位打包流;
//! - 否则把 `data_value` 重复 `repeat_value` 次(重复次数按段声明的 records 截断).
//!
//! 值编码列(没有 `.dictionary` 的数值列)用 `value = (id + BaseId) / Magnitude`, 
//! `id == 2` 是 NULL 哨兵.

use crate::abf::Abf;
use crate::dictionary::{Dictionary, Value};
use crate::format::render_value;
use crate::metadata::ColumnInfo;
use crate::{Error, Result};

/// VertiPaq 里 NULL 的数据 ID 哨兵.
pub const XM_DATA_ID_NULL: i64 = 2;

/// 位打包用的结束哨兵.
const BITPACK_SENTINEL: u64 = 0xFFFF_FFFF;

#[derive(Debug, Clone, Default)]
pub struct SegmentMeta {
    /// 该段的行数(`CS.records`, u64)
    pub records: u64,
    pub base_id: u64,
    pub compression_class: u32,
    pub sub_compression_class: u32,
    pub bit_width: u32,
    pub min_data_id: u32,
    pub row_count: u64,
    pub has_nulls: bool,
    pub has_subsegment: bool,
    pub data_offset: i64,
    pub data_size: i64,
}

#[derive(Debug, Clone, Default)]
pub struct IdfSegment {
    /// (data_value, repeat_value)
    pub entries: Vec<(u32, u32)>,
    /// 位打包字
    pub words: Vec<u64>,
}

// ---------------------------------------------------------------------------
// .idfmeta
// ---------------------------------------------------------------------------

pub fn parse_idfmeta(bytes: &[u8]) -> Result<Vec<SegmentMeta>> {
    let mut cur = Cur::new(bytes);
    cur.expect(b"<1:CP\0")?;
    // 注意: Kaitai 的 u8 是 8 字节, 不是 1 字节
    let n = cur.u64()? as usize;

    let mut segments = Vec::with_capacity(n);
    for _ in 0..n {
        segments.push(parse_cs(&mut cur, false)?);
    }
    cur.expect(b"CP:1>\0")?;

    // 可选的 SDOs: 给出每段在 .idf 里的偏移与长度
    if cur.remaining() >= 8 {
        cur.expect(b"<1:SDOs\0")?;
        for seg in segments.iter_mut() {
            cur.expect(b"<1:CSDOs\0")?;
            let size = cur.i64()?;
            let offset = cur.i64()?;
            seg.data_size = size;
            seg.data_offset = offset;
            if seg.has_subsegment {
                skip_csdos_nested(&mut cur)?;
            }
            cur.expect(b"CSDOs:1>\0")?;
        }
        cur.expect(b"SDOs:1>\0")?;
    }

    Ok(segments)
}

/// 只解析第一段的段元数据; 预览不必遍历整份段表.
pub fn parse_idfmeta_first(bytes: &[u8]) -> Result<Option<SegmentMeta>> {
    let mut cur = Cur::new(bytes);
    cur.expect(b"<1:CP\0")?;
    let n = cur.u64()? as usize;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(parse_cs(&mut cur, false)?))
}

fn skip_csdos_nested(cur: &mut Cur) -> Result<()> {
    cur.expect(b"<1:CSDOs\0")?;
    let _size = cur.i64()?;
    let _offset = cur.i64()?;
    cur.expect(b"CSDOs:1>\0")?;
    Ok(())
}

fn parse_cs(cur: &mut Cur, is_subsegment: bool) -> Result<SegmentMeta> {
    cur.expect(b"<1:CS\0")?;
    let mut meta = SegmentMeta {
        records: cur.u64()?,
        base_id: cur.u64()?,
        ..Default::default()
    };

    if !is_subsegment {
        meta.compression_class = cur.u32()?;
        meta.sub_compression_class = cur.u32()?;

        // HybridRLE 才有这 25 字节的 facet 数据
        if meta.compression_class == 703066 {
            let _bookmark_bits = cur.u64()?;
            let _alloc = cur.u64()?;
            let _used = cur.u64()?;
            let _needs_resizing = cur.u8()?;
        }

        let _first_run_value = cur.u32()?;

        cur.expect(b"<1:SS\0")?;
        let _distinct_states = cur.u64()?;
        meta.min_data_id = cur.u32()?;
        let _max_data_id = cur.u32()?;
        let _orig_min = cur.u32()?;
        let _rle_sort_order = cur.i64()?;
        meta.row_count = cur.u64()?;
        meta.has_nulls = cur.u8()? != 0;
        let _rle_runs = cur.u64()?;
        let _others_rle_runs = cur.u64()?;
        cur.expect(b"SS:1>\0")?;
    }

    meta.has_subsegment = cur.u8()? != 0;
    if meta.has_subsegment {
        let _sub = parse_cs(cur, true)?;
    }

    cur.expect(b"CS:1>\0")?;

    meta.bit_width = bit_width(meta.compression_class, meta.sub_compression_class);
    Ok(meta)
}

/// 压缩类 ID → 位宽(703030 是基准).
fn bit_width(compression_class: u32, sub_compression_class: u32) -> u32 {
    fn one(c: u32) -> u32 {
        if (703031..=703040).contains(&c) {
            c - 703030
        } else {
            match c {
                703042 => 12,
                703046 => 16,
                703051 => 21,
                703062 => 32,
                _ => 0,
            }
        }
    }

    if compression_class == 703066 {
        one(sub_compression_class)
    } else {
        one(compression_class)
    }
}

// ---------------------------------------------------------------------------
// .idf
// ---------------------------------------------------------------------------

pub fn parse_idf(bytes: &[u8]) -> Result<Vec<IdfSegment>> {
    let mut cur = Cur::new(bytes);
    let mut segments = Vec::new();

    while cur.remaining() > 0 {
        let primary = cur.u64()?;
        if primary > 10_000_000 {
            return Err(Error::Format(format!(
                "idf 段条目数异常: {primary}, 可能不是 .idf"
            )));
        }
        let mut entries = Vec::with_capacity(primary as usize);
        for _ in 0..primary {
            let data_value = cur.u32()?;
            let repeat_value = cur.u32()?;
            entries.push((data_value, repeat_value));
        }

        let sub = cur.u64()?;
        let mut words = Vec::with_capacity(sub as usize);
        for _ in 0..sub {
            words.push(cur.u64()?);
        }

        segments.push(IdfSegment { entries, words });
    }

    Ok(segments)
}

/// 把一段 RLE + 位打包混合解码成数据 ID.
pub fn decode_segment_ids(seg: &IdfSegment, meta: &SegmentMeta) -> Vec<i64> {
    // 有 NULL 的段以 NULL 哨兵为基准, 其余以本段最小 ID 为基准
    let base = if meta.has_nulls {
        XM_DATA_ID_NULL
    } else {
        meta.min_data_id as i64
    };

    let bitpacked = unpack(&seg.words, meta.bit_width, base);

    let cap = meta.records as u64;
    let mut out: Vec<i64> = Vec::with_capacity(cap as usize);
    let mut bp_offset: u64 = 0;

    for &(data_value, repeat_value) in &seg.entries {
        if cap != 0 && out.len() as u64 >= cap {
            break;
        }
        let mut count = repeat_value as u64;
        if cap != 0 {
            count = count.min(cap - out.len() as u64);
        }
        if count == 0 {
            continue;
        }

        if data_value as u64 + bp_offset == BITPACK_SENTINEL {
            // 位打包流可能比声明的行数短, 甚至已经走过头: 起点要夹在流长度内,
            // 否则 `bitpacked[start..]` 会越界 panic(整条导出线程会被这个 panic 带走)
            let start = (bp_offset as usize).min(bitpacked.len());
            let avail = bitpacked.len() - start;
            let take = (count as usize).min(avail);
            out.extend_from_slice(&bitpacked[start..start + take]);
            // 位打包流不够时用最后一个值补齐, 避免长度错位
            if (take as u64) < count {
                let fill = bitpacked.last().copied().unwrap_or(base);
                out.extend(std::iter::repeat(fill).take(count as usize - take));
            }
            bp_offset += count;
        } else {
            out.extend(std::iter::repeat(data_value as i64).take(count as usize));
        }
    }

    out
}

/// 只解一段的前 `limit` 个数据 ID(预览用), 规则与 [`decode_segment_ids`] 一致.
pub fn decode_segment_ids_prefix(seg: &IdfSegment, meta: &SegmentMeta, limit: usize) -> Vec<i64> {
    let base = if meta.has_nulls {
        XM_DATA_ID_NULL
    } else {
        meta.min_data_id as i64
    };
    let cap = (meta.records as usize).min(limit);
    if cap == 0 {
        return Vec::new();
    }
    let packed_len = packed_len(&seg.words, meta.bit_width);
    let mut out: Vec<i64> = Vec::with_capacity(cap);
    let mut bp_offset: u64 = 0;

    for &(data_value, repeat_value) in &seg.entries {
        if out.len() >= cap {
            break;
        }
        let remaining = (cap - out.len()) as u64;
        let count = (repeat_value as u64).min(remaining);
        if count == 0 {
            continue;
        }

        if data_value as u64 + bp_offset == BITPACK_SENTINEL {
            let start = (bp_offset as usize).min(packed_len);
            let avail = packed_len - start;
            let take = (count as usize).min(avail);
            for i in 0..take {
                out.push(packed_at(&seg.words, meta.bit_width, base, start + i));
            }
            if take < count as usize {
                let fill = if packed_len > 0 {
                    packed_at(&seg.words, meta.bit_width, base, packed_len - 1)
                } else {
                    base
                };
                out.extend(std::iter::repeat(fill).take(count as usize - take));
            }
            bp_offset += count;
        } else {
            out.extend(std::iter::repeat(data_value as i64).take(count as usize));
        }
    }

    out
}

fn packed_len(words: &[u64], bit_width: u32) -> usize {
    if bit_width == 0 || words.is_empty() {
        return 0;
    }
    if words.len() == 1 && words[0] == 0 {
        return 1;
    }
    let per_word = (64 / bit_width as usize).max(1);
    words.len() * per_word
}

fn packed_at(words: &[u64], bit_width: u32, base: i64, index: usize) -> i64 {
    if bit_width == 0 || words.is_empty() {
        return base;
    }
    if words.len() == 1 && words[0] == 0 {
        return base;
    }
    let per_word = (64 / bit_width as usize).max(1);
    let word_ix = index / per_word;
    let within = index % per_word;
    let Some(&word) = words.get(word_ix) else {
        return base;
    };
    let mask = if bit_width >= 64 {
        u64::MAX
    } else {
        (1u64 << bit_width) - 1
    };
    let v = (word >> (within * bit_width as usize)) & mask;
    v as i64 + base
}

fn unpack(words: &[u64], bit_width: u32, base: i64) -> Vec<i64> {
    if bit_width == 0 || words.is_empty() {
        return Vec::new();
    }

    // 退化编码: 单个全零字表示整段都等于基准值
    if words.len() == 1 && words[0] == 0 {
        return vec![base];
    }

    let per_word = 64 / bit_width as usize;
    let mask: u64 = if bit_width >= 64 {
        u64::MAX
    } else {
        (1u64 << bit_width) - 1
    };

    let mut out = Vec::with_capacity(words.len() * per_word);
    for &word in words {
        for i in 0..per_word {
            let v = (word >> (i * bit_width as usize)) & mask;
            out.push(v as i64 + base);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 值编码列
// ---------------------------------------------------------------------------

/// 从 `.idf` 的当前位置读一个段, 并把游标推进到下一段起点.
///
/// `.idf` 是段顺序排列的, 所以流式导出用游标按需取段即可, 
/// 不需要把整个文件(大模型几百 MB)切成结构体常驻内存.
/// 实测 SDOs 里的 `segment_data_size` 可能是 0, 不能依赖它切分.
pub fn next_idf_segment(bytes: &[u8], pos: &mut usize) -> Result<Option<IdfSegment>> {
    if *pos >= bytes.len() {
        return Ok(None);
    }

    let mut cur = Cur::at(bytes, *pos);
    let primary = cur.u64()?;
    if primary > 10_000_000 {
        return Err(Error::Format(format!("idf 段条目数异常: {primary}")));
    }

    let mut entries = Vec::with_capacity(primary as usize);
    for _ in 0..primary {
        let data_value = cur.u32()?;
        let repeat_value = cur.u32()?;
        entries.push((data_value, repeat_value));
    }

    let sub = cur.u64()?;
    if sub > 100_000_000 {
        return Err(Error::Format(format!("idf 位打包字数异常: {sub}")));
    }
    let mut words = Vec::with_capacity(sub as usize);
    for _ in 0..sub {
        words.push(cur.u64()?);
    }

    *pos = cur.position();
    Ok(Some(IdfSegment { entries, words }))
}

/// 值编码列的一个数据 ID 转文本;NULL 返回 None.
pub fn value_text(id: i64, base_id: i64, magnitude: f64) -> Option<String> {
    value_of(id, base_id, magnitude).map(format_number)
}

/// 解一列的所有数据 ID(多个分区按存储序拼接).
fn decode_column_ids(abf: &Abf, data: &[u8], col: &ColumnInfo) -> Result<Vec<i64>> {
    if col.data_files.is_empty() || col.meta_files.is_empty() {
        return Err(Error::Format(format!("列 {} 没有 .idf/.idfmeta", col.name)));
    }

    let mut ids = Vec::new();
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

        let segments = parse_idf(abf.read(data, idf_entry)?)?;
        let metas = parse_idfmeta(abf.read(data, meta_entry)?)?;

        if segments.len() != metas.len() {
            return Err(Error::Format(format!(
                "{} 与 {} 段数不一致: {} vs {}",
                idf_name,
                meta_name,
                segments.len(),
                metas.len()
            )));
        }

        for (seg, meta) in segments.iter().zip(metas.iter()) {
            ids.extend(decode_segment_ids(seg, meta));
        }
    }

    Ok(ids)
}

/// 解一列, 统一输出为文本(CSV 的最终形态).
///
/// 有字典的列按字典取值(字符串字典 / 数值字典), 否则走值编码
/// `(id + BaseId) / Magnitude`.最终按列类型渲染(S6).
pub fn decode_column_text(
    abf: &Abf,
    data: &[u8],
    col: &ColumnInfo,
) -> Result<Vec<Option<String>>> {
    if let Some(dict_name) = col.dictionary.as_deref() {
        let entry = abf
            .find(dict_name)
            .into_iter()
            .next()
            .ok_or_else(|| Error::Format(format!("ABF 里找不到 {dict_name}")))?;
        let dict = Dictionary::parse(abf.read(data, entry)?)
            .map_err(|e| Error::Format(format!("列 {} 的字典: {e}", col.name)))?;

        let ids = decode_column_ids(abf, data, col)?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            // 字典缺失的 ID(含 NULL 哨兵 2)都落成空值
            out.push(dict.lookup(id).map(|v| render_value(col.ty, v)));
        }
        return Ok(out);
    }

    let ids = decode_column_ids(abf, data, col)?;
    Ok(ids
        .into_iter()
        .map(|id| {
            value_of(id, col.base_id, col.magnitude)
                .map(|raw| render_value(col.ty, Value::Real(raw)))
        })
        .collect())
}

/// 数值转文本: 最短往返, 不补尾零, 不用千分位.
fn format_number(v: f64) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// 解一列值编码(无字典)的数值, 返回文本前的 f64 值;NULL 为 None.
pub fn decode_value_column(
    abf: &Abf,
    data: &[u8],
    col: &ColumnInfo,
) -> Result<Vec<Option<f64>>> {
    if col.dictionary.is_some() {
        return Err(Error::Unsupported(format!(
            "列 {} 有字典, S4 只做了值编码列(放 S5)",
            col.name
        )));
    }
    if col.data_files.is_empty() || col.meta_files.is_empty() {
        return Err(Error::Format(format!("列 {} 没有 .idf/.idfmeta", col.name)));
    }

    let ids = decode_column_ids(abf, data, col)?;
    Ok(ids
        .into_iter()
        .map(|id| value_of(id, col.base_id, col.magnitude))
        .collect())
}

/// 值编码列: 数据 ID → 原始数值(已按 `Magnitude` 缩放);NULL 为 None.
pub fn value_of(id: i64, base_id: i64, magnitude: f64) -> Option<f64> {
    if id == XM_DATA_ID_NULL {
        return None;
    }
    let raw = (id + base_id) as f64;
    Some(if magnitude != 0.0 {
        raw / magnitude
    } else {
        raw
    })
}

/// 诊断用: 把第一段 idfmeta 与 idf 的解析结果打出来.
pub fn inspect_column(abf: &Abf, data: &[u8], col: &ColumnInfo) -> Result<String> {
    let mut s = String::new();
    let idf_name = col
        .data_files
        .first()
        .ok_or_else(|| Error::Format("没有 .idf".into()))?;
    let meta_name = col
        .meta_files
        .first()
        .ok_or_else(|| Error::Format("没有 .idfmeta".into()))?;

    s.push_str(&format!("idf   {idf_name}\nmeta  {meta_name}\n"));

    let idf_entry = abf
        .find(idf_name)
        .into_iter()
        .next()
        .ok_or_else(|| Error::Format(format!("找不到 {idf_name}")))?;
    let meta_entry = abf
        .find(meta_name)
        .into_iter()
        .next()
        .ok_or_else(|| Error::Format(format!("找不到 {meta_name}")))?;

    let idf_bytes = abf.read(data, idf_entry)?;
    let meta_bytes = abf.read(data, meta_entry)?;
    s.push_str(&format!(
        "字节  idf={} meta={}\n",
        idf_bytes.len(),
        meta_bytes.len()
    ));

    let metas = parse_idfmeta(meta_bytes)?;
    let segments = parse_idf(idf_bytes)?;
    s.push_str(&format!(
        "段数  meta={} idf={}\n",
        metas.len(),
        segments.len()
    ));

    for (i, (m, seg)) in metas.iter().zip(segments.iter()).enumerate().take(3) {
        s.push_str(&format!(
            "  #{i} records={} base_id={} cc={} scc={} bit_width={} min_id={} nulls={} sub={} dos=({}, {})\n",
            m.records,
            m.base_id,
            m.compression_class,
            m.sub_compression_class,
            m.bit_width,
            m.min_data_id,
            m.has_nulls,
            m.has_subsegment,
            m.data_offset,
            m.data_size
        ));
        s.push_str(&format!(
            "       entries={} words={} 前 3 条={:?}\n",
            seg.entries.len(),
            seg.words.len(),
            &seg.entries.iter().take(3).collect::<Vec<_>>()
        ));
        s.push_str(&format!(
            "       words 前 2 个={:?}\n",
            &seg.words.iter().take(2).collect::<Vec<_>>()
        ));
        let ids = decode_segment_ids(seg, m);
        let tail_start = 66.min(ids.len());
        s.push_str(&format!(
            "       解码 {} 个 id, 前 3 个={:?}, 第 66..72 个={:?}\n",
            ids.len(),
            &ids.iter().take(3).collect::<Vec<_>>(),
            &ids[tail_start..(tail_start + 6).min(ids.len())]
        ));
    }

    Ok(s)
}

// ---------------------------------------------------------------------------
// 游标
// ---------------------------------------------------------------------------

struct Cur<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn at(buf: &'a [u8], pos: usize) -> Self {
        Self { buf, pos }
    }

    fn position(&self) -> usize {
        self.pos
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::Format("偏移溢出".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| Error::Format(format!("读取越界: 需要 {n} 字节, 剩 {}", self.remaining())))?;
        self.pos = end;
        Ok(slice)
    }

    fn expect(&mut self, tag: &[u8]) -> Result<()> {
        let got = self.take(tag.len())?;
        if got != tag {
            return Err(Error::Format(format!(
                "标记不匹配: 期望 {:?}, 实际 {:?}",
                String::from_utf8_lossy(tag),
                String::from_utf8_lossy(got)
            )));
        }
        Ok(())
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Result<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitpacked_pointer_past_the_end_does_not_panic() {
        // 位打包流是空的, 却有两条指向它的记录: 第二条的起点(5)已经越过流尾(0).
        // 以前这里 `bitpacked[start..]` 会 panic, 整条导出线程就此消失.
        // 哨兵条目的 data_value 是"哨兵值 - 当时的偏移", 所以第二条写 0xFFFFFFFA.
        let seg = IdfSegment {
            entries: vec![(0xFFFF_FFFF, 5), (0xFFFF_FFFA, 5)],
            words: Vec::new(),
        };
        let meta = SegmentMeta {
            records: 10,
            bit_width: 0,
            min_data_id: 5,
            ..Default::default()
        };

        let ids = decode_segment_ids(&seg, &meta);
        assert_eq!(ids.len(), 10, "补齐后长度要等于声明的行数");
        assert!(ids.iter().all(|&v| v == 5), "缺数据时用基准值补齐");
    }

    #[test]
    fn prefix_decode_matches_full() {
        let word = (0..8u64).fold(0u64, |w, i| w | (i << (i * 8)));
        let seg = IdfSegment {
            entries: vec![(0xFFFF_FFFF, 4), (7, 6)],
            words: vec![word],
        };
        let meta = SegmentMeta {
            records: 10,
            bit_width: 8,
            min_data_id: 3,
            ..Default::default()
        };
        let full = decode_segment_ids(&seg, &meta);
        for limit in 0..=12 {
            let got = decode_segment_ids_prefix(&seg, &meta, limit);
            let want = &full[..limit.min(full.len())];
            assert_eq!(got, want, "limit={limit}");
        }
    }

    #[test]
    fn prefix_decode_degenerate_zero_word() {
        let seg = IdfSegment {
            entries: vec![(0xFFFF_FFFF, 5)],
            words: vec![0],
        };
        let meta = SegmentMeta {
            records: 5,
            bit_width: 8,
            min_data_id: 9,
            ..Default::default()
        };
        let full = decode_segment_ids(&seg, &meta);
        assert_eq!(decode_segment_ids_prefix(&seg, &meta, 3), full[..3]);
    }
}
