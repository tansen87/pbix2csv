use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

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

    /// 把表流式导出成 CSV 或 Parquet, 支持多表 / 批量文件 / 校验与 manifest
    Export {
        /// 输入 .pbix(可多个), 也可以是包含 .pbix 的目录
        #[arg(required = true, num_args = 1..)]
        files: Vec<PathBuf>,
        /// 导出一张指定的表(与 --tables 二选一)
        #[arg(long)]
        table: Option<String>,
        /// 导出多张表: all 或逗号分隔的表名(与 --table 二选一)
        #[arg(long)]
        tables: Option<String>,
        /// 单表导出是输出文件路径; 多表或批量导出是输出目录
        #[arg(short, long)]
        out: PathBuf,
        /// 只导这些列(逗号分隔, 仅单表模式)
        #[arg(long)]
        columns: Option<String>,
        /// 最多导多少行
        #[arg(long)]
        limit: Option<u64>,
        /// 导出格式: csv(默认) 或 parquet
        #[arg(long, default_value = "csv")]
        format: String,
        /// 多表 / 批量导出时的文件名前缀
        #[arg(long, default_value = "p2c_")]
        prefix: String,
        /// 导出后重读文件校验, 并在输出文件旁写 manifest
        #[arg(long)]
        verify: bool,
        /// 目录输入时递归查找子目录里的 .pbix
        #[arg(long)]
        recursive: bool,
        /// 不复用解压缓存
        #[arg(long)]
        no_cache: bool,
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
            files,
            table,
            tables,
            out,
            columns,
            limit,
            format,
            prefix,
            verify,
            recursive,
            no_cache,
            delimiter,
            quote,
            eol,
            sanitize,
            null_text,
            quote_to,
            exclude_hidden,
        } => run_export(ExportConfig {
            files,
            table,
            tables,
            out,
            columns,
            limit,
            format,
            prefix,
            verify,
            recursive,
            no_cache,
            delimiter,
            quote,
            eol,
            sanitize,
            null_text,
            quote_to,
            exclude_hidden,
        }),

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

struct ExportConfig {
    files: Vec<PathBuf>,
    table: Option<String>,
    tables: Option<String>,
    out: PathBuf,
    columns: Option<String>,
    limit: Option<u64>,
    format: String,
    prefix: String,
    verify: bool,
    recursive: bool,
    no_cache: bool,
    delimiter: String,
    quote: String,
    eol: String,
    sanitize: String,
    null_text: String,
    quote_to: String,
    exclude_hidden: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Csv,
    Parquet,
}

impl OutputFormat {
    fn parse(text: &str) -> Result<Self, String> {
        match text.to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "parquet" => Ok(Self::Parquet),
            other => Err(format!("不支持的导出格式 {other:?}, 只能是 csv 或 parquet")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Parquet => "parquet",
        }
    }

    fn extension(self) -> &'static str {
        self.as_str()
    }
}

fn run_export(cfg: ExportConfig) -> Result<(), Box<dyn std::error::Error>> {
    if cfg.table.is_some() == cfg.tables.is_some() {
        return Err("必须且只能指定 --table 或 --tables 之一".into());
    }
    if cfg.table.is_none() && cfg.columns.is_some() {
        return Err("--columns 只能和 --table 一起使用".into());
    }

    let format = OutputFormat::parse(&cfg.format)?;
    let csv_opts = parse_csv_options(&cfg)?;
    let single = cfg.table.is_some();

    if single && (cfg.files.len() != 1 || !cfg.files[0].is_file()) {
        return Err("--table 单表模式只能指定一个 .pbix 文件; 多表或批量导出请用 --tables".into());
    }

    let targets = collect_pbix_files(&cfg.files, cfg.recursive)?;
    if targets.is_empty() {
        return Err("没有找到 .pbix 文件".into());
    }
    let multi_file = targets.len() > 1;

    if !single {
        std::fs::create_dir_all(&cfg.out)
            .map_err(|e| format!("创建输出目录 {} 失败: {e}", cfg.out.display()))?;
    }

    let cache_dir = cli_cache_dir();
    let mut used_dirs: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut succeeded = 0usize;
    let mut total_rows = 0u64;
    let mut total_bytes = 0u64;

    for pbix in &targets {
        let (data, model) = match load_pbix(pbix, cfg.no_cache, &cache_dir) {
            Ok(loaded) => loaded,
            Err(err) => {
                let msg = format!("{}: {err}", pbix.display());
                if single {
                    return Err(msg.into());
                }
                eprintln!("失败  {msg}");
                failures.push(msg);
                continue;
            }
        };
        let abf = match pbix2csv_core::abf::Abf::parse(data.as_slice()) {
            Ok(abf) => abf,
            Err(err) => {
                let msg = format!("{}: {err}", pbix.display());
                if single {
                    return Err(msg.into());
                }
                eprintln!("失败  {msg}");
                failures.push(msg);
                continue;
            }
        };
        let requested = match resolve_tables(&model, &cfg) {
            Ok(names) => names,
            Err(err) => {
                let msg = format!("{}: {err}", pbix.display());
                if single {
                    return Err(msg.into());
                }
                eprintln!("失败  {msg}");
                failures.push(msg);
                continue;
            }
        };

        // 多文件批量导出时每个 pbix 放一个子目录, 避免不同文件里的同名表互相覆盖.
        let file_dir = if single {
            None
        } else if multi_file {
            let stem = pbix
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("pbix");
            let base = safe_component(stem);
            let mut dir_name = base.clone();
            let mut n = 2;
            while used_dirs.iter().any(|d| d == &dir_name.to_lowercase()) {
                dir_name = format!("{base}-{n}");
                n += 1;
            }
            used_dirs.push(dir_name.to_lowercase());
            let dir = cfg.out.join(&dir_name);
            if let Err(err) = std::fs::create_dir_all(&dir) {
                let msg = format!("{}: 创建目录 {} 失败: {err}", pbix.display(), dir.display());
                if single {
                    return Err(msg.into());
                }
                eprintln!("失败  {msg}");
                failures.push(msg);
                continue;
            }
            Some(dir)
        } else {
            Some(cfg.out.clone())
        };

        let columns_vec: Option<Vec<String>> = cfg.columns.as_ref().map(|text| {
            text.split(',')
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect()
        });

        for name in &requested {
            let Some(table) = model.tables.iter().find(|t| &t.name == name) else {
                let msg = format!("{}: 模型里没有表 {name:?}", pbix.display());
                if single {
                    return Err(msg.into());
                }
                eprintln!("失败  {msg}");
                failures.push(msg);
                continue;
            };
            let out = if let Some(dir) = &file_dir {
                dir.join(format!(
                    "{}{}.{}",
                    safe_prefix(&cfg.prefix),
                    safe_component(&table.name),
                    format.extension()
                ))
            } else {
                cfg.out.clone()
            };

            match export_one_table(
                pbix,
                &abf,
                data.as_slice(),
                table,
                &out,
                format,
                columns_vec.as_deref(),
                cfg.limit,
                !cfg.exclude_hidden,
                &csv_opts,
                cfg.verify,
            ) {
                Ok((rows, bytes)) => {
                    succeeded += 1;
                    total_rows += rows;
                    total_bytes += bytes;
                }
                Err(err) => {
                    let msg = if multi_file || requested.len() > 1 {
                        format!("{} · {}: {err}", pbix.display(), table.name)
                    } else {
                        format!("{}: {err}", table.name)
                    };
                    if single {
                        return Err(msg.into());
                    }
                    eprintln!("失败  {msg}");
                    failures.push(msg);
                }
            }
        }
    }

    if failures.is_empty() {
        if !single {
            println!(
                "完成    成功 {succeeded} 张表, 合计 {total_rows} 行, {}",
                human_bytes(total_bytes)
            );
        }
        Ok(())
    } else {
        Err(format!(
            "{} 项失败, 其余已导出: {}",
            failures.len(),
            failures.join("; ")
        )
        .into())
    }
}

fn load_pbix(
    pbix: &Path,
    no_cache: bool,
    cache_dir: &Path,
) -> Result<(pbix2csv_core::xpress9::AbfData, pbix2csv_core::metadata::Model), String> {
    let data = if no_cache {
        pbix2csv_core::xpress9::load_abf(pbix, MEMORY_LIMIT)
    } else {
        pbix2csv_core::xpress9::load_abf_cached(pbix, MEMORY_LIMIT, cache_dir)
    }
    .map_err(|e| e.to_string())?;

    let model = {
        let abf = pbix2csv_core::abf::Abf::parse(data.as_slice()).map_err(|e| e.to_string())?;
        let entry = abf
            .find("metadata.sqlitedb")
            .into_iter()
            .next()
            .ok_or_else(|| "ABF 里没有 metadata.sqlitedb".to_string())?;
        let bytes = abf
            .read(data.as_slice(), entry)
            .map_err(|e| e.to_string())?;
        pbix2csv_core::metadata::Model::open(bytes).map_err(|e| e.to_string())?
    };
    Ok((data, model))
}

fn resolve_tables(
    model: &pbix2csv_core::metadata::Model,
    cfg: &ExportConfig,
) -> Result<Vec<String>, String> {
    if let Some(name) = &cfg.table {
        if !model.tables.iter().any(|t| &t.name == name) {
            return Err(format!("模型里没有表 {name:?}"));
        }
        return Ok(vec![name.clone()]);
    }
    let spec = cfg.tables.as_deref().unwrap_or("").trim();
    if spec.eq_ignore_ascii_case("all") {
        let names: Vec<String> = model
            .tables
            .iter()
            .filter(|t| !t.system)
            .map(|t| t.name.clone())
            .collect();
        if names.is_empty() {
            return Err("模型里没有可导出的用户表".into());
        }
        return Ok(names);
    }
    let requested: Vec<String> = spec
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if requested.is_empty() {
        return Err("--tables 不能为空, 用法: --tables all 或 --tables 表1,表2".into());
    }
    let missing: Vec<String> = requested
        .iter()
        .filter(|n| !model.tables.iter().any(|t| &t.name == *n))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(format!("模型里没有表: {}", missing.join(", ")));
    }
    let mut unique = Vec::new();
    for name in requested {
        if !unique.contains(&name) {
            unique.push(name);
        }
    }
    Ok(unique)
}

#[allow(clippy::too_many_arguments)]
fn export_one_table(
    pbix: &Path,
    abf: &pbix2csv_core::abf::Abf,
    data: &[u8],
    table: &pbix2csv_core::metadata::TableInfo,
    out: &Path,
    format: OutputFormat,
    columns: Option<&[String]>,
    limit: Option<u64>,
    include_hidden: bool,
    csv: &pbix2csv_core::csv::CsvOptions,
    verify: bool,
) -> Result<(u64, u64), String> {
    use pbix2csv_core::csv::Sanitize;
    use pbix2csv_core::export::{export_table, ExportOptions, ExportProgress};
    use pbix2csv_core::parquet_export::export_parquet_table;
    use pbix2csv_core::verify::{verify_csv_file, verify_parquet_file};

    let columns_owned = columns.map(|cols| cols.to_vec());
    let manifest_columns: Vec<String> = table
        .columns
        .iter()
        .filter(|col| include_hidden || !col.hidden)
        .filter(|col| match columns {
            Some(names) => names.iter().any(|n| n == &col.name),
            None => true,
        })
        .map(|col| col.name.clone())
        .collect();

    let opts = ExportOptions {
        columns: columns_owned,
        limit,
        include_hidden,
        cancel: None,
        csv: csv.clone(),
    };

    let started = Instant::now();
    let mut last_print = Instant::now();
    let mut bytes: u64;

    let stats = match format {
        OutputFormat::Csv => {
            let handle = std::fs::File::create(out)
                .map_err(|e| format!("创建 {} 失败: {e}", out.display()))?;
            let writer = std::io::BufWriter::with_capacity(4 << 20, handle);
            let mut counter = Counting::new(writer);
            let bytes_handle = counter.handle();
            let mut progress = |event: ExportProgress| {
                print_export_progress(
                    &table.name,
                    event,
                    started,
                    &mut last_print,
                    Some(bytes_handle.get()),
                );
            };
            let stats = export_table(abf, data, table, &opts, &mut counter, &mut progress)
                .map_err(|e| e.to_string())?;
            counter
                .flush()
                .map_err(|e| format!("写入 {} 失败: {e}", out.display()))?;
            bytes = bytes_handle.get();
            stats
        }
        OutputFormat::Parquet => {
            let mut progress = |event: ExportProgress| {
                print_export_progress(&table.name, event, started, &mut last_print, None);
            };
            let stats = export_parquet_table(abf, data, table, &opts, out, &mut progress)
                .map_err(|e| e.to_string())?;
            bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
            stats
        }
    };
    let export_elapsed = started.elapsed();

    if verify {
        if limit.is_none() && stats.rows != table.rows {
            let _ = std::fs::remove_file(out);
            return Err(format!(
                "校验失败: 导出 {} 行, 模型记录 {} 行, 已删除输出文件",
                stats.rows, table.rows
            ));
        }

        let mut last_emit = Instant::now() - Duration::from_millis(500);
        let mut on_verify_progress = |read: u64, total: u64| {
            if read >= total || last_emit.elapsed() >= Duration::from_millis(1000) {
                last_emit = Instant::now();
                let percent = if total > 0 {
                    read as f64 * 100.0 / total as f64
                } else {
                    100.0
                };
                eprintln!(
                    "  [{}] 校验  {} / {}  {:.0}%",
                    table.name,
                    human_bytes(read),
                    human_bytes(total),
                    percent
                );
            }
        };
        let report = match format {
            OutputFormat::Csv => verify_csv_file(
                out,
                csv.delimiter,
                manifest_columns.len(),
                stats.rows,
                &mut on_verify_progress,
            ),
            OutputFormat::Parquet => verify_parquet_file(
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
                return Err(format!("{err}, 已删除输出文件"));
            }
        };

        let manifest_path = manifest_path_for(out);
        let exported_at = local_timestamp();
        let text = build_manifest(
            &exported_at,
            format,
            pbix,
            table,
            out,
            &manifest_columns,
            stats.rows,
            limit,
            &report,
            export_elapsed.as_millis() as u64,
            csv,
        );
        std::fs::write(&manifest_path, text)
            .map_err(|e| format!("校验通过, 但写 manifest 失败: {e}"))?;
        bytes = report.bytes;
        println!("  校验    通过  sha256 {}", report.sha256);
        println!("  校验文件  {}", manifest_path.display());
    } else {
        println!("  校验    未开启(--verify)");
    }

    println!("已导出  {}", out.display());
    println!("  表      {}", table.name);
    println!("  格式    {}", format.as_str());
    println!("  行数    {}", stats.rows);
    println!("  体积    {}({} 字节)", human_bytes(bytes), bytes);
    println!("  段数    {}", stats.segments);
    println!("  建流    {:?}(读字典 / idfmeta)", stats.build_elapsed);
    println!(
        "  导出    {:?}({:>8.0} 行/秒)",
        export_elapsed,
        stats.rows as f64 / export_elapsed.as_secs_f64().max(0.001)
    );
    if format == OutputFormat::Csv && matches!(csv.sanitize, Sanitize::Space) {
        eprintln!("注意: 已开启 sanitize=space, CR/LF/TAB 被替换为空格, 不是无损导出");
    }
    Ok((stats.rows, bytes))
}

fn print_export_progress(
    table: &str,
    event: pbix2csv_core::export::ExportProgress,
    started: Instant,
    last_print: &mut Instant,
    bytes: Option<u64>,
) {
    match event {
        pbix2csv_core::export::ExportProgress::Preparing {
            column,
            columns,
            name,
        } => {
            eprintln!("  [{table}] 准备第 {column}/{columns} 列 {name}(读字典)");
        }
        pbix2csv_core::export::ExportProgress::Writing { rows, segment, .. } => {
            if last_print.elapsed() >= Duration::from_millis(1000) {
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let size = bytes
                    .map(|b| format!("   {:>7.1} MB", b as f64 / 1024.0 / 1024.0))
                    .unwrap_or_default();
                eprintln!(
                    "  [{table}] {rows:>12} 行  段 {segment}   {:>8.0} 行/秒{size}",
                    rows as f64 / secs
                );
                *last_print = Instant::now();
            }
        }
    }
}

fn parse_csv_options(cfg: &ExportConfig) -> Result<pbix2csv_core::csv::CsvOptions, String> {
    use pbix2csv_core::csv::{CsvOptions, Sanitize};
    let delimiter = match cfg.delimiter.as_str() {
        "," => b',',
        "|" => b'|',
        ";" => b';',
        "^" => b'^',
        other => return Err(format!("不支持的分隔符 {other:?}, 只能是 , | ; ^")),
    };
    let quote_all = match cfg.quote.as_str() {
        "all" => true,
        "minimal" => false,
        other => return Err(format!("不支持的引号策略 {other:?}, 只能是 minimal 或 all")),
    };
    let crlf = match cfg.eol.as_str() {
        "crlf" => true,
        "lf" => false,
        other => return Err(format!("不支持的换行方式 {other:?}, 只能是 crlf 或 lf")),
    };
    let sanitize = match cfg.sanitize.as_str() {
        "space" => Sanitize::Space,
        "none" => Sanitize::None,
        other => return Err(format!("不支持的 sanitize {other:?}, 只能是 space 或 none")),
    };
    let quote_to = match cfg.quote_to.as_str() {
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
    Ok(CsvOptions {
        delimiter,
        quote_all,
        crlf,
        sanitize,
        null_text: cfg.null_text.clone(),
        quote_to,
    })
}

fn collect_pbix_files(inputs: &[PathBuf], recursive: bool) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for path in inputs {
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("找不到 {}: {e}", path.display()))?;
        if meta.is_dir() {
            collect_pbix_dir(path, recursive, &mut out)?;
        } else {
            let is_pbix = path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("pbix"))
                .unwrap_or(false);
            if !is_pbix {
                return Err(format!("不是 .pbix 文件: {}", path.display()));
            }
            out.push(path.clone());
        }
    }
    Ok(out)
}

fn collect_pbix_dir(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("读取目录 {} 失败: {e}", dir.display()))?;
    let mut items: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    items.sort();
    for path in items {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if recursive {
                collect_pbix_dir(&path, true, out)?;
            }
        } else if path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("pbix"))
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
    Ok(())
}

fn safe_component(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| {
            if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "table".to_string()
    } else {
        trimmed
    }
}

fn safe_prefix(prefix: &str) -> String {
    let cleaned: String = prefix
        .chars()
        .filter(|ch| {
            !matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                && !ch.is_control()
        })
        .collect();
    if cleaned.trim().is_empty() {
        "p2c_".to_string()
    } else {
        cleaned
    }
}

fn manifest_path_for(out: &Path) -> PathBuf {
    let stem = out
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "export".to_string());
    out.with_file_name(format!("{stem}.manifest.json"))
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_opt_u64(value: Option<u64>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => "null".to_string(),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_manifest(
    exported_at: &str,
    format: OutputFormat,
    pbix: &Path,
    table: &pbix2csv_core::metadata::TableInfo,
    out: &Path,
    columns: &[String],
    rows: u64,
    limit: Option<u64>,
    report: &pbix2csv_core::verify::VerifyReport,
    elapsed_ms: u64,
    csv: &pbix2csv_core::csv::CsvOptions,
) -> String {
    use pbix2csv_core::csv::Sanitize;
    let columns_json = columns
        .iter()
        .map(|name| json_string(name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = String::new();
    text.push_str("{\n");
    text.push_str(&format!("  \"tool\": {},\n", json_string("pbix2csv")));
    text.push_str(&format!(
        "  \"version\": {},\n",
        json_string(env!("CARGO_PKG_VERSION"))
    ));
    text.push_str(&format!(
        "  \"exported_at\": {},\n",
        json_string(exported_at)
    ));
    text.push_str("  \"verified\": true,\n");
    text.push_str(&format!(
        "  \"format\": {},\n",
        json_string(format.as_str())
    ));
    text.push_str(&format!(
        "  \"source_pbix\": {},\n",
        json_string(&pbix.display().to_string())
    ));
    text.push_str(&format!("  \"table\": {},\n", json_string(&table.name)));
    text.push_str(&format!(
        "  \"output\": {},\n",
        json_string(&out.display().to_string())
    ));
    text.push_str(&format!("  \"columns\": [{columns_json}],\n"));
    text.push_str(&format!("  \"column_count\": {},\n", columns.len()));
    text.push_str(&format!("  \"rows\": {rows},\n"));
    text.push_str(&format!("  \"table_rows\": {},\n", table.rows));
    text.push_str(&format!("  \"limit\": {},\n", json_opt_u64(limit)));
    text.push_str(&format!("  \"bytes\": {},\n", report.bytes));
    text.push_str(&format!("  \"sha256\": {},\n", json_string(&report.sha256)));
    text.push_str(&format!("  \"elapsed_ms\": {elapsed_ms},\n"));
    text.push_str("  \"verify\": {\n");
    text.push_str(&format!("    \"rows\": {},\n", report.rows));
    text.push_str(&format!("    \"columns\": {},\n", report.columns));
    text.push_str(&format!(
        "    \"sha256\": {}\n",
        json_string(&report.sha256)
    ));
    if format == OutputFormat::Csv {
        text.push_str("  },\n");
        text.push_str("  \"csv_options\": {\n");
        text.push_str(&format!(
            "    \"delimiter\": {},\n",
            json_string(&(csv.delimiter as char).to_string())
        ));
        text.push_str(&format!("    \"quote_all\": {},\n", csv.quote_all));
        text.push_str(&format!(
            "    \"quote_to\": {},\n",
            match csv.quote_to {
                Some(ch) => json_string(&ch.to_string()),
                None => "null".to_string(),
            }
        ));
        text.push_str(&format!("    \"crlf\": {},\n", csv.crlf));
        text.push_str(&format!(
            "    \"sanitize\": {},\n",
            json_string(match csv.sanitize {
                Sanitize::None => "none",
                Sanitize::Space => "space",
            })
        ));
        text.push_str(&format!(
            "    \"null_text\": {}\n",
            json_string(&csv.null_text)
        ));
        text.push_str("  }\n");
    } else {
        text.push_str("  }\n");
    }
    text.push_str("}\n");
    text
}

fn cli_cache_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("cache")))
        .unwrap_or_else(|| PathBuf::from("cache"))
}

/// 本地时间, 形如 `2026-12-16 21:30:05`, 写进 manifest 的 exported_at.
fn local_timestamp() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTime);
        }
        let mut t = SystemTime {
            year: 0,
            month: 0,
            day_of_week: 0,
            day: 0,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        // SAFETY: GetLocalTime 只写一个调用方提供的 SYSTEMTIME, 没有别的副作用.
        unsafe { GetLocalTime(&mut t) };
        return format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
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
