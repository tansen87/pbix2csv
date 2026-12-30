//! 应用状态与业务逻辑 (CPUI 版).
//!
//! 界面在 `ui.rs` 里按即时模式绘制; 这里保留设置、更新、文件队列、导出状态机与
//! 后台 worker 的事件处理. 所有耗时操作都在 `worker` 线程, 这里只维护阶段状态.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpui::{App, Appearance, FileDialog, Ui};
use pbix2csv_core::csv::{CsvOptions, Sanitize};
use serde::{Deserialize, Serialize};

use crate::worker::{Command, Event, ExportFormat, ExportSummary, TableView, Worker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// 还没有选文件
    Empty,
    /// 正在解压 / 读模型
    Loading,
    /// 模型已就绪, 可以导出
    Ready,
    Exporting,
    Done,
}

/// 设置弹窗左栏当前选中的分类; 右栏按这个切换内容.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SettingsNav {
    #[default]
    Appearance,
    Export,
    About,
}

impl SettingsNav {
    pub(crate) fn index(self) -> usize {
        match self {
            Self::Appearance => 0,
            Self::Export => 1,
            Self::About => 2,
        }
    }
}

/// 右侧卡片当前页签: 列清单 / 数据预览.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RightTab {
    #[default]
    Columns,
    Preview,
}

/// 预览固定只读前 100 行.
pub(crate) const PREVIEW_ROWS: usize = 100;

/// 一次预览请求对应的条件; 任一变化都重新读取.
#[derive(Clone, PartialEq, Eq)]
struct PreviewKey {
    file_ix: usize,
    table_ix: usize,
    columns: Vec<String>,
}

/// 前端预览结果缓存的键(用路径与表名, 不受队列增删导致下标变化影响).
#[derive(Clone, PartialEq, Eq)]
struct PreviewCacheKey {
    file: PathBuf,
    table: String,
    columns: Vec<String>,
}

struct PreviewSnapshot {
    columns: Vec<String>,
    values: Vec<Vec<Option<String>>>,
    total_rows: u64,
}

/// 前端保留最近几张表的预览结果.
const PREVIEW_RESULTS_MAX: usize = 6;

fn default_true() -> bool {
    true
}

/// 跨会话记住的东西.路径存不了时静默跳过, 不让它影响主流程.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Settings {
    pub(crate) last_dir: Option<PathBuf>,
    #[serde(default = "default_true")]
    pub(crate) include_hidden: bool,
    /// 每个字段都加引号(true) / 只在必要时加(false); 默认只加必要的
    #[serde(default)]
    pub(crate) quote_all: bool,
    /// 字段内的双引号换成 `_`(true) / 按标准双写成 `""`(false); 默认换成下划线
    #[serde(default = "default_true")]
    pub(crate) quote_to_underscore: bool,
    /// 行尾用 CRLF(true) / LF(false)
    #[serde(default = "default_true")]
    pub(crate) crlf: bool,
    /// 字段之间用什么隔开: `,` / `|` / `;`
    #[serde(default = "default_delimiter")]
    pub(crate) delimiter: String,
    /// 字段里的 CR / LF / TAB 换成空格; 只认行的下游工具靠这一项防错行
    #[serde(default = "default_true")]
    pub(crate) sanitize_space: bool,
    /// 每张表最多导多少行(纯数字文本); 留空表示不限
    #[serde(default)]
    pub(crate) row_limit: String,
    /// 导出格式: csv / parquet
    #[serde(default = "default_export_format")]
    pub(crate) export_format: String,
    /// 导出后重读 CSV 校验并写 manifest
    #[serde(default = "default_true")]
    pub(crate) verify_after_export: bool,
    #[serde(default)]
    pub(crate) null_text: String,
    /// 上次用的主题: true 暗色 / false 亮色
    #[serde(default)]
    pub(crate) dark: bool,
    /// 导出文件名前缀, 默认 `p2c_`
    #[serde(default = "default_prefix")]
    pub(crate) prefix: String,
    /// 一批导完自动打开所在文件夹
    #[serde(default)]
    pub(crate) auto_open_folder: bool,
    /// 启动时静默查一次有没有新版本
    #[serde(default = "default_true")]
    pub(crate) auto_check_update: bool,
    /// 上次自动检查的日期(`2026-12-15`), 用来做"每天最多查一次"
    #[serde(default)]
    pub(crate) update_checked_on: String,
    /// 从哪个源查更新: `github` / `gitee`
    #[serde(default = "default_update_source")]
    pub(crate) update_source: String,
    /// 最近打开过的 pbix 路径(新的在前, 最多 10 条)
    #[serde(default)]
    pub(crate) recent_files: Vec<String>,
}

fn default_update_source() -> String {
    "github".to_string()
}

pub(crate) fn default_prefix() -> String {
    "p2c_".to_string()
}

pub(crate) fn default_delimiter() -> String {
    ",".to_string()
}

fn default_export_format() -> String {
    "csv".to_string()
}

/// 把界面上的"行数上限"文本解析成行数; 空(或只有分隔符)表示不限.
pub(crate) fn parse_row_limit(text: &str) -> Result<Option<u64>, String> {
    let cleaned: String = text
        .chars()
        .filter(|ch| !matches!(ch, ',' | '，' | '_' | ' ' | '\t'))
        .collect();
    if cleaned.is_empty() {
        return Ok(None);
    }
    match cleaned.parse::<u64>() {
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => Err("行数上限要填正整数，留空表示不限".to_string()),
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            last_dir: None,
            include_hidden: true,
            quote_all: false,
            quote_to_underscore: true,
            crlf: true,
            delimiter: default_delimiter(),
            sanitize_space: true,
            row_limit: String::new(),
            export_format: default_export_format(),
            verify_after_export: true,
            null_text: String::new(),
            dark: false,
            prefix: default_prefix(),
            auto_open_folder: false,
            auto_check_update: true,
            update_checked_on: String::new(),
            update_source: default_update_source(),
            recent_files: Vec::new(),
        }
    }
}

/// 分隔符字符串 → 下拉里的行号; 认不出的退回逗号.
pub(crate) fn delimiter_index(delimiter: &str) -> usize {
    match delimiter {
        "|" => 1,
        ";" => 2,
        "^" => 3,
        _ => 0,
    }
}

/// 今天的本地日期, 形如 `2026-12-15`.
fn today_stamp() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        // SAFETY: GetLocalTime 只写一个调用方提供的 SYSTEMTIME, 没有别的副作用.
        let t = unsafe { GetLocalTime() };
        return format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay);
    }

    #[cfg(not(windows))]
    {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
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
        format!("{y:04}-{m:02}-{d:02}")
    }
}

impl Settings {
    /// 设置文件是手改得了的, 认不出的值退回逗号, 别把导出搞崩.
    pub(crate) fn delimiter_byte(&self) -> u8 {
        match self.delimiter.as_str() {
            "|" => b'|',
            ";" => b';',
            "^" => b'^',
            _ => b',',
        }
    }

    /// 旧版本把设置存在这里; 新位置没有设置时搬一次过去.
    fn legacy_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA")
            .map(|dir| PathBuf::from(dir).join("pbix2csv").join("settings.json"))
    }

    /// 设置文件放在软件同目录的 data 文件夹里.
    pub(crate) fn path() -> Option<PathBuf> {
        Some(crate::paths::data_dir().join("settings.json"))
    }

    pub(crate) fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(settings) = serde_json::from_str::<Self>(&text) {
                return settings;
            }
        }
        // 新位置读不到就试一次旧位置(APPDATA), 成功的话顺手落到新位置
        if let Some(old) = Self::legacy_path() {
            if let Ok(text) = std::fs::read_to_string(old) {
                if let Ok(settings) = serde_json::from_str::<Self>(&text) {
                    settings.save();
                    return settings;
                }
            }
        }
        Self::default()
    }

    pub(crate) fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

/// 更新检查 / 安装的阶段.
#[derive(Clone)]
pub(crate) enum UpdatePhase {
    Idle,
    Checking,
    Latest {
        version: String,
    },
    Available {
        version: String,
        /// release 页面, 给"打开下载页"用
        url: String,
        notes: String,
        /// 安装包和它的 sha256 附件地址; 缺一个就不给自动安装
        installer: Option<String>,
        sha256: Option<String>,
    },
    Downloading {
        /// 已下载字节数
        downloaded: u64,
        /// 安装包总字节数; 拿不到 Content-Length 时为 None
        total: Option<u64>,
    },
    Installing,
    /// 这个源上还没有任何 release
    NoRelease,
    Failed {
        message: String,
    },
}

/// 从哪个源查版本. 两边都是公开仓库, 只需要匿名读.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum UpdateSource {
    Github,
    Gitee,
}

impl UpdateSource {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitee => "Gitee",
        }
    }

    fn api(self) -> &'static str {
        match self {
            Self::Github => "https://api.github.com/repos/tansen87/pbix2csv/releases/latest",
            Self::Gitee => "https://gitee.com/api/v5/repos/tansen87/pbix2csv/releases/latest",
        }
    }

    pub(crate) fn home(self) -> &'static str {
        match self {
            Self::Github => "https://github.com/tansen87/pbix2csv",
            Self::Gitee => "https://gitee.com/tansen87/pbix2csv",
        }
    }

    /// 设置文件里存的是小写名字, 手改错了就退回 GitHub.
    pub(crate) fn from_setting(text: &str) -> Self {
        match text {
            "gitee" => Self::Gitee,
            _ => Self::Github,
        }
    }

    pub(crate) fn as_setting(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitee => "gitee",
        }
    }
}

struct Release {
    version: String,
    url: String,
    notes: String,
    /// 安装包与校验文件; 命名约定 `<名字>-setup.exe` 与同名 `.sha256`
    installer: Option<String>,
    sha256: Option<String>,
}

/// 从 release 的附件列表里挑安装包和 `.sha256`.
///
/// GitHub 和 Gitee 的字段名不一样(`browser_download_url` / `download_url`),
/// 名字都叫 `name`, 所以按名字挑、两种 url 都认.
fn pick_assets(json: &serde_json::Value) -> (Option<String>, Option<String>) {
    let mut installer = None;
    let mut sha = None;
    for key in ["assets", "attach_files"] {
        let Some(list) = json.get(key).and_then(|v| v.as_array()) else {
            continue;
        };
        for item in list {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            let url = item
                .get("browser_download_url")
                .or_else(|| item.get("download_url"))
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            if url.is_empty() {
                continue;
            }
            if name.ends_with("-setup.exe") {
                installer = Some(url.to_string());
            } else if name.ends_with("-setup.exe.sha256") {
                sha = Some(url.to_string());
            }
        }
    }
    (installer, sha)
}

/// 起控制台程序(curl / certutil)时要带 `CREATE_NO_WINDOW`.
fn hidden_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// 用系统自带的 curl 拉一次 latest release, 不引 HTTP 依赖.
fn fetch_latest_release(source: UpdateSource) -> Result<Option<Release>, String> {
    let output = hidden_command("curl")
        .args([
            "-sS",
            "-m",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            "-A",
            "pbix2csv",
            "-w",
            "\n%{http_code}",
            source.api(),
        ])
        .output()
        .map_err(|err| format!("调不动 curl: {err}"))?;

    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let (body, code) = match text.rsplit_once('\n') {
        Some((body, code)) => (body, code.trim()),
        None => (text.as_str(), ""),
    };

    match code {
        "200" => {
            let json: serde_json::Value =
                serde_json::from_str(body).map_err(|err| format!("返回的不是 JSON: {err}"))?;
            let version = json
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let url = json
                .get("html_url")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let notes = json
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .trim()
                .to_string();
            if version.is_empty() {
                return Err("返回里没有 tag_name".to_string());
            }
            let (installer, sha256) = pick_assets(&json);
            Ok(Some(Release {
                version,
                url,
                notes,
                installer,
                sha256,
            }))
        }
        "404" => Ok(None),
        "" => Err("没有拿到响应".to_string()),
        other => Err(format!("HTTP {other}")),
    }
}

/// 安装包下载到哪儿: 用户级缓存, 卸载时一起清掉.
fn updates_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("pbix2csv")
        .join("updates")
}

/// 下载进度: 后台线程写, 界面线程读.
#[derive(Default)]
struct DownloadTrack {
    downloaded: AtomicU64,
    /// 0 表示总大小还没拿到
    total: AtomicU64,
}

/// 字节数转成界面上的 `12.3 MB`.
pub(crate) fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// 用 HEAD 请求问安装包有多大; 拿不到就返回 None, 界面只显示已下载多少.
fn remote_file_size(url: &str) -> Option<u64> {
    let out = hidden_command("curl")
        .args(["-sSLI", "--fail", "-m", "30", "-A", "pbix2csv", url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<u64>().ok()
            } else {
                None
            }
        })
        .last()
}

/// 下载安装包并核对 sha256; 任何一步不对都不装.
fn download_and_verify(
    installer_url: &str,
    sha_url: &str,
    track: Arc<DownloadTrack>,
) -> Result<PathBuf, String> {
    let dir = updates_dir();
    std::fs::create_dir_all(&dir).map_err(|err| format!("建目录失败: {err}"))?;

    let name = installer_url
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("pbix2csv-setup.exe");
    let path = dir.join(name);

    let sha_out = hidden_command("curl")
        .args(["-sSL", "--fail", "-m", "30", "-A", "pbix2csv", sha_url])
        .output()
        .map_err(|err| format!("取校验文件失败: {err}"))?;
    let sha_text = String::from_utf8_lossy(&sha_out.stdout);
    let expected = sha_text
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if expected.len() != 64 {
        return Err("校验文件内容不是 sha256".to_string());
    }

    if let Some(size) = remote_file_size(installer_url) {
        track.total.store(size, Ordering::Relaxed);
    }

    // 用 spawn 而不是 status, 下载期间轮询输出文件大小, 界面才能显示进度
    let mut child = hidden_command("curl")
        .args([
            "-sSL",
            "--fail",
            "-m",
            "900",
            "-A",
            "pbix2csv",
            "-o",
            &path.to_string_lossy(),
            installer_url,
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| format!("下载失败: {err}"))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if let Ok(meta) = std::fs::metadata(&path) {
                    track.downloaded.store(meta.len(), Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(err) => return Err(format!("等待下载进程失败: {err}")),
        }
    };
    if let Ok(meta) = std::fs::metadata(&path) {
        track.downloaded.store(meta.len(), Ordering::Relaxed);
    }
    if !status.success() {
        return Err("下载中断或地址失效".to_string());
    }

    let hash_out = hidden_command("certutil")
        .args(["-hashfile", &path.to_string_lossy(), "SHA256"])
        .output()
        .map_err(|err| format!("算摘要失败: {err}"))?;
    let hash_text = String::from_utf8_lossy(&hash_out.stdout);
    let got: String = hash_text
        .lines()
        .nth(1)
        .unwrap_or_default()
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .collect::<String>()
        .to_ascii_lowercase();

    if got != expected {
        let _ = std::fs::remove_file(&path);
        return Err("校验不一致, 已删除下载的文件".to_string());
    }
    Ok(path)
}

/// 发布说明只留前几行: 卡片只有 320 宽, 一整篇 changelog 会把它撑爆.
pub(crate) fn notes_preview(notes: &str) -> String {
    let mut lines: Vec<&str> = notes
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .take(4)
        .collect();
    let more = notes.lines().filter(|l| !l.trim().is_empty()).count() > lines.len();
    let mut text = lines.join("\n");
    lines.clear();
    if more {
        text.push_str("\n…");
    }
    text
}

fn version_parts(text: &str) -> Vec<u32> {
    text.trim()
        .trim_start_matches(['v', 'V'])
        .split('.')
        .map(|part| {
            part.chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0)
        })
        .collect()
}

/// `latest` 比 `current` 新才回去 True; 解析不出来的部分当 0.
fn is_newer(latest: &str, current: &str) -> bool {
    let (a, b) = (version_parts(latest), version_parts(current));
    for ix in 0..a.len().max(b.len()) {
        let left = a.get(ix).copied().unwrap_or(0);
        let right = b.get(ix).copied().unwrap_or(0);
        if left != right {
            return left > right;
        }
    }
    false
}

/// 已经读完模型的 pbix, 以及它在列表里的勾选状态.
pub(crate) struct LoadedFile {
    pub(crate) path: PathBuf,
    pub(crate) tables: Vec<TableView>,
    /// 树节点展开状态; 默认展开
    pub(crate) expanded: bool,
    /// 与 `tables` 对齐: 这张表要不要导出
    pub(crate) included: Vec<bool>,
    /// 与 `tables[i].columns` 对齐的勾选状态
    pub(crate) choice: Vec<Vec<bool>>,
    /// 每张表上次导出的结果, 用来在列表里打标记
    pub(crate) exported: Vec<Option<ExportSummary>>,
}

pub(crate) fn new_loaded_file(path: PathBuf, tables: Vec<TableView>) -> LoadedFile {
    let included = vec![true; tables.len()];
    let choice = tables.iter().map(|t| vec![true; t.columns.len()]).collect();
    let exported = vec![None; tables.len()];
    LoadedFile {
        path,
        tables,
        expanded: true,
        included,
        choice,
        exported,
    }
}

pub(crate) struct Stopwatch {
    pub(crate) label: &'static str,
    started: Option<Instant>,
    frozen: Option<Duration>,
    pub(crate) running: bool,
}

impl Stopwatch {
    fn new() -> Self {
        Self {
            label: "解析",
            started: None,
            frozen: None,
            running: false,
        }
    }

    pub(crate) fn start(&mut self, label: &'static str) {
        self.label = label;
        if self.running {
            return;
        }
        self.started = Some(Instant::now());
        self.frozen = None;
        self.running = true;
    }

    pub(crate) fn stop(&mut self) {
        if let Some(started) = self.started.take() {
            self.frozen = Some(started.elapsed());
        }
        self.running = false;
    }

    pub(crate) fn elapsed(&self) -> Option<Duration> {
        match (&self.started, self.frozen) {
            (Some(started), _) => Some(started.elapsed()),
            (None, Some(frozen)) => Some(frozen),
            (None, None) => None,
        }
    }
}

const OPEN_FILES_DIALOG: &str = "open-pbix";
const APPEND_FILES_DIALOG: &str = "append-pbix";

pub struct AppState {
    pub(crate) worker: Arc<Worker>,
    pub(crate) settings: Settings,
    /// 当前主题是不是暗色; 和 `settings.dark` 同步
    pub(crate) dark: bool,
    /// 右栏标题显示的路径: 当前选中的表所在文件, 或者正在读取的文件
    pub(crate) file: Option<PathBuf>,
    /// 已经读完的文件; 单文件时只有一项
    pub(crate) files: Vec<LoadedFile>,
    /// 当前右侧列清单对应 `files[active]`
    pub(crate) active: usize,
    /// 右侧栏正在看哪张表的列(当前文件内下标)
    pub(crate) selected: Option<usize>,
    /// 本次导出要跑的表(文件下标, 表下标), 以及跑到第几个
    pub(crate) queue: Vec<(usize, usize)>,
    pub(crate) queue_pos: usize,
    /// 正在写的那张表(文件下标, 表下标)
    pub(crate) current_table: Option<(usize, usize)>,
    /// 后台线程当前装的是哪个文件
    pub(crate) worker_loaded: Option<usize>,
    /// 导出时正在等 worker 打开第几个文件
    pub(crate) export_wait_open: Option<usize>,
    /// 本批已写出的总字节
    pub(crate) batch_bytes: u64,
    /// 本批已经写完几张
    pub(crate) batch_tables: usize,
    /// 本批已写完的表是否都通过了导出后校验
    pub(crate) batch_verified: bool,
    /// 批量选择后正在逐个读取元数据的 pbix 队列
    pub(crate) batch_mode: bool,
    pending_files: Vec<PathBuf>,
    pub(crate) pending_pos: usize,
    pub(crate) pending_len: usize,
    /// 批量读取时失败的文件及原因
    pub(crate) batch_errors: Vec<String>,
    /// 底部提示条是否显示
    pub(crate) toast_open: bool,
    /// 提示条的自动关闭时间
    toast_deadline: Option<Instant>,
    /// 提示条的自动关闭计时编号, 避免旧计时器关掉后来的新提示
    toast_id: u64,
    pub(crate) stage: Stage,
    pub(crate) rows_done: u64,
    pub(crate) rows_total: u64,
    pub(crate) segment: usize,
    pub(crate) segments: usize,
    /// 建流阶段: 正在准备第几列(共几列)、列名; None 表示已经在写行了
    pub(crate) preparing: Option<(usize, usize, String)>,
    /// 校验阶段的进度(已读字节, 总字节); None 表示还没进入校验
    pub(crate) verify_progress: Option<(u64, u64)>,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) cancel_requested: bool,
    polling: bool,
    /// 本次导出生效的行数上限(开导时解析一次, 导出途中改设置不影响当前这批)
    pub(crate) export_limit: Option<u64>,
    /// 当前选用的导出格式(下一次导出生效)
    pub(crate) export_format: ExportFormat,
    /// 这一批导出固定用的格式; 导出途中改下拉不影响当前队列
    batch_format: ExportFormat,
    /// 列清单上方的搜索框
    pub(crate) column_filter: String,
    /// 左侧表列表上方的搜索框
    pub(crate) table_filter: String,
    /// 设置页顶部的搜索框
    pub(crate) settings_search: String,
    /// 检查更新的阶段
    pub(crate) update: UpdatePhase,
    /// 上次查完的时刻, 用来显示"x 秒前"
    pub(crate) update_checked_at: Option<Instant>,
    /// 更新卡片现在是不是开着
    pub(crate) update_open: bool,
    /// 设置窗口开着吗
    pub(crate) settings_open: bool,
    /// 设置弹窗左栏当前选中的分类
    pub(crate) settings_nav: SettingsNav,
    pub(crate) stopwatch: Stopwatch,
    /// 右侧卡片当前页签
    pub(crate) right_tab: RightTab,
    /// 预览列名(请求发出时就按勾选列填好, 用于渐进显示)
    pub(crate) preview_columns: Vec<String>,
    /// 预览各列数据; None 表示这一列还没读完(显示占位)
    pub(crate) preview_values: Vec<Option<Vec<Option<String>>>>,
    pub(crate) preview_total: u64,
    pub(crate) preview_loading: bool,
    pub(crate) preview_error: Option<String>,
    /// 当前预览请求的条件; None 表示还没请求或需要重读
    preview_key: Option<PreviewKey>,
    /// 每次预览请求递增, 用来丢弃过期结果
    preview_seq: u64,
    preview_cancel: Arc<AtomicBool>,
    /// 预览需要切到另一个文件时, 等 Opened 回来再发 Preview 命令
    preview_wait_open: Option<(PreviewKey, u64, PathBuf)>,
    /// 最近几张表的预览结果缓存(LRU, 末尾最新)
    preview_results: Vec<(PreviewCacheKey, PreviewSnapshot)>,
    update_rx: Option<Receiver<Result<Option<Release>, String>>>,
    install_rx: Option<Receiver<Result<PathBuf, String>>>,
    download_track: Option<Arc<DownloadTrack>>,
}

impl AppState {
    pub fn new() -> Self {
        let settings = Settings::load();
        let dark = settings.dark;
        let export_format = ExportFormat::from_setting(&settings.export_format);
        let mut app = Self {
            worker: Arc::new(Worker::spawn()),
            settings,
            dark,
            file: None,
            files: Vec::new(),
            active: 0,
            selected: None,
            queue: Vec::new(),
            queue_pos: 0,
            current_table: None,
            worker_loaded: None,
            export_wait_open: None,
            batch_bytes: 0,
            batch_tables: 0,
            batch_verified: false,
            batch_mode: false,
            pending_files: Vec::new(),
            pending_pos: 0,
            pending_len: 0,
            batch_errors: Vec::new(),
            toast_open: false,
            toast_deadline: None,
            toast_id: 0,
            stage: Stage::Empty,
            rows_done: 0,
            rows_total: 0,
            segment: 0,
            segments: 0,
            preparing: None,
            verify_progress: None,
            error: None,
            notice: None,
            cancel: Arc::new(AtomicBool::new(false)),
            cancel_requested: false,
            polling: false,
            export_limit: None,
            export_format,
            batch_format: export_format,
            column_filter: String::new(),
            table_filter: String::new(),
            settings_search: String::new(),
            update: UpdatePhase::Idle,
            update_checked_at: None,
            update_open: false,
            settings_open: false,
            settings_nav: SettingsNav::Appearance,
            stopwatch: Stopwatch::new(),
            right_tab: RightTab::Columns,
            preview_columns: Vec::new(),
            preview_values: Vec::new(),
            preview_total: 0,
            preview_loading: false,
            preview_error: None,
            preview_key: None,
            preview_seq: 0,
            preview_cancel: Arc::new(AtomicBool::new(false)),
            preview_wait_open: None,
            preview_results: Vec::new(),
            update_rx: None,
            install_rx: None,
            download_track: None,
        };

        // 开了"启动时自动检查"就先静默查一次; 同一天只查一次
        if app.settings.auto_check_update && app.settings.update_checked_on != today_stamp() {
            app.start_update_check();
        }
        app
    }

    pub(crate) fn visible_columns_in(
        &self,
        file_ix: usize,
        table_ix: usize,
    ) -> Vec<(usize, crate::ui::ColumnRow)> {
        let Some(table) = self
            .files
            .get(file_ix)
            .and_then(|f| f.tables.get(table_ix))
        else {
            return Vec::new();
        };
        table
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| self.settings.include_hidden || !c.hidden)
            .map(|(ix, c)| {
                (
                    ix,
                    crate::ui::ColumnRow {
                        name: c.name.clone(),
                        ty: c.ty.clone(),
                        hidden: c.hidden,
                    },
                )
            })
            .collect()
    }

    pub(crate) fn visible_columns(&self, table_ix: usize) -> Vec<(usize, crate::ui::ColumnRow)> {
        self.visible_columns_in(self.active, table_ix)
    }

    pub(crate) fn selected_column_count(&self) -> usize {
        let (Some(file), Some(ix)) = (self.files.get(self.active), self.selected) else {
            return 0;
        };
        let visible: Vec<usize> = self
            .visible_columns(ix)
            .into_iter()
            .map(|(col, _)| col)
            .collect();
        file.choice
            .get(ix)
            .map(|flags| {
                visible
                    .iter()
                    .filter(|&&col| flags.get(col).copied().unwrap_or(false))
                    .count()
            })
            .unwrap_or(0)
    }

    pub(crate) fn select_all_columns(&mut self, value: bool) {
        let Some(table_ix) = self.selected else {
            return;
        };
        let cols: Vec<usize> = self
            .visible_columns(table_ix)
            .into_iter()
            .map(|(col, _)| col)
            .collect();
        if let Some(item) = self.files.get_mut(self.active) {
            if let Some(flags) = item.choice.get_mut(table_ix) {
                for col in cols {
                    if let Some(slot) = flags.get_mut(col) {
                        *slot = value;
                    }
                }
            }
        }
    }

    pub(crate) fn toggle_column(&mut self, table_ix: usize, col: usize, value: bool) {
        if let Some(item) = self.files.get_mut(self.active) {
            if let Some(flags) = item.choice.get_mut(table_ix) {
                if let Some(slot) = flags.get_mut(col) {
                    *slot = value;
                }
            }
        }
    }

    pub(crate) fn toggle_hidden(&mut self, value: bool) {
        self.settings.include_hidden = value;
        self.settings.save();
        if let (Some(item), Some(table_ix)) = (self.files.get_mut(self.active), self.selected) {
            let width = item.tables.get(table_ix).map(|t| t.columns.len()).unwrap_or(0);
            if let Some(flags) = item.choice.get_mut(table_ix) {
                if flags.len() < width {
                    flags.resize(width, true);
                }
            }
        }
    }

    pub(crate) fn set_delimiter(&mut self, value: String) {
        if self.settings.delimiter == value {
            return;
        }
        self.settings.delimiter = value;
        self.settings.save();
    }

    pub(crate) fn set_export_format(&mut self, format: ExportFormat) {
        if self.export_format == format {
            return;
        }
        self.export_format = format;
        self.settings.export_format = format.as_str().to_string();
        self.settings.save();
    }

    pub(crate) fn set_update_source(&mut self, value: UpdateSource) {
        if self.settings.update_source == value.as_setting() {
            return;
        }
        self.settings.update_source = value.as_setting().to_string();
        self.settings.save();
        self.update = UpdatePhase::Idle;
        self.update_checked_at = None;
    }

    /// 把导出的各项偏好回到出厂值(主题与更新偏好在别处, 不在这里动).
    pub(crate) fn reset_defaults(&mut self) {
        self.settings.quote_all = false;
        self.settings.quote_to_underscore = true;
        self.settings.crlf = true;
        self.settings.delimiter = default_delimiter();
        self.settings.sanitize_space = true;
        self.settings.row_limit = String::new();
        self.settings.export_format = default_export_format();
        self.settings.verify_after_export = true;
        self.settings.null_text = String::new();
        self.settings.prefix = default_prefix();
        self.settings.save();
        self.export_format = ExportFormat::Csv;
    }

    pub(crate) fn open_settings_file(&mut self) {
        // 文件可能还没落盘(第一次运行), 先写一份再让资源管理器定位到它
        self.settings.save();
        if let Some(path) = Settings::path() {
            let _ = std::process::Command::new("explorer")
                .arg("/select,")
                .arg(path)
                .spawn();
        }
    }

    /// 亮暗切换: 改全局语义色, 顺带记住选择.
    pub(crate) fn toggle_theme(&mut self, ui: &mut Ui<'_>) {
        self.dark = !self.dark;
        self.settings.dark = self.dark;
        self.settings.save();
        ui.set_appearance(if self.dark {
            Appearance::Dark
        } else {
            Appearance::Light
        });
    }

    /// 点开"检查更新"时才去查一次; 网络在后台跑, 界面立刻进 `Checking`.
    pub(crate) fn start_update_check(&mut self) {
        if matches!(self.update, UpdatePhase::Checking) || self.update_rx.is_some() {
            return;
        }
        self.update = UpdatePhase::Checking;
        let source = UpdateSource::from_setting(&self.settings.update_source);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = fetch_latest_release(source);
            let _ = tx.send(result);
        });
        self.update_rx = Some(rx);
    }

    fn finish_update_check(&mut self, result: Result<Option<Release>, String>) {
        self.update_checked_at = Some(Instant::now());
        // 手动查也算"今天查过了": 自动检查不该在同一天再补一次
        self.settings.update_checked_on = today_stamp();
        self.settings.save();
        self.update = match result {
            Ok(Some(release)) => {
                if is_newer(&release.version, env!("CARGO_PKG_VERSION")) {
                    UpdatePhase::Available {
                        version: release.version,
                        url: release.url,
                        notes: notes_preview(&release.notes),
                        installer: release.installer,
                        sha256: release.sha256,
                    }
                } else {
                    UpdatePhase::Latest {
                        version: release.version,
                    }
                }
            }
            Ok(None) => UpdatePhase::NoRelease,
            Err(message) => UpdatePhase::Failed { message },
        };
    }

    /// 下载安装包 → 校验 sha256 → 静默跑安装器 → 退出.
    pub(crate) fn start_install(&mut self, installer: String, sha256: String) {
        self.update = UpdatePhase::Downloading {
            downloaded: 0,
            total: None,
        };
        let track = Arc::new(DownloadTrack::default());
        self.download_track = Some(Arc::clone(&track));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let outcome = download_and_verify(&installer, &sha256, track);
            let _ = tx.send(outcome);
        });
        self.install_rx = Some(rx);
    }

    fn poll_updates(&mut self, ui: &mut Ui<'_>) {
        if self.update_rx.is_some() || self.install_rx.is_some() {
            ui.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(rx) = &self.update_rx {
            match rx.try_recv() {
                Ok(result) => {
                    self.update_rx = None;
                    self.finish_update_check(result);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.update_rx = None;
                    self.update = UpdatePhase::Failed {
                        message: "检查失败: 后台线程异常退出".to_string(),
                    };
                }
            }
        }
        if let Some(rx) = &self.install_rx {
            let downloaded = self
                .download_track
                .as_ref()
                .map(|t| t.downloaded.load(Ordering::Relaxed))
                .unwrap_or(0);
            let total = self
                .download_track
                .as_ref()
                .map(|t| t.total.load(Ordering::Relaxed))
                .unwrap_or(0);
            match rx.try_recv() {
                Ok(Ok(path)) => {
                    self.install_rx = None;
                    self.download_track = None;
                    self.update = UpdatePhase::Installing;
                    // 安装器接手, 应用退出; 装完由用户在开始菜单里重新打开
                    let _ = std::process::Command::new(&path).arg("/S").spawn();
                    ui.quit();
                }
                Ok(Err(message)) => {
                    self.install_rx = None;
                    self.download_track = None;
                    self.update = UpdatePhase::Failed {
                        message: format!("下载失败: {message}"),
                    };
                }
                Err(TryRecvError::Disconnected) => {
                    self.install_rx = None;
                    self.download_track = None;
                    self.update = UpdatePhase::Failed {
                        message: "下载失败: 后台线程异常退出".to_string(),
                    };
                }
                Err(TryRecvError::Empty) => {
                    if matches!(self.update, UpdatePhase::Downloading { .. }) {
                        self.update = UpdatePhase::Downloading {
                            downloaded,
                            total: (total > 0).then_some(total),
                        };
                    }
                }
            }
        }
    }

    pub(crate) fn choose_file(&mut self, ui: &mut Ui<'_>) {
        let dialog = FileDialog::open_files()
            .title("选择 pbix 文件 (可多选)")
            .filter("Power BI 文件", &["pbix"]);
        ui.show_file_dialog(OPEN_FILES_DIALOG, dialog);
    }

    pub(crate) fn choose_files_append(&mut self, ui: &mut Ui<'_>) {
        let dialog = FileDialog::open_files()
            .title("选择要加入队列的 pbix 文件")
            .filter("Power BI 文件", &["pbix"]);
        ui.show_file_dialog(APPEND_FILES_DIALOG, dialog);
    }

    fn poll_file_dialogs(&mut self, ui: &mut Ui<'_>) {
        if let Some(paths) = ui.file_dialog_result(OPEN_FILES_DIALOG) {
            let files: Vec<PathBuf> = paths.iter().filter(|p| is_pbix(p)).cloned().collect();
            if !files.is_empty() {
                self.load_files(files);
            }
        }
        if let Some(paths) = ui.file_dialog_result(APPEND_FILES_DIALOG) {
            self.append_files(paths.to_vec());
        }
    }

    /// 单个打开: 当成只有一个文件的列表来读.
    pub(crate) fn load(&mut self, path: PathBuf) {
        self.load_files(vec![path]);
    }

    pub(crate) fn append_files(&mut self, mut files: Vec<PathBuf>) {
        if self.stage == Stage::Loading || self.stage == Stage::Exporting {
            return;
        }
        files.retain(|p| is_pbix(p));
        let existing: Vec<String> = self
            .files
            .iter()
            .map(|f| f.path.to_string_lossy().to_lowercase())
            .collect();
        files.retain(|p| !existing.contains(&p.to_string_lossy().to_lowercase()));
        if files.is_empty() {
            self.error = Some("没有新的 .pbix 文件可添加".into());
            self.toast_open = true;
            return;
        }
        self.pending_len = files.len();
        self.pending_files = files;
        self.pending_pos = 0;
        self.batch_errors.clear();
        self.batch_mode = true;
        self.error = None;
        self.notice = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.cancel_requested = false;
        self.stage = Stage::Loading;
        self.toast_open = true;
        self.stopwatch.start("耗时");
        self.load_next_pending();
    }

    fn record_recent(&mut self, path: &Path) {
        let text = path.to_string_lossy().to_string();
        let key = text.to_lowercase();
        self.settings.recent_files.retain(|p| p.to_lowercase() != key);
        self.settings.recent_files.insert(0, text);
        self.settings.recent_files.truncate(10);
        self.settings.save();
    }

    /// 从左侧队列移除一个 pbix.
    pub(crate) fn remove_file(&mut self, file_ix: usize) {
        if self.stage == Stage::Loading || self.stage == Stage::Exporting {
            return;
        }
        if file_ix >= self.files.len() {
            return;
        }
        let active_path = self.files.get(self.active).map(|f| f.path.clone());
        self.files.remove(file_ix);
        if self.files.is_empty() {
            self.active = 0;
            self.selected = None;
            self.file = None;
            self.worker_loaded = None;
            self.stage = Stage::Empty;
            self.batch_mode = false;
            self.queue.clear();
            self.queue_pos = 0;
            self.current_table = None;
            self.error = None;
            self.notice = None;
            self.toast_open = false;
            return;
        }
        self.active = active_path
            .and_then(|p| self.files.iter().position(|f| f.path == p))
            .unwrap_or(0);
        let table_len = self
            .files
            .get(self.active)
            .map(|f| f.tables.len())
            .unwrap_or(0);
        if self.selected.map(|s| s >= table_len).unwrap_or(true) {
            self.selected = if table_len > 0 { Some(0) } else { None };
        }
        self.file = self.files.get(self.active).map(|f| f.path.clone());
        self.batch_mode = self.files.len() > 1;
        self.worker_loaded = None;
    }

    /// 收到文件选择/拖入: 一个直接打开, 多个进队列逐个读取.
    pub(crate) fn load_files(&mut self, mut files: Vec<PathBuf>) {
        if self.stage == Stage::Loading || self.stage == Stage::Exporting {
            return;
        }

        files.retain(|p| is_pbix(p));
        files.sort_by(|a, b| {
            a.file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .cmp(&b.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        });
        files.dedup();
        if files.is_empty() {
            self.error = Some("没有找到 .pbix 文件".into());
            self.toast_open = true;
            return;
        }

        let multi = files.len() > 1;
        self.batch_mode = multi;
        self.pending_len = files.len();
        self.pending_files = files;
        self.pending_pos = 0;
        self.batch_errors.clear();
        self.files.clear();
        self.active = 0;
        self.selected = None;
        self.file = None;
        self.worker_loaded = None;
        self.export_wait_open = None;
        self.queue.clear();
        self.queue_pos = 0;
        self.current_table = None;
        self.batch_bytes = 0;
        self.batch_tables = 0;
        self.batch_verified = true;
        self.rows_done = 0;
        self.rows_total = 0;
        self.segment = 0;
        self.segments = 0;
        self.preparing = None;
        self.verify_progress = None;
        self.error = None;
        self.notice = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.cancel_requested = false;
        self.reset_preview();
        self.right_tab = RightTab::Columns;
        self.stage = Stage::Loading;
        self.toast_open = multi;
        self.stopwatch.start(if multi { "耗时" } else { "解析" });
        self.load_next_pending();
    }

    fn load_next_pending(&mut self) {
        let Some(path) = self.pending_files.get(self.pending_pos).cloned() else {
            self.finish_meta_loading();
            return;
        };
        if let Some(dir) = path.parent() {
            self.settings.last_dir = Some(dir.to_path_buf());
            self.settings.save();
        }
        self.file = Some(path.clone());
        self.worker_loaded = None;
        self.stopwatch.start(if self.batch_mode { "耗时" } else { "解析" });
        self.worker.send(Command::Open(path));
        self.polling = true;
    }

    fn finish_meta_loading(&mut self) {
        self.stopwatch.stop();
        self.worker_loaded = self
            .pending_files
            .get(self.pending_pos.saturating_sub(1))
            .and_then(|last| self.files.iter().position(|f| &f.path == last));
        if self.files.is_empty() {
            self.stage = Stage::Empty;
            self.batch_mode = false;
            self.file = None;
            self.error = Some(if self.batch_errors.is_empty() {
                "没有读到可导出的表".into()
            } else {
                format!("读取失败: {}", self.batch_errors.join("; "))
            });
            self.toast_open = true;
            return;
        }
        if self.files.get(self.active).is_none() {
            self.active = 0;
        }
        let active_len = self
            .files
            .get(self.active)
            .map(|f| f.tables.len())
            .unwrap_or(0);
        if self.selected.map(|s| s >= active_len).unwrap_or(true) {
            self.selected = if active_len > 0 { Some(0) } else { None };
        }
        self.file = self.files.get(self.active).map(|f| f.path.clone());
        self.batch_mode = self.files.len() > 1;
        self.stage = Stage::Ready;
        if !self.batch_errors.is_empty() {
            let fail = self.batch_errors.len();
            let shown = self
                .batch_errors
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join("; ");
            let more = if fail > 2 {
                format!(" 等 {fail} 个")
            } else {
                String::new()
            };
            self.error = Some(format!(
                "已加载 {} 个文件, 读取失败 {fail} 个: {shown}{more}",
                self.files.len()
            ));
            self.toast_open = true;
        } else if self.batch_mode {
            let total_tables: usize = self.files.iter().map(|f| f.tables.len()).sum();
            self.notice = Some(format!(
                "已加载 {} 个文件 · {total_tables} 张表, 勾选后点导出",
                self.files.len()
            ));
            self.toast_open = true;
            self.schedule_toast_autoclose();
        }
    }

    /// 「已加载文件」这类提示 5 秒后自动收起; 导出进度、错误提示不受影响.
    fn schedule_toast_autoclose(&mut self) {
        self.toast_id = self.toast_id.wrapping_add(1);
        self.toast_deadline = Some(Instant::now() + Duration::from_secs(5));
    }

    fn check_toast_autoclose(&mut self, ui: &mut Ui<'_>) {
        let Some(deadline) = self.toast_deadline else {
            return;
        };
        if Instant::now() >= deadline {
            self.toast_deadline = None;
            if self.stage == Stage::Ready
                && self.toast_open
                && self
                    .notice
                    .as_deref()
                    .map(|s| s.starts_with("已加载"))
                    .unwrap_or(false)
            {
                self.toast_open = false;
            }
        } else {
            ui.request_repaint_after(Duration::from_millis(200));
        }
    }

    /// 选一张表: 切到它所属的文件, 右侧列清单跟着更新.
    pub(crate) fn select_table(&mut self, file_ix: usize, table_ix: usize) {
        self.active = file_ix;
        self.selected = Some(table_ix);
        if let Some(item) = self.files.get(file_ix) {
            self.file = Some(item.path.clone());
        }
        self.column_filter.clear();
    }

    /// 切换右侧页签; 离开预览时若还在读取就取消, 已读到的结果保留.
    pub(crate) fn set_right_tab(&mut self, tab: RightTab) {
        if self.right_tab == tab {
            return;
        }
        self.right_tab = tab;
        if tab == RightTab::Columns && self.preview_loading {
            self.cancel_preview_loading();
        }
    }

    /// 重新读取当前表的预览(清掉前端缓存, worker 的字典页缓存仍保留).
    pub(crate) fn refresh_preview(&mut self) {
        self.cancel_preview_loading();
        self.preview_results.clear();
        self.preview_error = None;
        self.preview_values.clear();
        self.preview_columns.clear();
        self.preview_total = 0;
    }

    /// 取消正在进行的预览读取, 但不清掉已经显示的数据.
    fn cancel_preview_loading(&mut self) {
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_seq = self.preview_seq.wrapping_add(1);
        self.preview_cancel = Arc::new(AtomicBool::new(false));
        self.preview_loading = false;
        self.preview_key = None;
        self.polling = self.stage == Stage::Exporting
            || self.stage == Stage::Loading
            || self.export_wait_open.is_some()
            || self.preview_wait_open.is_some();
    }

    fn reset_preview(&mut self) {
        self.cancel_preview_loading();
        self.preview_error = None;
        self.preview_values.clear();
        self.preview_columns.clear();
        self.preview_total = 0;
        self.preview_wait_open = None;
        self.preview_results.clear();
    }

    fn preview_cache_key(&self, key: &PreviewKey) -> Option<PreviewCacheKey> {
        let item = self.files.get(key.file_ix)?;
        let table = item.tables.get(key.table_ix)?;
        Some(PreviewCacheKey {
            file: item.path.clone(),
            table: table.name.clone(),
            columns: key.columns.clone(),
        })
    }

    fn desired_preview_key(&self) -> Option<PreviewKey> {
        let table_ix = self.selected?;
        let item = self.files.get(self.active)?;
        item.tables.get(table_ix)?;
        let columns = self.columns_of_at(self.active, table_ix);
        if columns.is_empty() {
            return None;
        }
        Some(PreviewKey {
            file_ix: self.active,
            table_ix,
            columns,
        })
    }

    /// 每帧在预览页签里调用: 条件变了就重新请求一次.
    pub(crate) fn ensure_preview(&mut self) {
        if self.right_tab != RightTab::Preview {
            return;
        }
        if self.stage != Stage::Ready && self.stage != Stage::Done {
            return;
        }
        let desired = self.desired_preview_key();
        if desired == self.preview_key {
            return;
        }
        self.preview_cancel.store(true, Ordering::Relaxed);
        self.preview_seq = self.preview_seq.wrapping_add(1);
        let seq = self.preview_seq;
        self.preview_cancel = Arc::new(AtomicBool::new(false));
        self.preview_values.clear();
        self.preview_columns.clear();
        self.preview_total = 0;
        self.preview_error = None;
        self.preview_key = desired.clone();
        let Some(key) = desired else {
            self.preview_loading = false;
            return;
        };
        // 先把列名、总行数填上: 网格立刻有表头, 未读完的列显示占位
        self.preview_columns = key.columns.clone();
        self.preview_values = vec![None; key.columns.len()];
        self.preview_total = self
            .files
            .get(key.file_ix)
            .and_then(|f| f.tables.get(key.table_ix))
            .map(|t| t.rows)
            .unwrap_or(0);
        // 命中前端缓存: 直接恢复上次结果, 不再请求 worker
        if let Some(cache_key) = self.preview_cache_key(&key) {
            if let Some(pos) = self
                .preview_results
                .iter()
                .position(|(k, _)| *k == cache_key)
            {
                let entry = self.preview_results.remove(pos);
                self.preview_columns = entry.1.columns.clone();
                self.preview_values = entry.1.values.iter().cloned().map(Some).collect();
                self.preview_total = entry.1.total_rows;
                self.preview_results.push(entry);
                self.preview_loading = false;
                self.preview_error = None;
                self.preview_key = Some(key);
                return;
            }
        }
        self.preview_loading = true;
        if self.worker_loaded != Some(key.file_ix) {
            let Some(path) = self.files.get(key.file_ix).map(|f| f.path.clone()) else {
                self.preview_loading = false;
                return;
            };
            self.preview_wait_open = Some((key, seq, path.clone()));
            self.worker.send(Command::Open(path));
            self.polling = true;
            return;
        }
        self.send_preview_command(seq, key);
    }

    fn send_preview_command(&mut self, seq: u64, key: PreviewKey) {
        let Some(item) = self.files.get(key.file_ix) else {
            self.preview_loading = false;
            return;
        };
        let Some(table) = item.tables.get(key.table_ix) else {
            self.preview_loading = false;
            return;
        };
        self.worker.send(Command::Preview {
            seq,
            table: table.name.clone(),
            columns: key.columns.clone(),
            limit: PREVIEW_ROWS,
            cancel: self.preview_cancel.clone(),
        });
        self.preview_loading = true;
        self.polling = true;
    }

    /// 已经读完的预览列数.
    pub(crate) fn preview_loaded_columns(&self) -> usize {
        self.preview_values.iter().filter(|v| v.is_some()).count()
    }

    /// 预览当前能显示的数据行数(取已读完列的最大长度).
    pub(crate) fn preview_row_count(&self) -> usize {
        self.preview_values
            .iter()
            .filter_map(|v| v.as_ref())
            .map(Vec::len)
            .max()
            .unwrap_or(0)
    }

    /// 指定文件里这张表要导出的列名; 空的说明一列都没勾.
    pub(crate) fn columns_of_at(&self, file_ix: usize, table_ix: usize) -> Vec<String> {
        let Some(item) = self.files.get(file_ix) else {
            return Vec::new();
        };
        self.visible_columns_in(file_ix, table_ix)
            .into_iter()
            .filter(|(col, _)| {
                item.choice
                    .get(table_ix)
                    .and_then(|flags| flags.get(*col))
                    .copied()
                    .unwrap_or(false)
            })
            .map(|(_, row)| row.name)
            .collect()
    }

    pub(crate) fn included_entries(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (fi, item) in self.files.iter().enumerate() {
            for (ti, on) in item.included.iter().enumerate() {
                if *on {
                    out.push((fi, ti));
                }
            }
        }
        out
    }

    pub(crate) fn included_count(&self) -> usize {
        self.files
            .iter()
            .map(|f| f.included.iter().filter(|on| **on).count())
            .sum()
    }

    /// 勾选/取消一张表.
    pub(crate) fn toggle_table(&mut self, file_ix: usize, table_ix: usize, value: bool) {
        let mut path = None;
        if let Some(item) = self.files.get_mut(file_ix) {
            if let Some(slot) = item.included.get_mut(table_ix) {
                *slot = value;
            }
            if value {
                path = Some(item.path.clone());
            }
        }
        if let Some(path) = path {
            self.active = file_ix;
            self.selected = Some(table_ix);
            self.file = Some(path);
        }
    }

    pub(crate) fn set_all_tables(&mut self, value: bool) {
        for item in &mut self.files {
            for slot in &mut item.included {
                *slot = value;
            }
        }
    }

    pub(crate) fn toggle_file_expanded(&mut self, file_ix: usize) {
        if let Some(item) = self.files.get_mut(file_ix) {
            item.expanded = !item.expanded;
        }
    }

    pub(crate) fn set_all_expanded(&mut self, expanded: bool) {
        for item in &mut self.files {
            item.expanded = expanded;
        }
    }

    /// 导出所有勾选的表: 不弹路径框, 直接写到各自 pbix 同目录的 `<前缀><表名>.<格式>`.
    pub(crate) fn export_included(&mut self, ui: &mut Ui<'_>) {
        if self.stage == Stage::Exporting || self.stage == Stage::Loading {
            return;
        }

        let picked = self.included_entries();
        if picked.is_empty() {
            self.error = Some("至少勾一张表".into());
            self.toast_open = true;
            return;
        }

        for &(file_ix, table_ix) in &picked {
            if self.columns_of_at(file_ix, table_ix).is_empty() {
                let file_name = self
                    .files
                    .get(file_ix)
                    .and_then(|f| f.path.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let table_name = self
                    .files
                    .get(file_ix)
                    .and_then(|f| f.tables.get(table_ix))
                    .map(|t| t.name.clone())
                    .unwrap_or_default();
                self.error = Some(format!("「{file_name} · {table_name}」一列都没勾"));
                self.active = file_ix;
                self.selected = Some(table_ix);
                self.file = self.files.get(file_ix).map(|f| f.path.clone());
                self.toast_open = true;
                return;
            }
        }

        for &(file_ix, _) in &picked {
            if self
                .files
                .get(file_ix)
                .and_then(|f| f.path.parent())
                .is_none()
            {
                self.error = Some("找不到 pbix 所在目录".into());
                self.toast_open = true;
                return;
            }
        }

        let row_limit = match parse_row_limit(&self.settings.row_limit) {
            Ok(limit) => limit,
            Err(message) => {
                self.error = Some(message);
                self.toast_open = true;
                self.settings_nav = SettingsNav::Export;
                self.settings_open = true;
                return;
            }
        };
        self.export_limit = row_limit;
        if self.preview_loading {
            self.cancel_preview_loading();
        }
        // 预览正在切到别的文件时, worker 里装的不一定是当前导出文件, 让导出重新 Open 一次
        if self.preview_wait_open.is_some() {
            self.worker_loaded = None;
        }
        self.export_format = ExportFormat::from_setting(&self.settings.export_format);
        self.batch_format = self.export_format;
        self.settings.save();

        self.cancel = Arc::new(AtomicBool::new(false));
        self.cancel_requested = false;
        self.batch_errors.clear();
        self.batch_tables = 0;
        self.error = None;
        self.notice = None;
        self.batch_bytes = 0;
        self.batch_verified = true;
        self.queue = picked;
        self.queue_pos = 0;
        self.current_table = None;
        self.export_wait_open = None;
        self.rows_done = 0;
        self.rows_total = 0;
        self.segment = 0;
        self.segments = 0;
        self.preparing = None;
        self.verify_progress = None;
        self.stage = Stage::Exporting;
        self.toast_open = true;
        self.toast_deadline = None;

        self.stopwatch.start("耗时");
        if self.export_current() {
            self.polling = true;
        }
        ui.request_repaint();
    }

    /// 推进队列: 必要时先让 worker 打开对应 pbix, 再把当前的导出命令发出去.
    ///
    /// 返回 true 表示还在继续(等事件), false 表示已收尾或出错.
    fn export_current(&mut self) -> bool {
        let Some(&(file_ix, table_ix)) = self.queue.get(self.queue_pos) else {
            self.finish_batch();
            return false;
        };
        self.current_table = Some((file_ix, table_ix));
        if let Some(item) = self.files.get(file_ix) {
            self.active = file_ix;
            self.selected = Some(table_ix);
            self.file = Some(item.path.clone());
        }

        if self.worker_loaded != Some(file_ix) {
            self.export_wait_open = Some(file_ix);
            self.worker_loaded = None;
            self.rows_done = 0;
            let full_rows = self
                .files
                .get(file_ix)
                .and_then(|f| f.tables.get(table_ix))
                .map(|t| t.rows)
                .unwrap_or(0);
            self.rows_total = match self.export_limit {
                Some(limit) => full_rows.min(limit),
                None => full_rows,
            };
            self.segment = 0;
            self.segments = 0;
            self.preparing = None;
            self.verify_progress = None;
            let Some(path) = self.files.get(file_ix).map(|f| f.path.clone()) else {
                return false;
            };
            self.worker.send(Command::Open(path));
            self.polling = true;
            return true;
        }

        self.send_export_command(file_ix, table_ix)
    }

    fn send_export_command(&mut self, file_ix: usize, table_ix: usize) -> bool {
        let Some(item) = self.files.get(file_ix) else {
            return false;
        };
        let Some(table) = item.tables.get(table_ix).cloned() else {
            return false;
        };
        let Some(dir) = item.path.parent().map(Path::to_path_buf) else {
            self.fail_export("找不到 pbix 所在目录");
            return false;
        };
        let name = table.name.clone();
        let stem = if self.files.len() > 1 {
            let pbix_stem = item
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            format!(
                "{}{}_{}",
                safe_prefix(&self.settings.prefix),
                safe_file_stem(pbix_stem),
                safe_file_stem(&name)
            )
        } else {
            format!(
                "{}{}",
                safe_prefix(&self.settings.prefix),
                safe_file_stem(&name)
            )
        };
        let out = dir.join(format!("{stem}.{}", self.batch_format.extension()));

        // 同名文件先删掉: 免得旧文件比新结果长, 尾巴留在那里变成脏数据
        let _ = std::fs::remove_file(&out);

        let columns = self.columns_of_at(file_ix, table_ix);
        let csv = CsvOptions {
            delimiter: self.settings.delimiter_byte(),
            quote_all: self.settings.quote_all,
            crlf: self.settings.crlf,
            sanitize: if self.settings.sanitize_space {
                Sanitize::Space
            } else {
                Sanitize::None
            },
            null_text: self.settings.null_text.clone(),
            quote_to: if self.settings.quote_to_underscore {
                Some('_')
            } else {
                None
            },
        };

        self.rows_done = 0;
        self.rows_total = match self.export_limit {
            Some(limit) => table.rows.min(limit),
            None => table.rows,
        };
        self.segment = 0;
        self.segments = 0;
        self.verify_progress = None;
        let columns_count = columns.len();
        self.preparing = Some((1, columns_count, String::new()));
        self.current_table = Some((file_ix, table_ix));

        self.worker.send(Command::Export {
            table: name,
            columns,
            out,
            cancel: self.cancel.clone(),
            limit: self.export_limit,
            verify: self.settings.verify_after_export,
            format: self.batch_format,
            csv,
        });
        self.polling = true;
        true
    }

    fn fail_export(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.verify_progress = None;
        self.preparing = None;
        self.export_wait_open = None;
        self.stage = if self.files.is_empty() {
            Stage::Empty
        } else {
            Stage::Ready
        };
        self.queue.clear();
        self.queue_pos = 0;
        self.current_table = None;
        self.toast_open = true;
    }

    fn finish_batch(&mut self) {
        let done_count = self.queue.len();
        self.stage = Stage::Done;
        self.current_table = None;
        self.queue.clear();
        self.queue_pos = 0;
        self.verify_progress = None;
        self.preparing = None;
        self.export_wait_open = None;
        self.stopwatch.stop();
        let limit_note = self
            .export_limit
            .map(|n| format!(", 每张最多 {n} 行"))
            .unwrap_or_default();
        let verify_note = if self.batch_verified { ", 已校验" } else { "" };
        if done_count > 1 {
            self.notice = Some(format!(
                "已导出 {done_count} 张表{limit_note}{verify_note}"
            ));
        } else if self.export_limit.is_some() {
            self.notice = Some(format!("已导出 1 张表{limit_note}{verify_note}"));
        }
        // 一批导完就去开目录, 省一次手动找文件
        if self.settings.auto_open_folder {
            if let Some(dir) = self.file.as_deref().and_then(Path::parent) {
                let _ = std::process::Command::new("explorer").arg(dir).spawn();
            }
        }
        // 结束也留着, 用户点 × 才走
        self.toast_open = true;
    }

    pub(crate) fn request_cancel(&mut self) {
        let can_cancel = self.stage == Stage::Exporting
            || (self.batch_mode && self.stage == Stage::Loading);
        if !can_cancel {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel_requested = true;
    }

    /// 每帧调用: 把后台事件搬到主线程; 仍在轮询时请求 80ms 后重绘.
    fn poll_worker(&mut self, ui: &mut Ui<'_>) {
        if self.polling {
            ui.request_repaint_after(Duration::from_millis(80));
        }
        let events = self.worker.drain();
        if events.is_empty() {
            if self.polling && self.worker.is_finished() {
                if self.stage == Stage::Exporting
                    || self.stage == Stage::Loading
                    || self.export_wait_open.is_some()
                {
                    self.on_events(vec![Event::Failed {
                        stage: "导出",
                        message: "后台线程已退出, 没有返回结果".into(),
                    }]);
                } else if self.preview_loading {
                    self.preview_loading = false;
                    self.preview_error = Some("后台线程已退出, 没有返回结果".into());
                    self.polling = false;
                }
            }
            return;
        }
        self.on_events(events);
    }

    fn on_events(&mut self, events: Vec<Event>) {
        let mut finished = false;

        for event in events {
            match event {
                Event::Opened(path, tables) => {
                    // 1) 导出途中为切文件而打开模型
                    if let Some(file_ix) = self.export_wait_open {
                        let expected = self.files.get(file_ix).map(|f| f.path.as_path());
                        if expected == Some(path.as_path()) {
                            self.export_wait_open = None;
                            self.worker_loaded = Some(file_ix);
                            if self.cancel_requested {
                                self.queue.clear();
                                self.queue_pos = 0;
                                self.current_table = None;
                                self.stage = Stage::Ready;
                                self.error = None;
                                self.notice = Some("已取消, 未完成的文件已删除".into());
                                self.toast_open = true;
                                finished = true;
                            } else if !self.export_current() {
                                finished = true;
                            }
                            continue;
                        }
                    }
                    // 2) 预览需要切到另一个文件; 早先过期的 Opened 也在这里吃掉, 不能落到批量读取
                    if let Some((key, seq, wait_path)) = self.preview_wait_open.clone() {
                        if wait_path == path {
                            self.preview_wait_open = None;
                            self.worker_loaded = Some(key.file_ix);
                            if self.preview_seq == seq && self.preview_key.as_ref() == Some(&key) {
                                self.send_preview_command(seq, key);
                            }
                        }
                        continue;
                    }
                    // 3) 批量读取模型
                    if self.cancel_requested {
                        self.files.clear();
                        self.worker_loaded = None;
                        self.pending_pos = self.pending_files.len();
                        self.batch_mode = false;
                        self.file = None;
                        self.stage = Stage::Empty;
                        self.error = None;
                        self.notice = Some("已取消读取".into());
                        self.toast_open = true;
                        finished = true;
                        continue;
                    }
                    if self.file.as_ref() != Some(&path) {
                        continue;
                    }
                    let idx = self.files.len();
                    self.record_recent(&path);
                    self.files.push(new_loaded_file(path, tables));
                    self.worker_loaded = Some(idx);
                    self.pending_pos += 1;
                    if self.pending_pos < self.pending_files.len() {
                        self.load_next_pending();
                    } else {
                        self.finish_meta_loading();
                        finished = true;
                    }
                }
                Event::PreviewColumn { seq, index, values } => {
                    if seq == self.preview_seq {
                        if let Some(slot) = self.preview_values.get_mut(index) {
                            *slot = Some(values);
                        }
                    }
                }
                Event::PreviewReady {
                    seq,
                    columns,
                    rows,
                    total_rows,
                } => {
                    if seq == self.preview_seq {
                        let values: Vec<Vec<Option<String>>> = (0..columns.len())
                            .map(|ci| {
                                rows.iter()
                                    .map(|row| row.get(ci).cloned().unwrap_or(None))
                                    .collect()
                            })
                            .collect();
                        if let Some(key) = self.preview_key.clone() {
                            if let Some(cache_key) = self.preview_cache_key(&key) {
                                let snapshot = PreviewSnapshot {
                                    columns: columns.clone(),
                                    values: values.clone(),
                                    total_rows,
                                };
                                self.preview_results.retain(|(k, _)| *k != cache_key);
                                if self.preview_results.len() >= PREVIEW_RESULTS_MAX {
                                    self.preview_results.remove(0);
                                }
                                self.preview_results.push((cache_key, snapshot));
                            }
                        }
                        self.preview_loading = false;
                        self.preview_error = None;
                        self.preview_columns = columns;
                        self.preview_values = values.into_iter().map(Some).collect();
                        self.preview_total = total_rows;
                    }
                }
                Event::PreviewFailed { seq, message } => {
                    if seq == self.preview_seq {
                        self.preview_loading = false;
                        self.preview_error = Some(message);
                        self.preview_values.clear();
                        self.preview_columns.clear();
                    }
                }
                Event::Preparing {
                    column,
                    columns,
                    name,
                } => {
                    self.preparing = Some((column, columns, name));
                }
                Event::Progress {
                    rows,
                    total,
                    segment,
                    segments,
                } => {
                    self.rows_done = rows;
                    if total > 0 {
                        self.rows_total = total;
                    }
                    self.segment = segment;
                    self.segments = segments;
                    self.verify_progress = None;
                    self.preparing = None;
                }
                Event::Verifying { bytes, total } => {
                    self.preparing = None;
                    self.verify_progress = Some((bytes, total));
                }
                Event::Exported(summary) => {
                    let done_ix = self.current_table;
                    self.verify_progress = None;

                    if summary.cancelled {
                        let _ = std::fs::remove_file(&summary.out);
                        self.rows_done = 0;
                        self.stage = Stage::Ready;
                        self.error = None;
                        self.notice = Some("已取消, 未完成的文件已删除".into());
                        self.queue.clear();
                        self.queue_pos = 0;
                        self.current_table = None;
                        self.export_wait_open = None;
                        self.toast_open = true;
                        finished = true;
                    } else {
                        self.batch_bytes += summary.bytes;
                        self.batch_tables += 1;
                        self.batch_verified &= summary.verified;
                        self.rows_done = summary.rows;
                        if let Some((file_ix, table_ix)) = done_ix {
                            if let Some(slot) = self
                                .files
                                .get_mut(file_ix)
                                .and_then(|f| f.exported.get_mut(table_ix))
                            {
                                *slot = Some(summary);
                            }
                        }

                        self.queue_pos += 1;
                        if self.queue_pos < self.queue.len() {
                            if !self.export_current() {
                                finished = true;
                            }
                        } else {
                            self.finish_batch();
                            finished = true;
                        }
                    }
                }
                Event::Failed { stage, message } => {
                    if self.preview_wait_open.is_some()
                        && self.stage != Stage::Exporting
                        && !self.cancel_requested
                    {
                        if let Some((key, seq, _)) = self.preview_wait_open.take() {
                            self.worker_loaded = None;
                            if seq == self.preview_seq && self.preview_key.as_ref() == Some(&key) {
                                self.preview_loading = false;
                                self.preview_error = Some(message);
                            }
                        }
                        continue;
                    }
                    self.verify_progress = None;
                    self.preparing = None;
                    if self.stage == Stage::Exporting || self.export_wait_open.is_some() {
                        self.fail_export(format!("{stage}失败: {message}"));
                        finished = true;
                    } else if self.cancel_requested {
                        self.files.clear();
                        self.worker_loaded = None;
                        self.pending_pos = self.pending_files.len();
                        self.batch_mode = false;
                        self.file = None;
                        self.stage = Stage::Empty;
                        self.error = None;
                        self.notice = Some("已取消读取".into());
                        self.toast_open = true;
                        finished = true;
                    } else {
                        let pbix_name = self
                            .file
                            .as_deref()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        self.batch_errors
                            .push(format!("{pbix_name}: {stage}失败: {message}"));
                        self.worker_loaded = None;
                        self.pending_pos += 1;
                        if self.pending_pos < self.pending_files.len() {
                            self.load_next_pending();
                        } else {
                            self.finish_meta_loading();
                            finished = true;
                        }
                    }
                }
            }
        }

        if finished {
            self.polling = false;
            self.cancel_requested = false;
            self.stopwatch.stop();
        }
        let busy = self.stage == Stage::Exporting
            || self.stage == Stage::Loading
            || self.preview_loading
            || self.preview_wait_open.is_some()
            || self.export_wait_open.is_some();
        self.polling = busy;
    }

    pub(crate) fn percent(&self) -> f32 {
        if let Some((read, total)) = self.verify_progress {
            if total > 0 {
                return (read as f64 / total as f64 * 100.).min(100.) as f32;
            }
        }
        if self.rows_total == 0 {
            return 0.;
        }
        (self.rows_done as f64 / self.rows_total as f64 * 100.) as f32
    }

    /// 提示条第一行: 一句话说清现在在干什么.空字符串表示没什么可提示的.
    pub(crate) fn toast_title(&self) -> String {
        if self.stage == Stage::Exporting {
            let (name, cur_file) = match self.current_table {
                Some((fi, ti)) => (
                    self.files
                        .get(fi)
                        .and_then(|f| f.tables.get(ti))
                        .map(|t| t.name.clone())
                        .unwrap_or_default(),
                    fi,
                ),
                None => (String::new(), 0),
            };
            let table_progress = format!("{}/{}", self.queue_pos + 1, self.queue.len());

            if self.cancel_requested {
                if self.files.len() > 1 {
                    format!("正在取消批量导出 · {name}")
                } else {
                    format!("正在取消 {name}")
                }
            } else if self.verify_progress.is_some() {
                if self.files.len() > 1 {
                    format!(
                        "正在校验 CSV · 文件 {}/{} · {name} · {table_progress}",
                        cur_file + 1,
                        self.files.len()
                    )
                } else {
                    format!("正在校验 CSV · {name} · {table_progress}")
                }
            } else if self.files.len() > 1 {
                format!(
                    "正在批量导出 · 文件 {}/{} · {name} · 表 {table_progress}",
                    cur_file + 1,
                    self.files.len()
                )
            } else {
                format!("正在导出 {name} · {table_progress}")
            }
        } else if self.batch_mode && self.stage == Stage::Loading {
            format!(
                "正在读取 · 文件 {}/{}",
                self.pending_pos + 1,
                self.pending_len
            )
        } else if let Some(error) = &self.error {
            error.clone()
        } else if let Some(notice) = &self.notice {
            notice.clone()
        } else if self.stage == Stage::Done {
            format!(
                "已导出 {} 张表 · {}{}",
                self.batch_tables,
                bytes(self.batch_bytes),
                if self.batch_verified {
                    " · 校验通过"
                } else {
                    ""
                }
            )
        } else {
            String::new()
        }
    }

    /// 提示条第二行, 只在导出中有内容: 建流报列, 写行报行数.
    pub(crate) fn toast_detail(&self) -> String {
        if self.batch_mode && self.stage == Stage::Loading {
            return "正在解压并读取模型".to_string();
        }
        if self.stage != Stage::Exporting {
            return String::new();
        }
        if self.export_wait_open.is_some() {
            return "正在读取模型".to_string();
        }

        if let Some((read, total)) = self.verify_progress {
            let pct = if total > 0 {
                (read as f64 / total as f64 * 100.).min(100.)
            } else {
                0.
            };
            return format!(
                "校验 CSV · {} / {} · {:.0}%",
                bytes(read),
                bytes(total),
                pct
            );
        }

        if let Some((column, columns, col_name)) = &self.preparing {
            if col_name.is_empty() {
                format!("正在准备第 {column}/{columns} 列")
            } else {
                format!("正在准备第 {column}/{columns} 列 {col_name}")
            }
        } else if self.segments == 0 {
            format!("{} / {} 行", count(self.rows_done), count(self.rows_total))
        } else {
            format!(
                "{} / {} 行 · 段 {} / {}",
                count(self.rows_done),
                count(self.rows_total),
                self.segment,
                self.segments
            )
        }
    }

    pub(crate) fn on_dropped(&mut self, paths: &[PathBuf]) {
        let files: Vec<PathBuf> = paths
            .iter()
            .flat_map(|p| expand_pbix_path(p))
            .collect();
        if files.is_empty() {
            return;
        }
        if files.len() > 1 {
            self.load_files(files);
        } else if let Some(path) = files.into_iter().next() {
            self.load(path);
        }
    }

    pub(crate) fn open_folder_of_file(&self) {
        if let Some(dir) = self.file.as_deref().and_then(Path::parent) {
            let _ = std::process::Command::new("explorer").arg(dir).spawn();
        }
    }
}

impl App for AppState {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        crate::win_frame::ensure(ui);
        self.poll_file_dialogs(ui);
        let dropped: Vec<PathBuf> = ui.dropped_files().to_vec();
        if !dropped.is_empty() {
            self.on_dropped(&dropped);
        }
        self.poll_updates(ui);
        self.poll_worker(ui);
        self.check_toast_autoclose(ui);
        if self.stopwatch.running {
            ui.request_repaint_after(Duration::from_millis(200));
        }
        crate::ui::render(self, ui);
    }

    fn close_requested(&mut self, _window: cpui::Window) -> bool {
        true
    }
}

fn is_pbix(path: &Path) -> bool {
    path.extension()
        .map(|ext| ext.eq_ignore_ascii_case("pbix"))
        .unwrap_or(false)
}

/// 拖入的文件展开成 pbix 列表.
fn expand_pbix_path(path: &Path) -> Vec<PathBuf> {
    if is_pbix(path) {
        vec![path.to_path_buf()]
    } else {
        Vec::new()
    }
}

pub(crate) fn count(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (ix, ch) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub(crate) fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut size = value as f64;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// 前缀用户可以随便打, 这里只做两件事: 去掉文件名里不能出现的字符, 空的退回 `p2c_`.
fn safe_prefix(prefix: &str) -> String {
    let cleaned: String = prefix
        .chars()
        .filter(|ch| !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    if cleaned.trim().is_empty() {
        default_prefix()
    } else {
        cleaned
    }
}

/// 表名里可能有 `/` `:` 这类不能进文件名的字符.
fn safe_file_stem(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect()
}

/// 高位为 0 就不写那个字段: 59 秒内只写秒, 满 60 秒才带分, 满 60 分才带时.
pub(crate) fn format_uptime(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    let (hours, minutes, seconds) = (total / 3600, (total % 3600) / 60, total % 60);
    if hours > 0 {
        format!("{hours} 时 {minutes} 分 {seconds} 秒")
    } else if minutes > 0 {
        format!("{minutes} 分 {seconds} 秒")
    } else {
        format!("{seconds} 秒")
    }
}

/// 高频为 0 的字段不写: 只给"上次检查"这种一句话用的相对时间.
pub(crate) fn format_ago(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 5 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs} 秒前")
    } else if secs < 3600 {
        format!("{} 分前", secs / 60)
    } else {
        format!("{} 小时前", secs / 3600)
    }
}