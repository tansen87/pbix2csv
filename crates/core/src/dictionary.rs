//! 字符串字典(S5): `.dictionary` 的页结构 + 规范 Huffman 解码.
//!
//! 结构(Kaitai, `ColumnDataDictionary`): 
//!
//! ```text
//! s32 dictionary_type        // 0=long, 1=real, 2=string
//! 6 × s32 hash_info
//! [string] PageLayout: i64 store_string_count, s8 compressed, i64 longest, i64 page_count
//!          page_count × Page:
//!              u64 page_mask, u8 contains_nulls, u64 start_index, u64 string_count,
//!              u8 compressed, "\\xDD\\xCC\\xBB\\xAA",
//!              [compressed]   u32 total_bits, u32 charset_type_id, u64 buf_len,
//!                             [u8 charset_used if type_id==703121],
//!                             u32 decode_bits, u8 encode_array[128], u64 buf_size, bytes
//!              [uncompressed] u64 remaining, u64 used_chars, u64 alloc_size,
//!                             UTF-16LE(used_chars*2), padding
//!              "\\xCD\\xAB\\xCD\\xAB"
//!          DictionaryRecordHandlesVector: u64 n, u32 elem_size(=8), n × (u32 bit_offset, u32 page_id)
//! ```
//!
//! 数据 ID 从 3 开始(2 是 NULL 哨兵).页按顺序解码, 页内按 handle 的位偏移切分.

use std::collections::HashMap;

use pbix2csv_xmhuffman::Charset;

use crate::{Error, Result};

/// VertiPaq 的第一个真实数据 ID.
pub const XM_FIRST_DATA_ID: i64 = 3;

const CHARSET_BASED: u32 = 0x000a_ba91; // 单字节字符集 Huffman
const CHARSET_GENERAL: u32 = 0x000a_ba92; // 通用 Huffman, 字节序列为 UTF-16LE

/// 解码好的字符串字典, `values[0]` 对应数据 ID 3.
pub struct StringDictionary {
    pub values: Vec<String>,
}

impl StringDictionary {
    pub fn get(&self, id: i64) -> Option<&str> {
        if id < XM_FIRST_DATA_ID {
            return None;
        }
        self.values.get((id - XM_FIRST_DATA_ID) as usize).map(|s| s.as_str())
    }
}

/// 字典里的一个标量值.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Value<'a> {
    Int(i64),
    Real(f64),
    Text(&'a str),
}

/// `.dictionary` 的统一形态.
///
/// 不只有字符串列有字典: 数值列(Double / Decimal / DateTime)也会走字典, 
/// 此时 `.idf` 里存的是"第几个值", 字典里才是真正的数.
pub enum Dictionary {
    Text(StringDictionary),
    Int(Vec<i64>),
    Real(Vec<f64>),
}

impl Dictionary {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let ty = bytes
            .get(..4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| Error::Format("字典文件太短".into()))?;

        match ty {
            2 => Ok(Dictionary::Text(parse_string_dictionary(bytes)?)),
            0 | 1 => parse_numeric_dictionary(bytes, ty),
            other => Err(Error::Unsupported(format!("未知字典类型 {other}"))),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Dictionary::Text(d) => d.values.len(),
            Dictionary::Int(v) => v.len(),
            Dictionary::Real(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 数据 ID → 值;ID 小于 3(含 NULL 哨兵)或越界都返回 None.
    pub fn lookup(&self, id: i64) -> Option<Value<'_>> {
        if id < XM_FIRST_DATA_ID {
            return None;
        }
        let i = (id - XM_FIRST_DATA_ID) as usize;
        match self {
            Dictionary::Text(d) => d.values.get(i).map(|s| Value::Text(s.as_str())),
            Dictionary::Int(v) => v.get(i).copied().map(Value::Int),
            Dictionary::Real(v) => v.get(i).copied().map(Value::Real),
        }
    }
}

/// 数值字典: `s32 type` + 6 个保留字段, 之后是条目数和元素宽.
///
/// 实测(`s6_types.pbix`, PBI Desktop 导出的)是 40 字节头:
/// ```text
/// 0   s32 type          0=long(i64) 1=real(f64)
/// 4   6 × s32           保留 / 未解
/// 28  i32 count
/// 32  i32 (未解, 这类文件里恒 0)
/// 36  i32 elem_size     8
/// 40  count 个值
/// ```
///
/// 但不是所有模型都带 32 那个空位: 少一部分文件在 28 之后直接写 elem_size, 数据从 36 开始.
/// 按 40 字节头去读这种文件, 36 处读到的其实是**第一个值的低 4 字节** —— 第一个值是 4,
/// 就会得到"元素宽度异常: 4". 元素宽本身也有 4 的可能(32 位存的 long / real).
///
/// 所以这里不硬认偏移: 把 (头长 36, 宽在 32) 和 (头长 40, 宽在 36) 两组、宽 8 / 4 都当候选,
/// 用 `头长 + count * 宽 == 文件长度` 挑能自洽的那组.
fn parse_numeric_dictionary(bytes: &[u8], ty: i32) -> Result<Dictionary> {
    if bytes.len() < 36 {
        return Err(Error::Format("数值字典太短".into()));
    }

    let count = i32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]);
    if count < 0 {
        return Err(Error::Format(format!("数值字典条目数为负: {count}")));
    }
    let count = count as usize;

    // 空字典(全空列)没有数据段, 不用去猜头长
    if count == 0 {
        return Ok(if ty == 0 {
            Dictionary::Int(Vec::new())
        } else {
            Dictionary::Real(Vec::new())
        });
    }

    let int_at = |at: usize| i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);

    // 顺序有讲究: 紧头(36)排在带空位(40)前面.
    // 紧头文件里 36 处是**数据**, 很容易读成 4 或 8, 所以 (40, 宽) 在紧头文件上也会"像个候选";
    // 反过来, 带空位的文件 32 处是 0(不是 4/8), (36, 宽) 就不会误命中.
    // 只有 1 条记录时两种读法长度也碰得上, 靠这个顺序才不会挑错.
    let mut candidates: Vec<(usize, usize)> = Vec::new();
    if bytes.len() >= 40 {
        for (header, elem_at) in [(36usize, 32usize), (40usize, 36usize)] {
            let elem = int_at(elem_at);
            if elem == 8 {
                candidates.push((header, 8));
            } else if elem == 4 {
                candidates.push((header, 4));
            }
        }
    }

    // 先要严丝合缝的; 都没有就退一步, 允许尾部有少量填充, 再不行就按"装得下"挑
    let exact = candidates.iter().copied().find(|&(header, elem)| {
        count
            .checked_mul(elem)
            .and_then(|n| n.checked_add(header))
            == Some(bytes.len())
    });
    let picked = exact
        .or_else(|| {
            candidates.iter().copied().find(|&(header, elem)| {
                count
                    .checked_mul(elem)
                    .and_then(|n| n.checked_add(header))
                    .is_some_and(|need| need <= bytes.len() && bytes.len() - need <= 16)
            })
        })
        .or_else(|| {
            candidates.iter().copied().find(|&(header, elem)| {
                count
                    .checked_mul(elem)
                    .and_then(|n| n.checked_add(header))
                    .is_some_and(|need| need <= bytes.len())
            })
        });

    let Some((header, elem)) = picked else {
        let at32 = int_at(32);
        let at36 = int_at(36);
        return Err(Error::Format(format!(
            "数值字典头认不出: 条目数 {count}, 文件 {} 字节, 32 处 {at32}, 36 处 {at36}",
            bytes.len()
        )));
    };

    let body = &bytes[header..header + count * elem];
    match (ty, elem) {
        (0, 8) => {
            let mut v = Vec::with_capacity(count);
            for chunk in body.chunks_exact(8) {
                v.push(i64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]));
            }
            Ok(Dictionary::Int(v))
        }
        (0, _) => {
            let mut v = Vec::with_capacity(count);
            for chunk in body.chunks_exact(4) {
                v.push(i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as i64);
            }
            Ok(Dictionary::Int(v))
        }
        (_, 8) => {
            let mut v = Vec::with_capacity(count);
            for chunk in body.chunks_exact(8) {
                v.push(f64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]));
            }
            Ok(Dictionary::Real(v))
        }
        (_, _) => {
            let mut v = Vec::with_capacity(count);
            for chunk in body.chunks_exact(4) {
                v.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64);
            }
            Ok(Dictionary::Real(v))
        }
    }
}

pub fn parse_string_dictionary(bytes: &[u8]) -> Result<StringDictionary> {
    let mut cur = Cur::new(bytes);

    let dictionary_type = cur.i32()?;
    if dictionary_type != 2 {
        return Err(Error::Unsupported(format!(
            "字典类型 {dictionary_type} 不是字符串字典(0=long, 1=real, 2=string)"
        )));
    }

    for _ in 0..6 {
        let _ = cur.i32()?;
    }

    let _store_string_count = cur.i64()?;
    let _compressed = cur.i8()?;
    let _longest = cur.i64()?;
    let page_count = cur.i64()?;

    if page_count < 0 || page_count > 10_000_000 {
        return Err(Error::Format(format!("字典页数异常: {page_count}")));
    }

    struct Page {
        compressed: bool,
        string_count: u64,
        // compressed
        total_bits: u64,
        charset_type_id: u32,
        charset_used: u8,
        encode_array: Vec<u8>,
        buffer: Vec<u8>,
        // uncompressed
        chars: Vec<u8>,
    }

    let mut pages = Vec::with_capacity(page_count as usize);
    for _ in 0..page_count {
        let _page_mask = cur.u64()?;
        let _contains_nulls = cur.u8()?;
        let _start_index = cur.u64()?;
        let string_count = cur.u64()?;
        let compressed = cur.u8()? != 0;
        cur.expect(&[0xDD, 0xCC, 0xBB, 0xAA])?;

        let mut page = Page {
            compressed,
            string_count,
            total_bits: 0,
            charset_type_id: 0,
            charset_used: 0,
            encode_array: Vec::new(),
            buffer: Vec::new(),
            chars: Vec::new(),
        };

        if compressed {
            page.total_bits = cur.u32()? as u64;
            page.charset_type_id = cur.u32()?;
            let buf_len = cur.u64()? as usize;
            if page.charset_type_id == CHARSET_BASED {
                page.charset_used = cur.u8()?;
            }
            let _decode_bits = cur.u32()?;
            page.encode_array = cur.take(128)?.to_vec();
            let _buffer_size = cur.u64()?;
            page.buffer = cur.take(buf_len)?.to_vec();
        } else {
            let _remaining = cur.u64()?;
            let used_chars = cur.u64()? as usize;
            let alloc_size = cur.u64()? as usize;
            page.chars = cur.take(used_chars * 2)?.to_vec();
            let pad = alloc_size.saturating_sub(used_chars * 2);
            if pad > 0 {
                let _ = cur.take(pad)?;
            }
        }

        cur.expect(&[0xCD, 0xAB, 0xCD, 0xAB])?;
        pages.push(page);
    }

    // 记录句柄: (位偏移, 页号)
    let handle_count = cur.u64()? as usize;
    let elem_size = cur.u32()?;
    if elem_size != 8 {
        return Err(Error::Format(format!(
            "记录句柄元素大小应为 8, 实际 {elem_size}"
        )));
    }
    let raw = cur.take(handle_count * 8)?;
    let mut handles: Vec<(u32, u32)> = Vec::with_capacity(handle_count);
    for chunk in raw.chunks_exact(8) {
        let offset = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let page_id = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        handles.push((offset, page_id));
    }

    // 按页解码
    let mut values: Vec<String> = Vec::new();
    for (pid, page) in pages.iter().enumerate() {
        let mut offsets: Vec<u32> = handles
            .iter()
            .filter(|(_, p)| *p as usize == pid)
            .map(|(o, _)| *o)
            .collect();

        if page.compressed {
            if offsets.is_empty() {
                continue;
            }
            offsets.sort_unstable();

            let charset = if page.charset_type_id == CHARSET_GENERAL {
                Charset::General
            } else if page.charset_type_id == CHARSET_BASED {
                if page.charset_used == 0 {
                    Charset::Latin1
                } else {
                    Charset::Single(page.charset_used)
                }
            } else {
                return Err(Error::Unsupported(format!(
                    "未知的字典字符集标识: 0x{:08x}",
                    page.charset_type_id
                )));
            };

            let decoded = pbix2csv_xmhuffman::decode_page(
                &page.buffer,
                &page.encode_array,
                &offsets,
                page.total_bits,
                charset,
            )
            .map_err(|e| Error::Format(format!("Huffman 解码失败: {e}")))?;
            values.extend(decoded);
        } else {
            // 未压缩页: UTF-16LE 字符串, NUL 分隔
            let text = decode_utf16le(&page.chars);
            let mut parts: Vec<&str> = text.split('\0').collect();
            if parts.last() == Some(&"") {
                parts.pop();
            }
            if page.string_count != 0 && parts.len() as u64 != page.string_count {
                // 以声明数量为准, 多截少补空, 避免后续数据 ID 整体错位
                parts.resize(page.string_count as usize, "");
            }
            values.extend(parts.into_iter().map(|s| s.to_string()));
        }
    }

    Ok(StringDictionary { values })
}

/// 一张字符串字典已解码的页缓存(跨多次预览复用).
#[derive(Default)]
pub struct StringPageCache {
    /// 页号 → (该页在句柄表里的起始下标, 页内字符串)
    pages: HashMap<usize, (usize, Vec<String>)>,
}

const MAX_CACHED_PAGES: usize = 128;

impl StringPageCache {
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    fn insert(&mut self, pid: usize, lo: usize, strings: Vec<String>) {
        if self.pages.len() >= MAX_CACHED_PAGES && !self.pages.contains_key(&pid) {
            if let Some(&victim) = self.pages.keys().next() {
                self.pages.remove(&victim);
            }
        }
        self.pages.insert(pid, (lo, strings));
    }
}

/// 预览缓存: 字典条目名 → 页缓存.
#[derive(Default)]
pub struct PreviewCache {
    dictionaries: HashMap<String, StringPageCache>,
}

impl PreviewCache {
    pub fn dictionary(&mut self, name: &str) -> &mut StringPageCache {
        self.dictionaries.entry(name.to_string()).or_default()
    }

    /// 取出一份字典的页缓存, 供并行预览的某一列独占使用.
    pub fn take_dictionary(&mut self, name: &str) -> StringPageCache {
        self.dictionaries.remove(name).unwrap_or_default()
    }

    /// 并行预览结束后把页缓存放回去(空缓存不占位).
    pub fn put_dictionary(&mut self, name: &str, cache: StringPageCache) {
        if !cache.is_empty() {
            self.dictionaries.insert(name.to_string(), cache);
        }
    }
}

/// 预览用的懒字符串字典: 只解析页目录和句柄表位置, 按需解码命中的页.
///
/// 与 [`parse_string_dictionary`] 的取值语义完全一致; 句柄表若不符合
/// "按页号、页内偏移有序" 的常规布局, 会自动退回全量解析保证正确.
pub struct LazyStringDictionary<'a> {
    bytes: &'a [u8],
    pages: Vec<LazyPage<'a>>,
    handles: &'a [u8],
    handle_count: usize,
    fallback: Option<StringDictionary>,
}

struct LazyPage<'a> {
    compressed: bool,
    string_count: u64,
    total_bits: u64,
    charset_type_id: u32,
    charset_used: u8,
    encode_array: &'a [u8],
    buffer: &'a [u8],
    chars: &'a [u8],
}

impl<'a> LazyStringDictionary<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self> {
        let mut cur = Cur::new(bytes);

        let dictionary_type = cur.i32()?;
        if dictionary_type != 2 {
            return Err(Error::Unsupported(format!(
                "字典类型 {dictionary_type} 不是字符串字典(0=long, 1=real, 2=string)"
            )));
        }
        for _ in 0..6 {
            let _ = cur.i32()?;
        }
        let _store_string_count = cur.i64()?;
        let _compressed = cur.i8()?;
        let _longest = cur.i64()?;
        let page_count = cur.i64()?;
        if page_count < 0 || page_count > 10_000_000 {
            return Err(Error::Format(format!("字典页数异常: {page_count}")));
        }

        let mut pages = Vec::with_capacity(page_count as usize);
        for _ in 0..page_count {
            let _page_mask = cur.u64()?;
            let _contains_nulls = cur.u8()?;
            let _start_index = cur.u64()?;
            let string_count = cur.u64()?;
            let compressed = cur.u8()? != 0;
            cur.expect(&[0xDD, 0xCC, 0xBB, 0xAA])?;

            let mut page = LazyPage {
                compressed,
                string_count,
                total_bits: 0,
                charset_type_id: 0,
                charset_used: 0,
                encode_array: &[],
                buffer: &[],
                chars: &[],
            };
            if compressed {
                page.total_bits = cur.u32()? as u64;
                page.charset_type_id = cur.u32()?;
                let buf_len = cur.u64()? as usize;
                if page.charset_type_id == CHARSET_BASED {
                    page.charset_used = cur.u8()?;
                }
                let _decode_bits = cur.u32()?;
                page.encode_array = cur.take(128)?;
                let _buffer_size = cur.u64()?;
                page.buffer = cur.take(buf_len)?;
            } else {
                let _remaining = cur.u64()?;
                let used_chars = cur.u64()? as usize;
                let alloc_size = cur.u64()? as usize;
                page.chars = cur.take(used_chars * 2)?;
                let pad = alloc_size.saturating_sub(used_chars * 2);
                if pad > 0 {
                    let _ = cur.take(pad)?;
                }
            }
            cur.expect(&[0xCD, 0xAB, 0xCD, 0xAB])?;
            pages.push(page);
        }

        let handle_count = cur.u64()? as usize;
        let elem_size = cur.u32()?;
        if elem_size != 8 {
            return Err(Error::Format(format!(
                "记录句柄元素大小应为 8, 实际 {elem_size}"
            )));
        }
        let handles = cur.take(handle_count * 8)?;

        Ok(Self {
            bytes,
            pages,
            handles,
            handle_count,
            fallback: None,
        })
    }

    fn handle_at(&self, index: usize) -> Option<(u32, u32)> {
        let chunk = self.handles.get(index * 8..index * 8 + 8)?;
        Some((
            u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
        ))
    }

    /// 句柄表里页号 >= `target` 的第一个下标(假定页号非递减).
    fn lower_bound_page(&self, target: u64) -> usize {
        let (mut lo, mut hi) = (0usize, self.handle_count);
        while lo < hi {
            let mid = (lo + hi) / 2;
            let page = self
                .handle_at(mid)
                .map(|(_, page_id)| page_id as u64)
                .unwrap_or(u64::MAX);
            if page < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    /// 按需解一页; 返回 false 表示句柄表不是常规有序布局, 调用方应退回全量解析.
    fn decode_page(
        &mut self,
        pid: usize,
        index: usize,
        cache: &mut StringPageCache,
    ) -> Result<bool> {
        let lo = self.lower_bound_page(pid as u64);
        let hi = self.lower_bound_page(pid as u64 + 1);
        if lo >= hi || index < lo || index >= hi {
            return Ok(false);
        }

        let mut offsets: Vec<u32> = Vec::with_capacity(hi - lo);
        let mut prev: Option<u32> = None;
        for i in lo..hi {
            let Some((offset, page_id)) = self.handle_at(i) else {
                return Ok(false);
            };
            if page_id as usize != pid {
                return Ok(false);
            }
            if let Some(previous) = prev {
                if offset < previous {
                    return Ok(false);
                }
            }
            prev = Some(offset);
            offsets.push(offset);
        }

        let page = &self.pages[pid];
        let strings: Vec<String> = if page.compressed {
            if offsets.is_empty() {
                Vec::new()
            } else {
                let charset = if page.charset_type_id == CHARSET_GENERAL {
                    Charset::General
                } else if page.charset_type_id == CHARSET_BASED {
                    if page.charset_used == 0 {
                        Charset::Latin1
                    } else {
                        Charset::Single(page.charset_used)
                    }
                } else {
                    return Err(Error::Unsupported(format!(
                        "未知的字典字符集标识: 0x{:08x}",
                        page.charset_type_id
                    )));
                };
                pbix2csv_xmhuffman::decode_page(
                    page.buffer,
                    page.encode_array,
                    &offsets,
                    page.total_bits,
                    charset,
                )
                .map_err(|e| Error::Format(format!("Huffman 解码失败: {e}")))?
            }
        } else {
            let text = decode_utf16le(page.chars);
            let mut parts: Vec<&str> = text.split('\0').collect();
            if parts.last() == Some(&"") {
                parts.pop();
            }
            if page.string_count != 0 && parts.len() as u64 != page.string_count {
                parts.resize(page.string_count as usize, "");
            }
            parts.into_iter().map(|s| s.to_string()).collect()
        };

        cache.insert(pid, lo, strings);
        Ok(true)
    }

    /// 取一个数据 ID 对应的字符串; 语义与 [`parse_string_dictionary`] 完全一致.
    pub fn lookup(&mut self, id: i64, cache: &mut StringPageCache) -> Result<Option<String>> {
        if id < XM_FIRST_DATA_ID {
            return Ok(None);
        }
        let index = (id - XM_FIRST_DATA_ID) as usize;
        if index >= self.handle_count {
            return Ok(None);
        }
        if let Some(full) = &self.fallback {
            return Ok(full.get(id).map(|s| s.to_string()));
        }

        let Some((_, page_id)) = self.handle_at(index) else {
            return Ok(None);
        };
        let pid = page_id as usize;
        if pid >= self.pages.len() {
            return Ok(None);
        }

        if !cache.pages.contains_key(&pid) && !self.decode_page(pid, index, cache)? {
            self.fallback = Some(parse_string_dictionary(self.bytes)?);
            let full = self.fallback.as_ref().expect("刚写入");
            return Ok(full.get(id).map(|s| s.to_string()));
        }

        let Some((lo, strings)) = cache.pages.get(&pid) else {
            return Ok(None);
        };
        Ok(strings.get(index.saturating_sub(*lo)).cloned())
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let usable = bytes.len() & !1;
    let mut units = Vec::with_capacity(usable / 2);
    for pair in bytes[..usable].chunks_exact(2) {
        units.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    String::from_utf16_lossy(&units)
}

struct Cur<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::Format("偏移溢出".into()))?;
        let slice = self.buf.get(self.pos..end).ok_or_else(|| {
            Error::Format(format!(
                "字典读取越界: 需要 {n} 字节, 剩余 {}",
                self.buf.len().saturating_sub(self.pos)
            ))
        })?;
        self.pos = end;
        Ok(slice)
    }

    fn expect(&mut self, tag: &[u8]) -> Result<()> {
        let got = self.take(tag.len())?;
        if got != tag {
            return Err(Error::Format(format!(
                "字典标记不匹配: 期望 {:02x?}, 实际 {:02x?}",
                tag, got
            )));
        }
        Ok(())
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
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

    /// 带空位的 40 字节头: 28 是条目数, 32 是空位(0), 36 是元素宽, 数据从 40 起.
    fn with_pad_header(ty: i32, elem: usize, body: &[u8]) -> Vec<u8> {
        let count = body.len() / elem;
        let mut v = Vec::new();
        v.extend_from_slice(&ty.to_le_bytes());
        v.extend_from_slice(&[0u8; 24]);
        v.extend_from_slice(&(count as i32).to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend_from_slice(&(elem as i32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    /// 紧头 36 字节: 28 是条目数, 32 直接是元素宽, 数据从 36 起.
    fn with_tight_header(ty: i32, elem: usize, body: &[u8]) -> Vec<u8> {
        let count = body.len() / elem;
        let mut v = Vec::new();
        v.extend_from_slice(&ty.to_le_bytes());
        v.extend_from_slice(&[0u8; 24]);
        v.extend_from_slice(&(count as i32).to_le_bytes());
        v.extend_from_slice(&(elem as i32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    fn i64_body(values: &[i64]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn lazy_string_dictionary_matches_full_on_samples() {
        use std::path::PathBuf;

        use crate::abf::Abf;
        use crate::metadata::Model;

        for name in ["small.pbix", "s6_types.pbix"] {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../testdata")
                .join(name);
            if !path.exists() {
                continue;
            }
            let data = crate::xpress9::load_abf(&path, 256 << 20).unwrap();
            let abf = Abf::parse(data.as_slice()).unwrap();
            let entry = abf
                .find("metadata.sqlitedb")
                .into_iter()
                .next()
                .unwrap();
            let model = Model::open(abf.read(data.as_slice(), entry).unwrap()).unwrap();
            let mut checked = 0;
            for table in &model.tables {
                for col in &table.columns {
                    let Some(dict_name) = col.dictionary.as_deref() else {
                        continue;
                    };
                    let de = abf.find(dict_name).into_iter().next().unwrap();
                    let bytes = abf.read(data.as_slice(), de).unwrap();
                    if bytes.len() < 4
                        || i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) != 2
                    {
                        continue;
                    }
                    let full = parse_string_dictionary(bytes).unwrap();
                    let mut lazy = LazyStringDictionary::parse(bytes).unwrap();
                    let mut cache = StringPageCache::default();
                    for id in 0..(full.values.len() as i64 + 5) {
                        let expected = full.get(id).map(|s| s.to_string());
                        let got = lazy.lookup(id, &mut cache).unwrap();
                        assert_eq!(
                            got, expected,
                            "{name} {}.{} id {id}",
                            table.name, col.name
                        );
                    }
                    checked += 1;
                }
            }
            assert!(checked > 0, "{name} 应至少有一个字符串字典");
        }
    }

    #[test]
    fn numeric_dict_with_padded_header() {
        let bytes = with_pad_header(0, 8, &i64_body(&[4, 7, -2]));
        assert_eq!(bytes.len(), 64);
        let dict = Dictionary::parse(&bytes).expect("40 字节头要能解析");
        assert_eq!(dict.lookup(3), Some(Value::Int(4)));
        assert_eq!(dict.lookup(4), Some(Value::Int(7)));
        assert_eq!(dict.lookup(5), Some(Value::Int(-2)));
    }

    #[test]
    fn numeric_dict_with_tight_header() {
        // 线上报"元素宽度异常: 4"的就是这种: 没有 32 那个空位,
        // 36 处读到的其实是第一个值 4 的低 4 字节
        let bytes = with_tight_header(0, 8, &i64_body(&[4, 9]));
        assert_eq!(bytes.len(), 36 + 2 * 8);
        assert_eq!(
            i32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]),
            4,
            "按旧逻辑这里会被当成元素宽"
        );
        let dict = Dictionary::parse(&bytes).expect("36 字节头要能解析");
        assert_eq!(dict.lookup(3), Some(Value::Int(4)));
        assert_eq!(dict.lookup(4), Some(Value::Int(9)));
    }

    #[test]
    fn numeric_dict_single_entry_tight_header() {
        // 只有 1 条记录时, "紧头 + 8 字节" 和 "带空位 + 4 字节" 两种读法长度都刚好对得上,
        // 不能挑成后者(那会把 i64 的高 4 字节当成值)
        let bytes = with_tight_header(0, 8, &i64_body(&[4]));
        assert_eq!(bytes.len(), 44);
        let dict = Dictionary::parse(&bytes).expect("1 条记录的紧头字典");
        assert_eq!(dict.lookup(3), Some(Value::Int(4)));
    }

    #[test]
    fn numeric_dict_empty() {
        let bytes = with_pad_header(0, 8, &[]);
        let dict = Dictionary::parse(&bytes).expect("空字典");
        assert_eq!(dict.len(), 0);
    }

    #[test]
    fn numeric_dict_four_byte_elements() {
        let body: Vec<u8> = [4i32, -7].iter().flat_map(|v| v.to_le_bytes()).collect();
        let bytes = with_pad_header(0, 4, &body);
        assert_eq!(bytes.len(), 40 + 2 * 4);
        let dict = Dictionary::parse(&bytes).expect("4 字节元素也要能解析");
        assert_eq!(dict.lookup(3), Some(Value::Int(4)));
        assert_eq!(dict.lookup(4), Some(Value::Int(-7)));
    }

    #[test]
    fn numeric_dict_real_values() {
        let body: Vec<u8> = [0.1f64, 2.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        let dict = Dictionary::parse(&with_pad_header(1, 8, &body)).expect("实数字典");
        match dict.lookup(3) {
            Some(Value::Real(v)) => assert!((v - 0.1).abs() < 1e-12),
            other => panic!("应该是实数, 实际 {other:?}"),
        }
    }
}