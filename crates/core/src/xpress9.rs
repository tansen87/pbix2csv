//! XPress9 chunk 容器层 + 解压(S1).
//!
//! 单线程形态(实测 `testdata/small.pbix`): 
//!
//! ```text
//! [0 .. 102)   签名(UTF-16LE "This backup was created using XPress9 compression." + NUL)
//! [102 .. 106) u32  该 chunk 解压后的字节数
//! [106 .. 110) u32  该 chunk 压缩后的字节数(含 32 字节 node 头)
//! [110 .. 142) node 头(32 字节, 以 0x4e86d72a 开头)
//! [142 .. ...) 压缩载荷(compressed - 32 字节)
//! ```
//!
//! 多线程形态(实测 `testdata/big.pbix`): 签名之后多了 5 个 u64 头, 
//! 再按 group 依次排列 chunk;**同一 group 共享历史窗口, 必须顺序解压**.
//!
//! 大文件不能整块读进内存, 所以解压一律走"流式写入 sink", 需要随机访问时
//! 落临时文件 + mmap(见 [`decompress_mapped`]).

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use pbix2csv_xpress9::Decoder;

use crate::container::{self, DataModelForm};
use crate::{Error, Result};

/// XPress9 node 头的魔数.
pub const NODE_MAGIC: u32 = 0x4e86_d72a;

/// node 头固定长度.
pub const NODE_HEADER_LEN: u32 = 32;

#[derive(Debug, Clone)]
pub struct ChunkInfo {
    pub index: u32,
    /// chunk 解压后的总字节数
    pub uncompressed: u32,
    /// chunk 压缩后总字节数, **含** 32 字节 node 头
    pub compressed: u32,
    /// node 头里 8 个 u32, 语义待实测确认, 先按字段位输出
    pub node: [u32; 8],
    pub payload_len: u32,
}

impl ChunkInfo {
    pub fn magic_ok(&self) -> bool {
        self.node[0] == NODE_MAGIC
    }
}

/// 多线程形态的组头(5 个 u64).
#[derive(Debug, Clone, Default)]
pub struct MultiHeader {
    pub main_chunks_per_thread: u64,
    pub prefix_chunks_per_thread: u64,
    pub prefix_thread_count: u64,
    pub main_thread_count: u64,
    pub chunk_uncompressed_size: u64,
}

impl MultiHeader {
    pub fn chunk_count(&self) -> u64 {
        self.prefix_thread_count * self.prefix_chunks_per_thread
            + self.main_thread_count * self.main_chunks_per_thread
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScanOutcome {
    pub chunks: Vec<ChunkInfo>,
    pub total_uncompressed: u64,
    /// 是否因为 max_chunks 提前停止
    pub stopped_early: bool,
    pub multi: Option<MultiHeader>,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub chunks: usize,
    pub groups: usize,
    pub bytes: u64,
}

/// 只扫描 chunk 头, 不解压.
pub fn scan<R: Read + ?Sized>(
    reader: &mut R,
    sig_len: usize,
    form: DataModelForm,
    max_chunks: usize,
) -> Result<ScanOutcome> {
    let mut out = ScanOutcome::default();

    if form == DataModelForm::AbfRaw {
        return Ok(out);
    }

    skip_exact(reader, sig_len)?;

    if form == DataModelForm::XPress9Multi {
        let multi = read_multi_header(reader)?;
        out.multi = Some(multi.clone());

        // prefix groups 在前, main groups 在后
        for (threads, per_thread) in [
            (multi.prefix_thread_count, multi.prefix_chunks_per_thread),
            (multi.main_thread_count, multi.main_chunks_per_thread),
        ] {
            for _ in 0..threads {
                for _ in 0..per_thread {
                    if max_chunks != 0 && out.chunks.len() >= max_chunks {
                        out.stopped_early = true;
                        return Ok(out);
                    }
                    let Some(chunk) = read_one_chunk(reader, out.chunks.len() as u32)? else {
                        return Ok(out);
                    };
                    out.total_uncompressed += chunk.uncompressed as u64;
                    out.chunks.push(chunk);
                }
            }
        }
        return Ok(out);
    }

    // 单线程: 一路读到 EOF
    loop {
        if max_chunks != 0 && out.chunks.len() >= max_chunks {
            out.stopped_early = true;
            break;
        }
        let Some(chunk) = read_one_chunk(reader, out.chunks.len() as u32)? else {
            break;
        };
        out.total_uncompressed += chunk.uncompressed as u64;
        out.chunks.push(chunk);
    }

    Ok(out)
}

fn read_one_chunk<R: Read + ?Sized>(reader: &mut R, index: u32) -> Result<Option<ChunkInfo>> {
    let mut head = [0u8; 8];
    match read_full(reader, &mut head)? {
        0 => return Ok(None),
        8 => {}
        got => {
            return Err(Error::Format(format!(
                "chunk {index} 头部只读到 {got} 字节, 文件被截断？"
            )))
        }
    }

    let uncompressed = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    let compressed = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);

    if compressed < NODE_HEADER_LEN {
        return Err(Error::Format(format!(
            "chunk {index} 的 compressed={compressed} 小于 node 头长度, 结构不对"
        )));
    }

    let mut node_raw = [0u8; NODE_HEADER_LEN as usize];
    if read_full(reader, &mut node_raw)? != node_raw.len() {
        return Err(Error::Format(format!("chunk {index} 的 node 头被截断")));
    }

    let mut node = [0u32; 8];
    for (i, slot) in node.iter_mut().enumerate() {
        let o = i * 4;
        *slot = u32::from_le_bytes([
            node_raw[o],
            node_raw[o + 1],
            node_raw[o + 2],
            node_raw[o + 3],
        ]);
    }

    let payload_len = compressed - NODE_HEADER_LEN;
    skip_exact(reader, payload_len as usize)?;

    Ok(Some(ChunkInfo {
        index,
        uncompressed,
        compressed,
        node,
        payload_len,
    }))
}

fn read_multi_header<R: Read + ?Sized>(reader: &mut R) -> Result<MultiHeader> {
    Ok(MultiHeader {
        main_chunks_per_thread: read_u64(reader)?,
        prefix_chunks_per_thread: read_u64(reader)?,
        prefix_thread_count: read_u64(reader)?,
        main_thread_count: read_u64(reader)?,
        chunk_uncompressed_size: read_u64(reader)?,
    })
}

// ---------------------------------------------------------------------------
// 解压
// ---------------------------------------------------------------------------

/// 流式解压, 边解边写, 内存占用与文件大小无关.
pub fn decompress_into<W: Write>(pbix: &Path, sink: &mut W) -> Result<Stats> {
    let prefix = container::read_datamodel_prefix(pbix, 128)?;
    let form = DataModelForm::detect(&prefix);
    let sig_len = form.signature_len(&prefix);

    match form {
        DataModelForm::Unknown => Err(Error::Unsupported(
            "未知的 DataModel 压缩格式(既不是 ABF, 也不是 XPress9)".into(),
        )),

        DataModelForm::AbfRaw => container::with_datamodel(pbix, |_size, reader| {
            let mut stats = Stats::default();
            stats.bytes = std::io::copy(reader, sink)?;
            Ok(stats)
        }),

        DataModelForm::XPress9Single => container::with_datamodel(pbix, |_size, reader| {
            skip_exact(reader, sig_len)?;
            let mut stats = Stats::default();
            let mut decoder = Decoder::new().map_err(|e| Error::Format(e.to_string()))?;

            while let Some((uncompressed, compressed)) = read_chunk_header(reader)? {
                let mut payload = vec![0u8; compressed as usize];
                if read_full(reader, &mut payload)? != payload.len() {
                    return Err(Error::Format(format!("chunk {} 载荷被截断", stats.chunks)));
                }
                let chunk = decoder
                    .decompress(&payload, uncompressed as usize)
                    .map_err(|e| Error::Format(format!("chunk {}: {e}", stats.chunks)))?;
                sink.write_all(&chunk)?;
                stats.chunks += 1;
                stats.bytes += chunk.len() as u64;
            }
            Ok(stats)
        }),

        DataModelForm::XPress9Multi => container::with_datamodel(pbix, |_size, reader| {
            skip_exact(reader, sig_len)?;
            let multi = read_multi_header(reader)?;
            let mut stats = Stats::default();

            decompress_groups(
                reader,
                sink,
                &mut stats,
                multi.prefix_thread_count,
                multi.prefix_chunks_per_thread,
            )?;
            decompress_groups(
                reader,
                sink,
                &mut stats,
                multi.main_thread_count,
                multi.main_chunks_per_thread,
            )?;
            Ok(stats)
        }),
    }
}

/// 解压到内存(只适合小文件;大文件请用 [`decompress_mapped`]).
pub fn decompress_datamodel(pbix: &Path) -> Result<(Vec<u8>, Stats)> {
    let mut buf = Vec::new();
    let stats = decompress_into(pbix, &mut buf)?;
    Ok((buf, stats))
}

/// 解压到临时文件并 mmap, 返回可随机访问的只读视图;Drop 时删除临时文件.
pub fn decompress_mapped(pbix: &Path) -> Result<MappedAbf> {
    let path = temp_abf_path();
    {
        let file = File::create(&path)?;
        let mut writer = std::io::BufWriter::with_capacity(1 << 20, file);
        let stats = decompress_into(pbix, &mut writer)?;
        writer.flush()?;
        let file = writer.into_inner().map_err(|e| Error::Io(e.into_error()))?;
        file.sync_all().ok();
        drop(file);

        let file = File::open(&path)?;
        let map = unsafe { memmap2::Mmap::map(&file)? };
        return Ok(MappedAbf {
            path,
            data: map,
            stats,
        });
    }
}

pub struct MappedAbf {
    path: PathBuf,
    pub data: memmap2::Mmap,
    pub stats: Stats,
}

impl MappedAbf {
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }
}

impl Drop for MappedAbf {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn temp_abf_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("pbix2csv-{}-{}.abf", std::process::id(), nanos))
}

/// 一个 group 共享一份 Xpress9 历史窗口: group 内顺序解, group 之间可并行.
fn decompress_groups<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    sink: &mut W,
    stats: &mut Stats,
    thread_count: u64,
    chunks_per_thread: u64,
) -> Result<()> {
    for _ in 0..thread_count {
        let mut decoder = Decoder::new().map_err(|e| Error::Format(e.to_string()))?;
        for _ in 0..chunks_per_thread {
            let Some((uncompressed, compressed)) = read_chunk_header(reader)? else {
                return Err(Error::Format("多线程 chunk 组被截断".into()));
            };
            let mut payload = vec![0u8; compressed as usize];
            if read_full(reader, &mut payload)? != payload.len() {
                return Err(Error::Format("多线程 chunk 载荷被截断".into()));
            }
            let chunk = decoder
                .decompress(&payload, uncompressed as usize)
                .map_err(|e| Error::Format(format!("chunk {}: {e}", stats.chunks)))?;
            sink.write_all(&chunk)?;
            stats.chunks += 1;
            stats.bytes += chunk.len() as u64;
        }
        stats.groups += 1;
    }
    Ok(())
}

fn read_chunk_header<R: Read + ?Sized>(reader: &mut R) -> Result<Option<(u32, u32)>> {
    let mut head = [0u8; 8];
    match read_full(reader, &mut head)? {
        0 => Ok(None),
        8 => {
            let uncompressed = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
            let compressed = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
            if compressed < NODE_HEADER_LEN {
                return Err(Error::Format(format!(
                    "compressed={compressed} 小于 node 头长度"
                )));
            }
            Ok(Some((uncompressed, compressed)))
        }
        got => Err(Error::Format(format!("chunk 头只读到 {got} 字节"))),
    }
}

fn read_u64<R: Read + ?Sized>(reader: &mut R) -> Result<u64> {
    let mut buf = [0u8; 8];
    if read_full(reader, &mut buf)? != 8 {
        return Err(Error::Format("读取 u64 时遇到 EOF".into()));
    }
    Ok(u64::from_le_bytes(buf))
}

fn skip_exact<R: Read + ?Sized>(reader: &mut R, mut n: usize) -> Result<()> {
    let mut scratch = [0u8; 8192];
    while n > 0 {
        let want = n.min(scratch.len());
        let got = reader.read(&mut scratch[..want])?;
        if got == 0 {
            return Err(Error::Format("读取过程中遇到 EOF".into()));
        }
        n -= got;
    }
    Ok(())
}

fn read_full<R: Read + ?Sized>(reader: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..])? {
            0 => break,
            got => filled += got,
        }
    }
    Ok(filled)
}

// ---------------------------------------------------------------------------
// 便捷入口: 按文件大小自动选"内存"还是"临时文件 + mmap"
// ---------------------------------------------------------------------------

pub struct AbfData {
    inner: AbfInner,
    pub stats: Stats,
}

enum AbfInner {
    Owned(Vec<u8>),
    Mapped(MappedAbf),
    /// 缓存文件里的 mmap: 文件要留着给下次复用, Drop 时不能删
    Cached(memmap2::Mmap),
}

impl AbfData {
    pub fn as_slice(&self) -> &[u8] {
        match &self.inner {
            AbfInner::Owned(v) => v,
            AbfInner::Mapped(m) => m.as_slice(),
            AbfInner::Cached(m) => m,
        }
    }

    pub fn is_mapped(&self) -> bool {
        matches!(self.inner, AbfInner::Mapped(_) | AbfInner::Cached(_))
    }
}

/// 解压 PBIX 里的 DataModel: 小于 `memory_limit` 的走内存, 否则落临时文件并 mmap.
pub fn load_abf(pbix: &Path, memory_limit: u64) -> Result<AbfData> {
    let size = std::fs::metadata(pbix)?.len();
    if size <= memory_limit {
        let (data, stats) = decompress_datamodel(pbix)?;
        Ok(AbfData {
            inner: AbfInner::Owned(data),
            stats,
        })
    } else {
        let mapped = decompress_mapped(pbix)?;
        let stats = mapped.stats.clone();
        Ok(AbfData {
            inner: AbfInner::Mapped(mapped),
            stats,
        })
    }
}

/// 带磁盘缓存的 [`load_abf`]: 解压结果写到 `cache_dir`, 下次打开同一个 PBIX 直接读缓存.
///
/// 缓存文件超过 3 天会在每次调用时顺手清掉; 写缓存失败(例如目录只读)会自动退回无缓存路径.
pub fn load_abf_cached(pbix: &Path, memory_limit: u64, cache_dir: &Path) -> Result<AbfData> {
    crate::cache::cleanup_expired(cache_dir, crate::cache::MAX_AGE);
    if std::fs::create_dir_all(cache_dir).is_err() {
        return load_abf(pbix, memory_limit);
    }
    let cache_path = match crate::cache::cache_file_path(cache_dir, pbix) {
        Ok(path) => path,
        Err(_) => return load_abf(pbix, memory_limit),
    };

    // 命中缓存: 校验一下文件还在且有内容
    if let Ok(meta) = std::fs::metadata(&cache_path) {
        if meta.is_file() && meta.len() > 0 {
            let stats = Stats {
                chunks: 0,
                groups: 0,
                bytes: meta.len(),
            };
            if let Ok(data) = open_cached_file(&cache_path, memory_limit, stats) {
                return Ok(data);
            }
            let _ = std::fs::remove_file(&cache_path);
        }
    }

    // 未命中: 先解压到同目录的临时文件, 成功后再原子改名成正式的缓存文件
    let tmp_path = cache_path.with_extension(format!("{}.tmp", std::process::id()));
    let file = match File::create(&tmp_path) {
        Ok(f) => f,
        Err(_) => return load_abf(pbix, memory_limit),
    };
    let mut writer = std::io::BufWriter::with_capacity(1 << 20, file);
    let stats = match decompress_into(pbix, &mut writer) {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
    };
    let cached_ready = (|| -> std::io::Result<()> {
        writer.flush()?;
        let file = writer
            .into_inner()
            .map_err(|e| e.into_error())?;
        file.sync_all().ok();
        drop(file);
        if cache_path.exists() {
            let _ = std::fs::remove_file(&cache_path);
        }
        std::fs::rename(&tmp_path, &cache_path)
    })();
    if cached_ready.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return load_abf(pbix, memory_limit);
    }

    match open_cached_file(&cache_path, memory_limit, stats) {
        Ok(data) => Ok(data),
        Err(_) => load_abf(pbix, memory_limit),
    }
}

fn open_cached_file(path: &Path, memory_limit: u64, stats: Stats) -> Result<AbfData> {
    let meta = std::fs::metadata(path)?;
    if meta.len() <= memory_limit {
        let data = std::fs::read(path)?;
        Ok(AbfData {
            inner: AbfInner::Owned(data),
            stats,
        })
    } else {
        let file = File::open(path)?;
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Ok(AbfData {
            inner: AbfInner::Cached(map),
            stats,
        })
    }
}