//! 后台工作线程.
//!
//! 解压一个 2.2 GB 的 pbix 要十几秒, 导出上亿行要一分多钟, 这些都放在一条独立线程上,
//! 主线程只做渲染.线程里持有已加载的模型, 所以"先预览表再导出"不会重复解压.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pbix2csv_core::abf::Abf;
use pbix2csv_core::csv::{CsvOptions, Sanitize};
use pbix2csv_core::dictionary::PreviewCache;
use pbix2csv_core::export::{
    export_table, preview_table_parallel, ExportOptions, ExportProgress,
};
use pbix2csv_core::metadata::Model;
use pbix2csv_core::parquet_export::export_parquet_table;
use pbix2csv_core::verify::{verify_csv_file, verify_parquet_file};
use pbix2csv_core::xpress9::{load_abf_cached, AbfData};

/// 导出格式: 标题栏那个下拉选的.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ExportFormat {
    Csv,
    Parquet,
}

impl ExportFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
        }
    }

    pub fn extension(self) -> &'static str {
        self.as_str()
    }

    pub fn from_setting(text: &str) -> Self {
        match text {
            "parquet" => Self::Parquet,
            _ => Self::Csv,
        }
    }
}

/// 解压缓冲上限, 超过就走临时文件 + mmap
const MEMORY_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ColumnView {
    pub name: String,
    pub ty: String,
    pub hidden: bool,
}

#[derive(Debug, Clone)]
pub struct TableView {
    pub name: String,
    pub rows: u64,
    pub columns: Vec<ColumnView>,
}

#[derive(Debug, Clone)]
pub struct ExportSummary {
    pub rows: u64,
    pub bytes: u64,
    pub elapsed: Duration,
    pub out: PathBuf,
    pub cancelled: bool,
    /// 导出后重读 CSV 校验通过(行数/列数/sha256)
    pub verified: bool,
}

pub enum Command {
    Open(PathBuf),
    /// 读取某张表前 `limit` 行的预览; `seq` 用来丢弃过期的结果.
    Preview {
        seq: u64,
        table: String,
        columns: Vec<String>,
        limit: usize,
        cancel: Arc<AtomicBool>,
    },
    Export {
        table: String,
        columns: Vec<String>,
        out: PathBuf,
        cancel: Arc<AtomicBool>,
        /// 最多导多少行; None 表示不限
        limit: Option<u64>,
        /// 导出后是否重读文件校验并写 manifest
        verify: bool,
        format: ExportFormat,
        csv: CsvOptions,
    },
}

pub enum Event {
    Opened(PathBuf, Vec<TableView>),
    /// 预览的某一列读完(列并行时按完成顺序到达)
    PreviewColumn {
        seq: u64,
        index: usize,
        values: Vec<Option<String>>,
    },
    /// 预览读取完成: 列名、前 N 行、表总行数
    PreviewReady {
        seq: u64,
        columns: Vec<String>,
        rows: Vec<Vec<Option<String>>>,
        total_rows: u64,
    },
    PreviewFailed {
        seq: u64,
        message: String,
    },
    /// 建流阶段: 准备第 `column` 列(共 `columns` 列)
    Preparing {
        column: usize,
        columns: usize,
        name: String,
    },
    /// 已写出的行数、该表总行数、当前段 / 总段数
    Progress {
        rows: u64,
        total: u64,
        segment: usize,
        segments: usize,
    },
    Exported(ExportSummary),
    /// 校验阶段已读字节 / 总字节
    Verifying {
        bytes: u64,
        total: u64,
    },
    Failed { stage: &'static str, message: String },
}

pub struct Worker {
    commands: Sender<Command>,
    events: Arc<Mutex<Receiver<Event>>>,
    _thread: thread::JoinHandle<()>,
}

struct Loaded {
    path: PathBuf,
    data: AbfData,
    model: Model,
    /// 预览字典页缓存(切表/切列/刷新时复用)
    preview_cache: PreviewCache,
}

/// 最近打开的几个模型: 多文件队列里切文件预览不必重新解压/建 SQLite.
const MODEL_CACHE_MAX: usize = 3;

struct ModelCache {
    entries: Vec<Loaded>,
    current: Option<usize>,
}

impl ModelCache {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            current: None,
        }
    }

    fn open(&mut self, path: &PathBuf) -> Result<(), String> {
        if let Some(pos) = self.entries.iter().position(|e| &e.path == path) {
            // 命中缓存: 移到末尾保持 LRU 顺序
            if pos + 1 != self.entries.len() {
                let entry = self.entries.remove(pos);
                self.entries.push(entry);
            }
            self.current = Some(self.entries.len() - 1);
            return Ok(());
        }
        let state = open(path)?;
        if self.entries.len() >= MODEL_CACHE_MAX {
            self.entries.remove(0);
        }
        self.entries.push(state);
        self.current = Some(self.entries.len() - 1);
        Ok(())
    }

    fn current(&self) -> Option<&Loaded> {
        self.current.and_then(|i| self.entries.get(i))
    }

    fn current_mut(&mut self) -> Option<&mut Loaded> {
        self.current.and_then(|i| self.entries.get_mut(i))
    }

    fn clear_current(&mut self) {
        self.current = None;
    }
}

impl Worker {
    pub fn spawn() -> Self {
        let (commands, command_rx) = channel::<Command>();
        let (event_tx, event_rx) = channel::<Event>();

        let thread = thread::Builder::new()
            .name("pbix-worker".into())
            .spawn(move || run(command_rx, event_tx))
            .expect("worker thread");

        Self {
            commands,
            events: Arc::new(Mutex::new(event_rx)),
            _thread: thread,
        }
    }

    pub fn send(&self, command: Command) {
        // 线程只会在退出时断开, 这里失败说明窗口马上要关了, 不必打扰用户
        let _ = self.commands.send(command);
    }

    /// 取走当前所有待处理事件; 没有新事件时返回空.
    pub fn drain(&self) -> Vec<Event> {
        let rx = match self.events.lock() {
            Ok(rx) => rx,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }

    /// 后台线程还在吗? 不在的话调用方得自己收尾, 不然界面会一直停在"导出中".
    pub fn is_finished(&self) -> bool {
        self._thread.is_finished()
    }
}

fn run(commands: Receiver<Command>, events: Sender<Event>) {
    // 启动时顺手清理超过 3 天的旧解压缓存
    let cache_dir = crate::paths::cache_dir();
    let _ = std::fs::create_dir_all(&cache_dir);
    pbix2csv_core::cache::cleanup_expired(&cache_dir, pbix2csv_core::cache::MAX_AGE);

    let mut cache = ModelCache::new();

    while let Ok(command) = commands.recv() {
        // 线程里 panic 的话, 事件通道不会再有消息, 界面会一直停在"导出中";
        // 所以每条命令都兜住 panic, 把它变成一条失败事件发回去
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle(&mut cache, command, &events);
        }));
        if let Err(payload) = outcome {
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "未知错误".to_string());
            let _ = events.send(Event::Failed {
                stage: "导出",
                message: format!("后台线程崩溃: {message}"),
            });
        }
    }
}

fn handle(cache: &mut ModelCache, command: Command, events: &Sender<Event>) {
    match command {
        Command::Open(path) => match cache.open(&path) {
            Ok(()) => {
                let tables = cache
                    .current()
                    .map(|state| {
                        state
                            .model
                            .tables
                            .iter()
                            .filter(|t| !t.system)
                            .map(|t| TableView {
                                name: t.name.clone(),
                                rows: t.rows,
                                columns: t
                                    .columns
                                    .iter()
                                    .map(|c| ColumnView {
                                        name: c.name.clone(),
                                        ty: c.ty.label(),
                                        hidden: c.hidden,
                                    })
                                    .collect(),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let _ = events.send(Event::Opened(path, tables));
            }
            Err(message) => {
                cache.clear_current();
                let _ = events.send(Event::Failed {
                    stage: "读取",
                    message,
                });
            }
        },

        Command::Preview {
            seq,
            table,
            columns,
            limit,
            cancel,
        } => {
            let Some(state) = cache.current_mut() else {
                let _ = events.send(Event::PreviewFailed {
                    seq,
                    message: "模型还没加载好".into(),
                });
                return;
            };
            let Loaded {
                data,
                model,
                preview_cache,
                ..
            } = state;
            let abf = match Abf::parse(data.as_slice()) {
                Ok(abf) => abf,
                Err(e) => {
                    let _ = events.send(Event::PreviewFailed {
                        seq,
                        message: e.to_string(),
                    });
                    return;
                }
            };
            let Some(target) = model.tables.iter().find(|t| t.name == table) else {
                let _ = events.send(Event::PreviewFailed {
                    seq,
                    message: format!("模型里没有表 {table:?}"),
                });
                return;
            };
            let mut on_column =
                |index: usize, _columns: usize, _name: String, values: Vec<Option<String>>| {
                    let _ = events.send(Event::PreviewColumn { seq, index, values });
                };
            match preview_table_parallel(
                &abf,
                data.as_slice(),
                target,
                &columns,
                limit,
                Some(&cancel),
                preview_cache,
                &mut on_column,
            ) {
                Ok(data) => {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let _ = events.send(Event::PreviewReady {
                        seq,
                        columns: data.columns,
                        rows: data.rows,
                        total_rows: data.total_rows,
                    });
                }
                Err(e) => {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let _ = events.send(Event::PreviewFailed {
                        seq,
                        message: e.to_string(),
                    });
                }
            }
        }

        Command::Export {
            table,
            columns,
            out,
            cancel,
            limit,
            verify,
            format,
            csv,
        } => {
            let Some(state) = cache.current() else {
                let _ = events.send(Event::Failed {
                    stage: "导出",
                    message: "模型还没加载好".into(),
                });
                return;
            };

            match export(
                state, &table, columns, &out, cancel, limit, verify, format, csv, events,
            ) {
                Ok(summary) => {
                    let _ = events.send(Event::Exported(summary));
                }
                Err(message) => {
                    let _ = events.send(Event::Failed {
                        stage: "导出",
                        message,
                    });
                }
            }
        }
    }
}

fn open(path: &PathBuf) -> Result<Loaded, String> {
    let data = load_abf_cached(path, MEMORY_LIMIT, &crate::paths::cache_dir())
        .map_err(|e| e.to_string())?;
    let abf = Abf::parse(data.as_slice()).map_err(|e| e.to_string())?;

    let entry = abf
        .find("metadata.sqlitedb")
        .into_iter()
        .next()
        .ok_or_else(|| "这个文件里没有 metadata.sqlitedb".to_string())?;

    let bytes = abf.read(data.as_slice(), entry).map_err(|e| e.to_string())?;
    let model = Model::open(bytes).map_err(|e| e.to_string())?;

    Ok(Loaded {
        path: path.clone(),
        data,
        model,
        preview_cache: PreviewCache::default(),
    })
}

/// 本地时间, 形如 `2026-12-16 21:30:05`, 写进 manifest 的 exported_at.
fn local_timestamp() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: GetLocalTime 只写一个调用方提供的 SYSTEMTIME, 没有别的副作用.
        let t = unsafe { GetLocalTime() };
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
    }
    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        let rem = secs % 86_400;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = if m <= 2 { y + 1 } else { y };
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
            rem / 3600,
            (rem % 3600) / 60,
            rem % 60
        )
    }
}

fn export(
    state: &Loaded,
    table: &str,
    columns: Vec<String>,
    out: &PathBuf,
    cancel: Arc<AtomicBool>,
    limit: Option<u64>,
    verify: bool,
    format: ExportFormat,
    csv: CsvOptions,
    events: &Sender<Event>,
) -> Result<ExportSummary, String> {
    let abf = Abf::parse(state.data.as_slice()).map_err(|e| e.to_string())?;

    let target = state
        .model
        .tables
        .iter()
        .find(|t| t.name == table)
        .ok_or_else(|| format!("模型里没有表 {table:?}"))?;

    // 进度条的分母要跟实际上限一致, 否则设了上限就永远到不了 100%
    let total = match limit {
        Some(n) => target.rows.min(n),
        None => target.rows,
    };

    let started = Instant::now();
    let mut progress = |event: ExportProgress| {
        let event = match event {
            ExportProgress::Preparing {
                column,
                columns,
                name,
            } => Event::Preparing {
                column,
                columns,
                name,
            },
            ExportProgress::Writing {
                rows,
                segment,
                segments,
            } => Event::Progress {
                rows,
                total,
                segment,
                segments,
            },
        };
        let _ = events.send(event);
    };

    let manifest_columns = columns.clone();
    let csv_for_manifest = csv.clone();
    let options = ExportOptions {
        columns: Some(columns),
        limit,
        include_hidden: true,
        cancel: Some(cancel),
        csv,
    };

    let stats = match format {
        ExportFormat::Csv => {
            let file = std::fs::File::create(out)
                .map_err(|e| format!("创建 {} 失败: {e}", out.display()))?;
            let writer = std::io::BufWriter::with_capacity(4 << 20, file);
            export_table(
                &abf,
                state.data.as_slice(),
                target,
                &options,
                writer,
                &mut progress,
            )
            .map_err(|e| e.to_string())?
        }
        ExportFormat::Parquet => export_parquet_table(
            &abf,
            state.data.as_slice(),
            target,
            &options,
            out,
            &mut progress,
        )
        .map_err(|e| e.to_string())?,
    };

    let mut verified = false;

    if !stats.cancelled && verify {
        let export_elapsed = started.elapsed();
        // 不限行数时, 导出统计的行数还应与 metadata 里的表行数一致
        if limit.is_none() && stats.rows != target.rows {
            let _ = std::fs::remove_file(out);
            return Err(format!(
                "校验失败: 导出 {} 行, 模型记录 {} 行, 已删除输出文件",
                stats.rows, target.rows
            ));
        }

        // 进度最多 120ms 报一次, 别把事件通道塞满
        let mut last_emit = Instant::now() - Duration::from_millis(500);
        let mut on_verify_progress = |read: u64, total_bytes: u64| {
            if read >= total_bytes || last_emit.elapsed() >= Duration::from_millis(120) {
                last_emit = Instant::now();
                let _ = events.send(Event::Verifying {
                    bytes: read,
                    total: total_bytes,
                });
            }
        };

        let report = match format {
            // CSV: 重新按 RFC 4180 解析一遍, 核对每行列数与总行数, 同时算 sha256
            ExportFormat::Csv => verify_csv_file(
                out,
                csv_for_manifest.delimiter,
                manifest_columns.len(),
                stats.rows,
                &mut on_verify_progress,
            ),
            // Parquet: 读文件尾元数据核对行列, 再算 sha256
            ExportFormat::Parquet => verify_parquet_file(
                out,
                manifest_columns.len(),
                stats.rows,
                &mut on_verify_progress,
            ),
        };
        let report = match report {
            Ok(report) => report,
            Err(err) => {
                let _ = std::fs::remove_file(out);
                return Err(format!("{err}，已删除输出文件"));
            }
        };

        let dir = crate::paths::ensure_data_dir()
            .map_err(|err| format!("校验通过, 但建 data 目录失败: {err}"))?;
        let stem = out
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "export".to_string());
        let manifest_path = dir.join(format!("{stem}.manifest.json"));
        let exported_at = local_timestamp();
        let mut document = serde_json::json!({
            "tool": "pbix2csv",
            "version": env!("CARGO_PKG_VERSION"),
            "exported_at": exported_at,
            "verified": true,
            "format": format.as_str(),
            "source_pbix": state.path.display().to_string(),
            "table": table,
            "output": out.display().to_string(),
            "columns": manifest_columns,
            "column_count": manifest_columns.len(),
            "rows": stats.rows,
            "table_rows": target.rows,
            "limit": limit,
            "bytes": report.bytes,
            "sha256": report.sha256,
            "elapsed_ms": export_elapsed.as_millis() as u64,
            "verify": {
                "rows": report.rows,
                "columns": report.columns,
                "sha256": report.sha256,
            }
        });
        if format == ExportFormat::Csv {
            document["csv_options"] = serde_json::json!({
                "delimiter": (csv_for_manifest.delimiter as char).to_string(),
                "quote_all": csv_for_manifest.quote_all,
                "quote_to": csv_for_manifest.quote_to.map(|ch| ch.to_string()),
                "crlf": csv_for_manifest.crlf,
                "sanitize": match csv_for_manifest.sanitize {
                    Sanitize::None => "none",
                    Sanitize::Space => "space",
                },
                "null_text": csv_for_manifest.null_text,
            });
        }
        let text = serde_json::to_string_pretty(&document)
            .map_err(|err| format!("校验通过, 但序列化校验文件失败: {err}"))?;
        std::fs::write(&manifest_path, text)
            .map_err(|err| format!("校验通过, 但写校验文件失败: {err}"))?;
        verified = true;
    }

    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);

    Ok(ExportSummary {
        rows: stats.rows,
        bytes,
        elapsed: started.elapsed(),
        out: out.clone(),
        cancelled: stats.cancelled,
        verified,
    })
}
