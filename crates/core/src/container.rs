//! PBIX 容器层: ZIP 条目、DataModel 形态识别.
//!
//! DataModel 是 ZIP 里的一个条目, 本身带着自己的压缩(Analysis Services 备份流), 
//! 所以必须先识别形态, 才能决定后面怎么解.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use zip::ZipArchive;

use crate::{Error, Result};

pub const DATAMODEL_ENTRY: &str = "DataModel";

/// 未压缩 ABF 的签名字节串.
pub const SIG_ABF_RAW: &[u8] = b"STREAM_STORAGE_SIGNATURE_)!@#$%^&*(";

const SIG_XPRESS9_SINGLE: &str = "This backup was created using XPress9 compression.";
const SIG_XPRESS9_MULTI_PREFIX: &str = "This backup was created using multithreaded";

#[derive(Debug, Clone)]
pub struct EntryInfo {
    pub name: String,
    pub size: u64,
    pub compressed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataModelForm {
    /// 未压缩的 ABF 备份, 直接解析
    AbfRaw,
    /// 单线程 XPress9("This backup was created using XPress9 compression.")
    XPress9Single,
    /// 多线程 XPress9("This backup was created using multithreaded XPrs9.")
    XPress9Multi,
    Unknown,
}

impl DataModelForm {
    /// 只看前缀就够: 签名在文件最前面, 最多 102 字节.
    pub fn detect(prefix: &[u8]) -> Self {
        if prefix.starts_with(SIG_ABF_RAW) {
            return Self::AbfRaw;
        }

        let text = utf16le_prefix_to_string(prefix);
        if text.starts_with(SIG_XPRESS9_MULTI_PREFIX) {
            return Self::XPress9Multi;
        }
        if text.starts_with(SIG_XPRESS9_SINGLE) {
            return Self::XPress9Single;
        }
        // 实测签名可能是 "This backup was created using XPress9 compression.", 
        // 这里再兜一层前缀匹配, 兼容末尾措辞的细微差异.
        if text.starts_with("This backup was created using XPress9") {
            return Self::XPress9Single;
        }
        Self::Unknown
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::AbfRaw => "未压缩 ABF",
            Self::XPress9Single => "XPress9(单线程)",
            Self::XPress9Multi => "XPress9(多线程)",
            Self::Unknown => "未知",
        }
    }

    /// 签名区长度(字节).XPress9 的签名是 UTF-16LE 字符串 + 1 个 NUL 字符.
    pub fn signature_len(&self, prefix: &[u8]) -> usize {
        match self {
            Self::AbfRaw => SIG_ABF_RAW.len(),
            Self::XPress9Single | Self::XPress9Multi => {
                let chars = utf16le_prefix_to_string(prefix).chars().count();
                // 字符串本身 + 1 个宽字符的结束符
                (chars + 1) * 2
            }
            Self::Unknown => 0,
        }
    }
}

/// 把 UTF-16LE 前缀解成字符串, 遇到 NUL 停止.
pub fn utf16le_prefix_to_string(bytes: &[u8]) -> String {
    let mut out = String::new();
    for pair in bytes.chunks_exact(2) {
        let unit = u16::from_le_bytes([pair[0], pair[1]]);
        if unit == 0 {
            break;
        }
        // 代理对(surrogate)这里用不到: 签名都是 ASCII
        out.push(char::from_u32(unit as u32).unwrap_or('\u{fffd}'));
    }
    out.trim().to_string()
}

/// 列出 PBIX 里的 ZIP 条目.
pub fn list_entries(path: &Path) -> Result<Vec<EntryInfo>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut out = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        out.push(EntryInfo {
            // zip 9 起 name() 会返回 Result, 因为非 UTF-8 文件名要报错
            name: entry.name()?.to_string(),
            size: entry.size(),
            compressed: entry.compressed_size(),
        });
    }
    Ok(out)
}

/// 在 DataModel 条目上执行一段只进不出的读取.
///
/// 返回值里不携带 reader, 避免自引用;同时也逼着调用方一次读完需要的部分.
pub fn with_datamodel<T>(
    path: &Path,
    f: impl FnOnce(u64, &mut dyn Read) -> Result<T>,
) -> Result<T> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let mut entry = archive
        .by_name(DATAMODEL_ENTRY)
        .map_err(|_| Error::Format(format!("找不到 {DATAMODEL_ENTRY} 条目, 这不像是 PBIX 文件")))?;
    let size = entry.size();
    f(size, &mut entry)
}

/// 只读 DataModel 的前 `n` 字节.
pub fn read_datamodel_prefix(path: &Path, n: usize) -> Result<Vec<u8>> {
    with_datamodel(path, |_size, reader| {
        let mut buf = vec![0u8; n];
        let mut filled = 0usize;
        while filled < n {
            match reader.read(&mut buf[filled..])? {
                0 => break,
                read => filled += read,
            }
        }
        buf.truncate(filled);
        Ok(buf)
    })
}