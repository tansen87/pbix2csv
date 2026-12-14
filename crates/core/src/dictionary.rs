//! 字符串字典（S5）：`.dictionary` 的页结构 + 规范 Huffman 解码。
//!
//! 结构（Kaitai，`ColumnDataDictionary`）：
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
//! 数据 ID 从 3 开始（2 是 NULL 哨兵）。页按顺序解码，页内按 handle 的位偏移切分。

use pbix2csv_xmhuffman::Charset;

use crate::{Error, Result};

/// VertiPaq 的第一个真实数据 ID。
pub const XM_FIRST_DATA_ID: i64 = 3;

const CHARSET_BASED: u32 = 0x000a_ba91; // 单字节字符集 Huffman
const CHARSET_GENERAL: u32 = 0x000a_ba92; // 通用 Huffman，字节序列为 UTF-16LE

/// 解码好的字符串字典，`values[0]` 对应数据 ID 3。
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

pub fn parse_string_dictionary(bytes: &[u8]) -> Result<StringDictionary> {
    let mut cur = Cur::new(bytes);

    let dictionary_type = cur.i32()?;
    if dictionary_type != 2 {
        return Err(Error::Unsupported(format!(
            "字典类型 {dictionary_type} 不是字符串字典（0=long, 1=real, 2=string）"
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
        return Err(Error::Format(format!("字典页数异常：{page_count}")));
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

    // 记录句柄：(位偏移, 页号)
    let handle_count = cur.u64()? as usize;
    let elem_size = cur.u32()?;
    if elem_size != 8 {
        return Err(Error::Format(format!(
            "记录句柄元素大小应为 8，实际 {elem_size}"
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
                    "未知的字典字符集标识：0x{:08x}",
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
            .map_err(|e| Error::Format(format!("Huffman 解码失败：{e}")))?;
            values.extend(decoded);
        } else {
            // 未压缩页：UTF-16LE 字符串，NUL 分隔
            let text = decode_utf16le(&page.chars);
            let mut parts: Vec<&str> = text.split('\0').collect();
            if parts.last() == Some(&"") {
                parts.pop();
            }
            if page.string_count != 0 && parts.len() as u64 != page.string_count {
                // 以声明数量为准，多截少补空，避免后续数据 ID 整体错位
                parts.resize(page.string_count as usize, "");
            }
            values.extend(parts.into_iter().map(|s| s.to_string()));
        }
    }

    Ok(StringDictionary { values })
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
                "字典读取越界：需要 {n} 字节，剩余 {}",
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
                "字典标记不匹配：期望 {:02x?}，实际 {:02x?}",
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