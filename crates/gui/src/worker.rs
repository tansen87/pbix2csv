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
use pbix2csv_core::csv::CsvOptions;
use pbix2csv_core::export::{export_table, ExportOptions, ExportProgress};
use pbix2csv_core::metadata::Model;
use pbix2csv_core::xpress9::{load_abf, AbfData};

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
}

pub enum Command {
    Open(PathBuf),
    Export {
        table: String,
        columns: Vec<String>,
        out: PathBuf,
        cancel: Arc<AtomicBool>,
        /// 最多导多少行; None 表示不限
        limit: Option<u64>,
        csv: CsvOptions,
    },
}

pub enum Event {
    Opened(Vec<TableView>),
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
    Failed { stage: &'static str, message: String },
}

pub struct Worker {
    commands: Sender<Command>,
    events: Arc<Mutex<Receiver<Event>>>,
    _thread: thread::JoinHandle<()>,
}

struct Loaded {
    data: AbfData,
    model: Model,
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
    let mut loaded: Option<Loaded> = None;

    while let Ok(command) = commands.recv() {
        // 线程里 panic 的话, 事件通道不会再有消息, 界面会一直停在"导出中";
        // 所以每条命令都兜住 panic, 把它变成一条失败事件发回去
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle(&mut loaded, command, &events);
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

fn handle(loaded: &mut Option<Loaded>, command: Command, events: &Sender<Event>) {
    match command {
        Command::Open(path) => match open(&path) {
            Ok(state) => {
                let tables = state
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
                    .collect::<Vec<_>>();
                *loaded = Some(state);
                let _ = events.send(Event::Opened(tables));
            }
            Err(message) => {
                *loaded = None;
                let _ = events.send(Event::Failed {
                    stage: "读取",
                    message,
                });
            }
        },

        Command::Export {
            table,
            columns,
            out,
            cancel,
            limit,
            csv,
        } => {
            let Some(state) = loaded.as_ref() else {
                let _ = events.send(Event::Failed {
                    stage: "导出",
                    message: "模型还没加载好".into(),
                });
                return;
            };

            match export(state, &table, columns, &out, cancel, limit, csv, events) {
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
    let data = load_abf(path, MEMORY_LIMIT).map_err(|e| e.to_string())?;
    let abf = Abf::parse(data.as_slice()).map_err(|e| e.to_string())?;

    let entry = abf
        .find("metadata.sqlitedb")
        .into_iter()
        .next()
        .ok_or_else(|| "这个文件里没有 metadata.sqlitedb".to_string())?;

    let bytes = abf.read(data.as_slice(), entry).map_err(|e| e.to_string())?;
    let model = Model::open(bytes).map_err(|e| e.to_string())?;

    Ok(Loaded { data, model })
}

fn export(
    state: &Loaded,
    table: &str,
    columns: Vec<String>,
    out: &PathBuf,
    cancel: Arc<AtomicBool>,
    limit: Option<u64>,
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

    let file = std::fs::File::create(out).map_err(|e| format!("创建 {} 失败: {e}", out.display()))?;
    let writer = std::io::BufWriter::with_capacity(4 << 20, file);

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

    let options = ExportOptions {
        columns: Some(columns),
        limit,
        include_hidden: true,
        cancel: Some(cancel),
        csv,
    };

    let stats = export_table(
        &abf,
        state.data.as_slice(),
        target,
        &options,
        writer,
        &mut progress,
    )
    .map_err(|e| e.to_string())?;

    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);

    Ok(ExportSummary {
        rows: stats.rows,
        bytes,
        elapsed: started.elapsed(),
        out: out.clone(),
        cancelled: stats.cancelled,
    })
}