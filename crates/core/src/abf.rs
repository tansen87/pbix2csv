//! ABF 备份层(S2): 把一个解压后的 DataModel 拆成"文件清单 + 数据偏移".
//!
//! 结构依据 `testdata/small.pbix` 实测与公开实现(pbixray, MIT):
//!
//! ```text
//! [0 .. 74)      BOM + UTF-16LE "STREAM_STORAGE_SIGNATURE_)!@#$%^&*("
//! [72 .. 72+4096) BackupLogHeader(UTF-16LE XML, 页尾用 \0 补齐)
//! [m_cbOffsetHeader .. +DataSize) VirtualDirectory(UTF-8 XML, 一串 BackupFile)
//! [最后一个 BackupFile 的 m_cbOffsetHeader .. +Size) BackupLog(UTF-8 XML,
//!                                                  含 FileGroups/FileGroup/FileList)
//! ```
//!
//! 文件清单靠 `BackupLog` 的 `StoragePath` 与 `VirtualDirectory` 的 `Path` 对齐.

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{Error, Result};

const HEADER_OFFSET: usize = 72;
const HEADER_PAGE: usize = 0x1000;
/// 头部固定占满第一页;签名占了前 72 字节, 所以 XML 部分是 4024 字节.
const HEADER_LEN: usize = HEADER_PAGE - HEADER_OFFSET;

#[derive(Debug, Clone, Default)]
pub struct AbfHeader {
    pub offset_header: u64,
    pub data_size: u64,
    pub files: u64,
    pub object_id: String,
    pub error_code: bool,
    pub encryption: bool,
    pub apply_compression: bool,
}

#[derive(Debug, Clone)]
pub struct AbfEntry {
    /// 相对路径(已去掉 PersistLocationPath 前缀), 形如 `metadata.sqlitedb`
    pub path: String,
    pub storage_path: String,
    /// 文件实际大小(VirtualDirectory 里记的)
    pub size: u64,
    /// 备份清单里记的大小(用于交叉校验)
    pub size_from_log: u64,
    /// 在 ABF 缓冲区里的偏移
    pub offset: u64,
}

#[derive(Debug, Clone)]
pub struct Abf {
    pub header: AbfHeader,
    pub server_root: String,
    pub object_name: String,
    pub entries: Vec<AbfEntry>,
}

impl Abf {
    pub fn parse(data: &[u8]) -> Result<Self> {
        let header_node = parse_xml(&decode_xml(slice(
            data,
            HEADER_OFFSET as u64,
            HEADER_LEN as u64,
        )?))
        .map_err(|e| Error::Format(format!("BackupLogHeader: {e}")))?;

        let header = AbfHeader {
            offset_header: header_node
                .num("m_cbOffsetHeader")
                .ok_or_else(|| Error::Format("BackupLogHeader 缺 m_cbOffsetHeader".into()))?,
            data_size: header_node
                .num("DataSize")
                .ok_or_else(|| Error::Format("BackupLogHeader 缺 DataSize".into()))?,
            files: header_node.num("Files").unwrap_or(0),
            object_id: header_node.text("ObjectID").unwrap_or("").to_string(),
            error_code: header_node.flag("ErrorCode"),
            encryption: header_node.flag("EncryptionFlag"),
            apply_compression: header_node.flag("ApplyCompression"),
        };

        // 虚拟目录
        let vd_node = parse_xml(&decode_xml(slice(
            data,
            header.offset_header,
            header.data_size,
        )?))
        .map_err(|e| Error::Format(format!("VirtualDirectory: {e}")))?;

        let vd_files: Vec<(String, u64, u64)> = vd_node
            .children
            .iter()
            .filter(|c| c.name == "BackupFile")
            .filter_map(|c| {
                Some((
                    c.text("Path")?.to_string(),
                    c.num("Size")?,
                    c.num("m_cbOffsetHeader")?,
                ))
            })
            .collect();

        let (_, last_size, last_offset) = vd_files
            .last()
            .cloned()
            .ok_or_else(|| Error::Format("VirtualDirectory 里没有 BackupFile".into()))?;

        // 备份清单
        let mut log_bytes = slice(data, last_offset, last_size)?;
        if header.error_code {
            let n = log_bytes.len().saturating_sub(4);
            log_bytes = &log_bytes[..n];
        }
        let log_node = parse_xml(&decode_xml(log_bytes))
            .map_err(|e| Error::Format(format!("BackupLog: {e}")))?;

        let groups = log_node.list(&["FileGroups", "FileGroup"]);
        let persist_root = groups
            .get(1)
            .and_then(|g| g.text("PersistLocationPath"))
            .unwrap_or("")
            .to_string();
        let prefix = if persist_root.is_empty() {
            String::new()
        } else {
            format!("{persist_root}\\")
        };

        let mut entries = Vec::new();
        for group in &groups {
            for file in group.list(&["FileList", "BackupFile"]) {
                let storage_path = file.text("StoragePath").unwrap_or("");
                let Some((_, size, offset)) =
                    vd_files.iter().find(|(p, _, _)| p == storage_path).cloned()
                else {
                    continue;
                };

                let raw_path = file.text("Path").unwrap_or("");
                let path = raw_path
                    .strip_prefix(&prefix)
                    .unwrap_or(raw_path)
                    .to_string();

                entries.push(AbfEntry {
                    path,
                    storage_path: storage_path.to_string(),
                    size,
                    size_from_log: file.num("Size").unwrap_or(0),
                    offset,
                });
            }
        }

        Ok(Self {
            header,
            server_root: log_node.text("ServerRoot").unwrap_or("").to_string(),
            object_name: log_node.text("ObjectName").unwrap_or("").to_string(),
            entries,
        })
    }

    pub fn find(&self, needle: &str) -> Vec<&AbfEntry> {
        let needle = needle.to_ascii_lowercase();
        self.entries
            .iter()
            .filter(|e| e.path.to_ascii_lowercase().contains(&needle))
            .collect()
    }

    pub fn read<'a>(&self, data: &'a [u8], entry: &AbfEntry) -> Result<&'a [u8]> {
        slice(data, entry.offset, entry.size)
    }
}

fn slice(data: &[u8], offset: u64, size: u64) -> Result<&[u8]> {
    let start = offset as usize;
    let end = start
        .checked_add(size as usize)
        .ok_or_else(|| Error::Format("偏移溢出".into()))?;
    data.get(start..end).ok_or_else(|| {
        Error::Format(format!(
            "区间越界: offset={offset} size={size}, 缓冲区只有 {} 字节",
            data.len()
        ))
    })
}

/// ABF 里三段 XML 的编码并不统一(实测):
/// - `BackupLogHeader`: UTF-16LE、无 BOM
/// - `VirtualDirectory` / `BackupLog`: UTF-8
///
/// 所以按内容判断, 不靠假设.
fn decode_xml(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return decode_utf16(&bytes[2..], true);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16(&bytes[2..], false);
    }
    // 无 BOM 的 UTF-16LE: ASCII 的 '<' 后面跟着 0
    if bytes.starts_with(b"<\0") {
        return decode_utf16(bytes, true);
    }
    // 其余按 UTF-8
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).to_string()
}

fn decode_utf16(bytes: &[u8], le: bool) -> String {
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|p| {
            if le {
                u16::from_le_bytes([p[0], p[1]])
            } else {
                u16::from_be_bytes([p[0], p[1]])
            }
        })
        .collect();

    // XML 里不会有 NUL, 第一个 NUL 就是补齐区起点
    if let Some(pos) = units.iter().position(|&u| u == 0) {
        units.truncate(pos);
    }

    String::from_utf16_lossy(&units)
}

// ---------------------------------------------------------------------------
// 极简 XML 树(这些文件都是引擎生成的扁平结构, 够用即可)
// ---------------------------------------------------------------------------

struct Node {
    name: String,
    text: String,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    fn text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|n| n.text.as_str())
    }

    fn num(&self, name: &str) -> Option<u64> {
        self.text(name)?.trim().parse().ok()
    }

    fn flag(&self, name: &str) -> bool {
        self.text(name).map(|t| t.trim() == "true").unwrap_or(false)
    }

    /// 逐层下钻, 最后返回该层所有同名子节点.
    fn list(&self, path: &[&str]) -> Vec<&Node> {
        let mut current: Vec<&Node> = vec![self];
        for (i, name) in path.iter().enumerate() {
            let last = i + 1 == path.len();
            let mut next: Vec<&Node> = Vec::new();
            for node in &current {
                if last {
                    next.extend(node.children.iter().filter(|c| c.name == *name));
                } else if let Some(child) = node.child(name) {
                    next.push(child);
                }
            }
            current = next;
        }
        current
    }
}

fn parse_xml(src: &str) -> Result<Node> {
    let mut reader = Reader::from_reader(src.as_bytes());
    reader.config_mut().trim_text(true);

    let mut buf = Vec::new();
    let mut stack: Vec<Node> = vec![Node {
        name: "#root".to_string(),
        text: String::new(),
        children: Vec::new(),
    }];

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name().as_ref().to_string();
                stack.push(Node {
                    name,
                    text: String::new(),
                    children: Vec::new(),
                });
            }
            Ok(Event::Text(t)) => {
                // quick-xml 0.42 起 BytesText 不再自带 unescape, 交给 escape 模块
                if let Ok(s) = quick_xml::escape::unescape(&t.into_inner()) {
                    if let Some(top) = stack.last_mut() {
                        top.text.push_str(&s);
                    }
                }
            }
            Ok(Event::CData(t)) => {
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&t.into_inner());
                }
            }
            Ok(Event::End(_)) => {
                if stack.len() > 1 {
                    let node = stack.pop().expect("stack 长度已判断");
                    stack
                        .last_mut()
                        .expect("根节点始终存在")
                        .children
                        .push(node);
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Error::Format(format!("ABF XML 解析失败: {e}"))),
            _ => {}
        }
        buf.clear();
    }

    if stack.len() != 1 {
        return Err(Error::Format("ABF XML 结构不完整".into()));
    }

    let root = stack.pop().expect("根节点存在");
    root.children
        .into_iter()
        .next()
        .ok_or_else(|| Error::Format("ABF XML 没有根元素".into()))
}
