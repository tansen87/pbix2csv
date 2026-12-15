//! VertiPaq 规范 Huffman 字符串解码(FFI).
//!
//! C 内核来自 `vendor/xmhuffman`(`Hugoberry/xmhuffman-cython`, MIT), 
//! 只做三件事: 把 128 字节的"半字节压缩码长表"展开成 256 个码长、
//! 建规范 Huffman 解码表、按位偏移逐条解字符串.
//!
//! 调用方(`pbix2csv-core`)负责解析 `.dictionary` 的页结构.

use std::ffi::c_int;
use std::fmt;
use std::os::raw::c_uint;

const MAX_CODE_LEN: u32 = 15;
const TABLE_SIZE: usize = 1 << MAX_CODE_LEN;

// edition 2024 起 `extern` 块必须显式 `unsafe`
unsafe extern "C" {
    fn xmh_decompress_encode_array(in128: *const u8, out256: *mut u8);
    fn xmh_swap_pairs(in_buf: *const u8, out_buf: *mut u8, n: usize);
    fn xmh_build_table(
        lengths256: *const u8,
        table: *mut u16,
        out_max_len: *mut c_uint,
    ) -> c_int;
    fn xmh_decode_page(
        swapped: *const u8,
        swapped_len: usize,
        table: *const u16,
        max_len: c_uint,
        offsets: *const u32,
        n_strings: isize,
        total_bits: u64,
        charset_mode: c_int,
        charset_byte: u8,
        out: *mut u8,
        out_cap: usize,
        out_end_offsets: *mut isize,
    ) -> isize;
}

/// 每个符号怎么落成字节.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charset {
    /// 一个符号一个字节, 字节序列是 UTF-16LE
    General,
    /// 一个符号一个字节, 按 latin-1 解释
    Latin1,
    /// 一个符号两个字节 `[symbol, charset_byte]`, 即 UTF-16LE 就绪
    Single(u8),
}

#[derive(Debug)]
pub enum Error {
    Build(i32),
    Decode(isize),
    BadEncodeArray(usize),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Build(code) => write!(f, "Huffman 表构建失败(code={code})"),
            Error::Decode(code) => write!(f, "Huffman 解码失败(code={code})"),
            Error::BadEncodeArray(n) => write!(f, "码长表长度应为 128, 实际 {n}"),
        }
    }
}

impl std::error::Error for Error {}

/// 解一页字符串.
///
/// * `bitstream` —— `compressed_string_buffer`
/// * `encode_array` —— 128 字节半字节压缩的码长表
/// * `offsets` —— 每条字符串的起始**位**偏移(同一页内升序)
/// * `total_bits` —— 该页位流总位数, 作为最后一条字符串的结束标记
pub fn decode_page(
    bitstream: &[u8],
    encode_array: &[u8],
    offsets: &[u32],
    total_bits: u64,
    charset: Charset,
) -> Result<Vec<String>, Error> {
    if encode_array.len() != 128 {
        return Err(Error::BadEncodeArray(encode_array.len()));
    }
    if offsets.is_empty() {
        return Ok(Vec::new());
    }

    // 1) 展开码长表
    let mut lengths = [0u8; 256];
    unsafe {
        xmh_decompress_encode_array(encode_array.as_ptr(), lengths.as_mut_ptr());
    }

    // 2) 建解码表
    let mut table = vec![0u16; TABLE_SIZE];
    let mut max_len: c_uint = 0;
    let rc = unsafe { xmh_build_table(lengths.as_ptr(), table.as_mut_ptr(), &mut max_len) };
    if rc != 0 {
        return Err(Error::Build(rc));
    }

    // 3) 位流按字节对内互换(引擎的位序与解码器相反)
    let mut swapped = vec![0u8; bitstream.len()];
    unsafe {
        xmh_swap_pairs(bitstream.as_ptr(), swapped.as_mut_ptr(), bitstream.len());
    }

    // 4) 输出缓冲: 每个符号至少 1 位, single 模式每符号 2 字节
    let per_symbol = match charset {
        Charset::Single(_) => 2,
        _ => 1,
    };
    let out_cap = (total_bits as usize).saturating_mul(per_symbol) + 16;
    let mut out = vec![0u8; out_cap];
    let mut end_offsets = vec![0isize; offsets.len()];

    let (mode, charset_byte) = match charset {
        Charset::General => (0, 0u8),
        Charset::Latin1 => (0, 0u8),
        Charset::Single(b) => (1, b),
    };

    let written = unsafe {
        xmh_decode_page(
            swapped.as_ptr(),
            swapped.len(),
            table.as_ptr(),
            max_len,
            offsets.as_ptr(),
            offsets.len() as isize,
            total_bits,
            mode,
            charset_byte,
            out.as_mut_ptr(),
            out_cap,
            end_offsets.as_mut_ptr(),
        )
    };
    if written < 0 {
        return Err(Error::Decode(written));
    }

    // 5) 按结束偏移切分
    let mut result = Vec::with_capacity(offsets.len());
    let mut start = 0usize;
    for &end in &end_offsets {
        let end = end.max(0) as usize;
        let end = end.min(written as usize);
        let slice = &out[start.min(end)..end];
        start = end;
        result.push(match charset {
            Charset::Latin1 => slice.iter().map(|&b| b as char).collect(),
            _ => decode_utf16le(slice),
        });
    }

    Ok(result)
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let usable = bytes.len() & !1;
    let mut units = Vec::with_capacity(usable / 2);
    for pair in bytes[..usable].chunks_exact(2) {
        units.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    String::from_utf16_lossy(&units)
}