//! S0 探针: 把 PBIX 的容器结构打印成人能看的样子.

use std::path::{Path, PathBuf};

use crate::Result;
use crate::container::{self, DataModelForm, EntryInfo};
use crate::xpress9::{self, ChunkInfo, MultiHeader};

/// 只扫前几个 chunk 就够了: 大文件有上千个 chunk, 全扫要读几个 GB.
const SCAN_CHUNKS: usize = 8;

#[derive(Debug)]
pub struct ProbeReport {
    pub path: PathBuf,
    pub file_size: u64,
    pub entries: Vec<EntryInfo>,
    pub datamodel: Option<DataModelInfo>,
}

#[derive(Debug)]
pub struct DataModelInfo {
    /// 在 ZIP 里的大小
    pub zip_size: u64,
    /// ZIP 里压缩后的大小(等于 zip_size 说明是 STORED)
    pub zip_compressed: u64,
    pub form: DataModelForm,
    pub signature_len: usize,
    pub signature_text: String,
    pub chunks: Vec<ChunkInfo>,
    pub total_uncompressed: u64,
    pub stopped_early: bool,
    pub multi: Option<MultiHeader>,
    pub scan_error: Option<String>,
}

impl ProbeReport {
    pub fn render(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "文件  {}\n      大小 {}({} 字节)\n",
            self.path.display(),
            human_bytes(self.file_size),
            self.file_size
        ));

        s.push_str(&format!("\nZIP 条目({})\n", self.entries.len()));
        for e in &self.entries {
            let note = if e.compressed >= e.size {
                "STORED"
            } else {
                "DEFLATE"
            };
            s.push_str(&format!(
                "  {:<58} {:>12}  {}\n",
                truncate(&e.name, 58),
                human_bytes(e.size),
                note
            ));
        }

        match &self.datamodel {
            None => s.push_str("\nDataModel  未找到(这不是 PBIX, 或条目名不同)\n"),
            Some(dm) => {
                s.push_str("\nDataModel\n");
                s.push_str(&format!("  形态         {}\n", dm.form.label()));
                if !dm.signature_text.is_empty() {
                    s.push_str(&format!("  签名         {:?}\n", dm.signature_text));
                }
                s.push_str(&format!("  签名长度     {} 字节\n", dm.signature_len));
                s.push_str(&format!(
                    "  ZIP 内       {}(压缩后 {}, {})\n",
                    human_bytes(dm.zip_size),
                    human_bytes(dm.zip_compressed),
                    if dm.zip_compressed >= dm.zip_size {
                        "STORED, 未再压缩"
                    } else {
                        "DEFLATE"
                    }
                ));

                if let Some(err) = &dm.scan_error {
                    s.push_str(&format!("  扫描失败     {err}\n"));
                } else {
                    s.push_str(&format!(
                        "  chunk 数     {}{}\n",
                        dm.chunks.len(),
                        if dm.stopped_early {
                            "(提前停止)"
                        } else {
                            ""
                        }
                    ));
                    if let Some(multi) = &dm.multi {
                        s.push_str(&format!(
                            "  组头         main={}×{}  prefix={}×{}  chunk 解压上限 {}\n",
                            multi.main_thread_count,
                            multi.main_chunks_per_thread,
                            multi.prefix_thread_count,
                            multi.prefix_chunks_per_thread,
                            human_bytes(multi.chunk_uncompressed_size)
                        ));
                        s.push_str(&format!("  chunk 总数   约 {}\n", multi.chunk_count()));
                    } else {
                        s.push_str(&format!(
                            "  解压后合计   {}({} 字节)\n",
                            human_bytes(dm.total_uncompressed),
                            dm.total_uncompressed
                        ));
                    }
                    for c in &dm.chunks {
                        s.push_str(&format!(
                            "    #{:<3} uncompressed={:<12} compressed={:<12} magic={} payload={}\n",
                            c.index,
                            c.uncompressed,
                            c.compressed,
                            if c.magic_ok() { "ok" } else { "BAD" },
                            c.payload_len
                        ));
                        s.push_str(&format!(
                            "         node = {}\n",
                            c.node
                                .iter()
                                .map(|v| format!("{v:08x}"))
                                .collect::<Vec<_>>()
                                .join(" ")
                        ));
                    }
                }
            }
        }

        s
    }
}

pub fn probe(path: &Path) -> Result<ProbeReport> {
    let meta = std::fs::metadata(path)?;
    let entries = container::list_entries(path)?;
    let prefix = container::read_datamodel_prefix(path, 128)?;
    let form = DataModelForm::detect(&prefix);
    let signature_len = form.signature_len(&prefix);
    let signature_text = match form {
        DataModelForm::AbfRaw => "STREAM_STORAGE_SIGNATURE".to_string(),
        DataModelForm::Unknown => String::new(),
        _ => container::utf16le_prefix_to_string(&prefix),
    };

    let dm_entry = entries
        .iter()
        .find(|e| e.name == container::DATAMODEL_ENTRY);

    let datamodel = dm_entry.map(|entry| {
        let mut info = DataModelInfo {
            zip_size: entry.size,
            zip_compressed: entry.compressed,
            form,
            signature_len,
            signature_text,
            chunks: Vec::new(),
            total_uncompressed: 0,
            stopped_early: false,
            multi: None,
            scan_error: None,
        };

        if matches!(
            form,
            DataModelForm::XPress9Single | DataModelForm::XPress9Multi
        ) {
            let outcome = container::with_datamodel(path, |_size, reader| {
                xpress9::scan(reader, signature_len, form, SCAN_CHUNKS)
            });
            match outcome {
                Ok(scan) => {
                    info.chunks = scan.chunks;
                    info.total_uncompressed = scan.total_uncompressed;
                    info.stopped_early = scan.stopped_early;
                    info.multi = scan.multi;
                }
                Err(err) => info.scan_error = Some(err.to_string()),
            }
        }

        info
    });

    Ok(ProbeReport {
        path: path.to_path_buf(),
        file_size: meta.len(),
        entries,
        datamodel,
    })
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(3)).collect();
        format!("{head}...")
    }
}
