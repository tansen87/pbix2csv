use std::cell::Cell;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Instant;

use clap::{Parser, Subcommand};

/// 小于这个体积的 PBIX 解压到内存, 超过就落临时文件 + mmap
const MEMORY_LIMIT: u64 = 256 * 1024 * 1024;

#[derive(Parser)]
#[command(name = "pbix2csv", version, about = "直读 .pbix 导出 CSV")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 打印容器结构(ZIP 条目、DataModel 形态、XPress9 chunk)
    Probe { file: PathBuf },

    /// 把 DataModel 解压成 ABF 备份流
    Extract {
        file: PathBuf,
        /// 输出路径, 默认与 pbix 同名的 .abf
        out: Option<PathBuf>,
    },

    /// 解析 ABF 备份清单, 可把指定文件导出来
    Abf {
        file: PathBuf,
        /// 只导出路径包含该子串的文件, 例如 metadata.sqlitedb
        #[arg(long)]
        extract: Option<String>,
        /// 导出目录, 默认 <pbix>.abf.d
        #[arg(short, long)]
        out: Option<PathBuf>,
    },

    /// 列出模型里的表与列
    List {
        file: PathBuf,
        /// 连内部表(H$...)一起列
        #[arg(long)]
        all: bool,
        /// 显示存储文件(.dictionary / .idf / .idfmeta)
        #[arg(long)]
        files: bool,
    },

    /// 把一张表流式导出成 CSV
    Export {
        file: PathBuf,
        #[arg(long)]
        table: String,
        #[arg(short, long)]
        out: PathBuf,
        /// 只导这些列(逗号分隔)
        #[arg(long)]
        columns: Option<String>,
        /// 最多导多少行
        #[arg(long)]
        limit: Option<u64>,
        /// 分隔符: ,(默认) / | / ; / ^
        #[arg(long, default_value = ",")]
        delimiter: String,
        /// 引号策略: minimal(默认)或 all
        #[arg(long, default_value = "minimal")]
        quote: String,
        /// 换行: crlf(默认)或 lf
        #[arg(long, default_value = "crlf")]
        eol: String,
        /// 把 CR/LF/TAB 换成空格: space(默认)或 none
        #[arg(long, default_value = "space")]
        sanitize: String,
        /// 空值写成什么文本
        #[arg(long, default_value = "")]
        null_text: String,
        /// 字段内的双引号换成这个字符, 默认 `_`; 写 none 表示按 RFC 4180 双写成 ""
        #[arg(long, default_value = "_")]
        quote_to: String,
        /// 不导出隐藏列(默认包含隐藏列, 与 GUI 一致)
        #[arg(long)]
        exclude_hidden: bool,
    },

    /// 解一列的值(S4:目前只支持无字典的数值列)
    Col {
        file: PathBuf,
        #[arg(long)]
        table: String,
        #[arg(long)]
        column: String,
        /// 只打印前 N 个值
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// 把整列写到文件(每行一个值,便于和源数据比对)
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// 打印解析细节
        #[arg(long)]
        debug: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("错误: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Probe { file } => {
            let report = pbix2csv_core::probe::probe(&file)?;
            print!("{}", report.render());
            Ok(())
        }

        Command::Extract { file, out } => {
            let out = out.unwrap_or_else(|| file.with_extension("abf"));
            let started = Instant::now();

            let handle = std::fs::File::create(&out)?;
            let mut writer = std::io::BufWriter::with_capacity(1 << 20, handle);
            let stats = pbix2csv_core::xpress9::decompress_into(&file, &mut writer)?;
            writer.flush()?;

            println!("已解压  {}", out.display());
            println!(
                "  字节数   {}({} 字节)",
                human_bytes(stats.bytes),
                stats.bytes
            );
            println!(
                "  chunk    {} 个{}",
                stats.chunks,
                if stats.groups > 0 {
                    format!(", {} 个 group", stats.groups)
                } else {
                    String::new()
                }
            );
            println!("  耗时     {:?}", started.elapsed());

            let head = std::fs::read(&out)?;
            let head = &head[..head.len().min(32)];
            println!("  头 32 字节  {}", hex(head));
            Ok(())
        }

        Command::Abf {
            file,
            extract,
            out,
        } => {
            let started = Instant::now();
            let data = pbix2csv_core::xpress9::load_abf(&file, MEMORY_LIMIT)?;
            println!(
                "解压     {}({} 字节, {} chunk{}, {})",
                human_bytes(data.stats.bytes),
                data.stats.bytes,
                data.stats.chunks,
                if data.stats.groups > 0 {
                    format!(", {} group", data.stats.groups)
                } else {
                    String::new()
                },
                if data.is_mapped() {
                    "临时文件 + mmap"
                } else {
                    "内存"
                }
            );

            let abf = pbix2csv_core::abf::Abf::parse(data.as_slice())?;
            let total: u64 = abf.entries.iter().map(|e| e.size).sum();
            println!("ServerRoot  {}", abf.server_root);
            println!("ObjectName  {}", abf.object_name);
            println!(
                "备份清单    {} 个文件, 合计 {}({} 字节)",
                abf.entries.len(),
                human_bytes(total),
                total
            );
            println!(
                "头部        offset_header={} data_size={} files={} encrypted={} compressed={}",
                abf.header.offset_header,
                abf.header.data_size,
                abf.header.files,
                abf.header.encryption,
                abf.header.apply_compression
            );

            for e in abf.entries.iter().take(20) {
                println!(
                    "  {:<46} {:>12}  @{}",
                    truncate(&e.path, 46),
                    human_bytes(e.size),
                    e.offset
                );
            }
            if abf.entries.len() > 20 {
                println!("  … 还有 {} 个", abf.entries.len() - 20);
            }
            println!("  总耗时    {:?}", started.elapsed());

            if let Some(needle) = extract {
                let out_dir = out.unwrap_or_else(|| {
                    let mut d = file.clone();
                    d.set_extension("abf.d");
                    d
                });
                std::fs::create_dir_all(&out_dir)?;

                let hits = abf.find(&needle);
                if hits.is_empty() {
                    eprintln!("没有路径匹配 {needle:?} 的条目");
                }
                for e in hits {
                    let bytes = abf.read(data.as_slice(), e)?;
                    let name = e.path.replace(['\\', '/'], "_");
                    let path = out_dir.join(&name);
                    std::fs::write(&path, bytes)?;
                    println!(
                        "已导出  {} → {}({}, {})",
                        e.path,
                        path.display(),
                        human_bytes(bytes.len() as u64),
                        sniff(bytes)
                    );
                }
            }
            Ok(())
        }

        Command::List { file, all, files } => {
            let started = Instant::now();
            let data = pbix2csv_core::xpress9::load_abf(&file, MEMORY_LIMIT)?;
            let abf = pbix2csv_core::abf::Abf::parse(data.as_slice())?;

            if abf.header.apply_compression {
                return Err(
                    "这个模型的 ABF 内部又用 xpress8 压缩过(ApplyCompression=true), S3 还没支持".into(),
                );
            }

            let entry = abf
                .find("metadata.sqlitedb")
                .into_iter()
                .next()
                .ok_or("ABF 里没有 metadata.sqlitedb")?;
            let bytes = abf.read(data.as_slice(), entry)?;

            let model = pbix2csv_core::metadata::Model::open(bytes)?;
            let user_tables: Vec<_> = model
                .tables
                .iter()
                .filter(|t| all || !t.system)
                .collect();

            println!(
                "模型      culture={}{}",
                if model.culture.is_empty() {
                    "?"
                } else {
                    &model.culture
                },
                if data.is_mapped() {
                    "(临时文件 + mmap)"
                } else {
                    ""
                }
            );
            println!(
                "表        {} 张{}, 合计 {} 行",
                user_tables.len(),
                if all { "(含内部表)" } else { "用户表" },
                model
                    .tables
                    .iter()
                    .filter(|t| !t.system)
                    .map(|t| t.rows)
                    .sum::<u64>()
            );

            for t in &user_tables {
                println!(
                    "  {}{}  {:>12} 行  {} 列",
                    t.name,
                    if t.system {
                        "  [内部]"
                    } else if t.hidden {
                        "  [隐藏]"
                    } else {
                        ""
                    },
                    t.rows,
                    t.columns.len()
                );
                for c in &t.columns {
                    println!(
                        "      {:<34} {:<10}{}{}",
                        truncate(&c.name, 34),
                        c.ty.label(),
                        if c.hidden { "  隐藏" } else { "" },
                        if files {
                            format!(
                                "  dict={} idf={} meta={}",
                                c.dictionary.as_deref().unwrap_or("-"),
                                c.data_files.len(),
                                c.meta_files.len()
                            )
                        } else {
                            String::new()
                        }
                    );
                }
            }

            println!("  总耗时    {:?}", started.elapsed());
            Ok(())
        }

        Command::Export {
            file,
            table,
            out,
            columns,
            limit,
            delimiter,
            quote,
            eol,
            sanitize,
            null_text,
            quote_to,
            exclude_hidden,
        } => {
            use pbix2csv_core::csv::{CsvOptions, Sanitize};
            use pbix2csv_core::export::{export_table, ExportOptions};

            let data = pbix2csv_core::xpress9::load_abf(&file, MEMORY_LIMIT)?;
            let abf = pbix2csv_core::abf::Abf::parse(data.as_slice())?;
            let entry = abf
                .find("metadata.sqlitedb")
                .into_iter()
                .next()
                .ok_or("ABF 里没有 metadata.sqlitedb")?;
            let model =
                pbix2csv_core::metadata::Model::open(abf.read(data.as_slice(), entry)?)?;

            let tbl = model
                .tables
                .iter()
                .find(|t| t.name == table)
                .ok_or_else(|| format!("模型里没有表 {table:?}"))?;

            let delimiter_byte = match delimiter.as_str() {
                "," => b',',
                "|" => b'|',
                ";" => b';',
                "^" => b'^',
                other => {
                    return Err(format!("不支持的分隔符 {other:?}, 只能是 , | ; ^").into())
                }
            };
            let quote_all = match quote.as_str() {
                "all" => true,
                "minimal" => false,
                other => {
                    return Err(format!("不支持的引号策略 {other:?}, 只能是 minimal 或 all").into())
                }
            };
            let crlf = match eol.as_str() {
                "crlf" => true,
                "lf" => false,
                other => return Err(format!("不支持的换行方式 {other:?}, 只能是 crlf 或 lf").into()),
            };
            let sanitize = match sanitize.as_str() {
                "space" => Sanitize::Space,
                "none" => Sanitize::None,
                other => {
                    return Err(format!("不支持的 sanitize {other:?}, 只能是 space 或 none").into())
                }
            };
            let quote_to = match quote_to.as_str() {
                "" | "none" | "None" | "NONE" => None,
                text => {
                    let mut chars = text.chars();
                    let ch = chars.next().unwrap();
                    if chars.next().is_some() {
                        return Err("--quote-to 只能是单个字符, 或 none".into());
                    }
                    Some(ch)
                }
            };

            let csv_opts = CsvOptions {
                delimiter: delimiter_byte,
                quote_all,
                crlf,
                sanitize,
                null_text,
                quote_to,
            };
            let opts = ExportOptions {
                columns: columns.map(|s| {
                    s.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                }),
                limit,
                include_hidden: !exclude_hidden,
                cancel: None,
                csv: csv_opts,
            };

            let handle = std::fs::File::create(&out)?;
            let writer = std::io::BufWriter::with_capacity(4 << 20, handle);
            let mut counter = Counting::new(writer);
            let bytes_handle = counter.handle();

            let started = Instant::now();
            let mut last_print = Instant::now();
            let stats = export_table(
                &abf,
                data.as_slice(),
                tbl,
                &opts,
                &mut counter,
                |event| {
                    match event {
                        pbix2csv_core::export::ExportProgress::Preparing {
                            column,
                            columns,
                            name,
                        } => {
                            eprintln!("  准备第 {column}/{columns} 列 {name}(读字典)");
                        }
                        pbix2csv_core::export::ExportProgress::Writing { rows, segment, .. } => {
                            if last_print.elapsed().as_millis() >= 1000 {
                                let secs = started.elapsed().as_secs_f64().max(0.001);
                                eprintln!(
                                    "  {rows:>12} 行  段 {segment}   {:>8.0} 行/秒   {:>7.1} MB",
                                    rows as f64 / secs,
                                    bytes_handle.get() as f64 / 1024.0 / 1024.0
                                );
                                last_print = Instant::now();
                            }
                        }
                    }
                },
            )?;
            counter.flush()?;
            let total_bytes = bytes_handle.get();

            println!("已导出  {}", out.display());
            println!("  行数    {}", stats.rows);
            println!("  体积    {}({} 字节)", human_bytes(total_bytes), total_bytes);
            println!("  段数    {}", stats.segments);
            println!("  建流    {:?}(读字典 / idfmeta)", stats.build_elapsed);
            println!(
                "  导出    {:?}({:>8.0} 行/秒)",
                stats.elapsed,
                stats.rows as f64 / stats.elapsed.as_secs_f64().max(0.001)
            );
            if matches!(opts.csv.sanitize, Sanitize::Space) {
                eprintln!("注意: 已开启 sanitize=space, CR/LF/TAB 被替换为空格, 不是无损导出");
            }
            Ok(())
        }

        Command::Col {
            file,
            table,
            column,
            limit,
            out,
            debug,
        } => {
            let started = Instant::now();
            let data = pbix2csv_core::xpress9::load_abf(&file, MEMORY_LIMIT)?;
            let abf = pbix2csv_core::abf::Abf::parse(data.as_slice())?;

            let entry = abf
                .find("metadata.sqlitedb")
                .into_iter()
                .next()
                .ok_or("ABF 里没有 metadata.sqlitedb")?;
            let model =
                pbix2csv_core::metadata::Model::open(abf.read(data.as_slice(), entry)?)?;

            let tbl = model
                .tables
                .iter()
                .find(|t| t.name == table)
                .ok_or_else(|| format!("模型里没有表 {table:?}"))?;
            let col = tbl
                .columns
                .iter()
                .find(|c| c.name == column)
                .ok_or_else(|| format!("表 {table:?} 没有列 {column:?}"))?;

            println!(
                "列        {}.{}  类型={}  base_id={}  magnitude={}  idf={} meta={}",
                table,
                column,
                col.ty.label(),
                col.base_id,
                col.magnitude,
                col.data_files.len(),
                col.meta_files.len()
            );

            let values = pbix2csv_core::column::decode_column_text(&abf, data.as_slice(), col)?;
            println!("行数      {}(期望 {})", values.len(), tbl.rows);

            if debug {
                print!(
                    "{}",
                    pbix2csv_core::column::inspect_column(&abf, data.as_slice(), col)?
                );
            }

            for (i, v) in values.iter().take(limit).enumerate() {
                println!(
                    "  [{i:>4}] {}",
                    match v {
                        Some(x) => format!("{x:?}"),
                        None => "(null)".to_string(),
                    }
                );
            }

            if let Some(out) = out {
                let mut s = String::with_capacity(values.len() * 8);
                for v in &values {
                    match v {
                        Some(x) => s.push_str(x),
                        None => {}
                    }
                    s.push('\n');
                }
                std::fs::write(&out, s)?;
                println!("已写出    {}({} 行)", out.display(), values.len());
            }

            println!("  总耗时    {:?}", started.elapsed());
            Ok(())
        }
    }
}

/// 统计写出字节数的包装器(进度里要读, 所以用 Rc<Cell> 共享).
struct Counting<W: Write> {
    inner: W,
    bytes: Rc<Cell<u64>>,
}

impl<W: Write> Counting<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            bytes: Rc::new(Cell::new(0)),
        }
    }

    fn handle(&self) -> Rc<Cell<u64>> {
        self.bytes.clone()
    }
}

impl<W: Write> Write for Counting<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes.set(self.bytes.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn sniff(bytes: &[u8]) -> String {
    if bytes.starts_with(b"SQLite format 3\0") {
        return "SQLite 3".to_string();
    }
    hex(&bytes[..bytes.len().min(16)])
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(3)).collect();
        format!("{head}...")
    }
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