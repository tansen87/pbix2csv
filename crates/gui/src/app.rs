//! 主界面.
//!
//! 一个窗口做一件事: 选 pbix → 选表与列 → 导出.所有耗时操作都交给 `worker` 线程,
//! 这里只维护阶段状态和要显示的内容.
//!
//! 标题栏是自己画的(36px): 系统标题栏用 `appears_transparent` 关掉,
//! 左边字标、中间是拖拽区、右边三个窗口按钮各挂一个 `WindowControlArea`,
//! 最小化/最大化/关闭在 Windows 上由系统的命中测试负责, `on_click` 只是其他平台的兜底.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable};
use gpui_kit::*;
use pbix2csv_core::csv::{CsvOptions, Sanitize};
use serde::{Deserialize, Serialize};

use crate::worker::{Command, Event, ExportFormat, ExportSummary, TableView, Worker};

#[derive(Clone, Copy, PartialEq)]
enum Stage {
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
#[derive(Clone, Copy, PartialEq, Default)]
enum SettingsNav {
    #[default]
    Appearance,
    Export,
    Update,
    About,
}

fn default_true() -> bool {
    true
}

/// 跨会话记住的东西.路径存不了时静默跳过, 不让它影响主流程.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    last_dir: Option<PathBuf>,
    #[serde(default = "default_true")]
    include_hidden: bool,
    /// 每个字段都加引号(true) / 只在必要时加(false); 默认只加必要的
    #[serde(default)]
    quote_all: bool,
    /// 字段内的双引号换成 `_`(true) / 按标准双写成 `""`(false); 默认换成下划线
    #[serde(default = "default_true")]
    quote_to_underscore: bool,
    /// 行尾用 CRLF(true) / LF(false)
    #[serde(default = "default_true")]
    crlf: bool,
    /// 字段之间用什么隔开: `,` / `|` / `;`
    #[serde(default = "default_delimiter")]
    delimiter: String,
    /// 字段里的 CR / LF / TAB 换成空格; 只认行的下游工具靠这一项防错行
    #[serde(default = "default_true")]
    sanitize_space: bool,
    /// 每张表最多导多少行(纯数字文本); 留空表示不限
    #[serde(default)]
    row_limit: String,
    /// 导出格式: csv / parquet
    #[serde(default = "default_export_format")]
    export_format: String,
    /// 导出后重读 CSV 校验并写 manifest
    #[serde(default = "default_true")]
    verify_after_export: bool,
    #[serde(default)]
    null_text: String,
    /// 上次用的主题: true 暗色 / false 亮色
    #[serde(default)]
    dark: bool,
    /// 导出文件名前缀, 默认 `p2c_`
    #[serde(default = "default_prefix")]
    prefix: String,
    /// 一批导完自动打开所在文件夹
    #[serde(default)]
    auto_open_folder: bool,
    /// 启动时静默查一次有没有新版本
    #[serde(default = "default_true")]
    auto_check_update: bool,
    /// 上次自动检查的日期(`2026-12-15`), 用来做"每天最多查一次"
    #[serde(default)]
    update_checked_on: String,
    /// 从哪个源查更新: `github` / `gitee`
    #[serde(default = "default_update_source")]
    update_source: String,
    /// 最近打开过的 pbix 路径(新的在前, 最多 10 条)
    #[serde(default)]
    recent_files: Vec<String>,
}

fn default_update_source() -> String {
    "github".to_string()
}

fn default_prefix() -> String {
    "p2c_".to_string()
}

fn default_delimiter() -> String {
    ",".to_string()
}

fn default_export_format() -> String {
    "csv".to_string()
}

/// 把界面上的"行数上限"文本解析成行数; 空(或只有分隔符)表示不限.
fn parse_row_limit(text: &str) -> Result<Option<u64>, String> {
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
fn delimiter_index(delimiter: &str) -> usize {
    match delimiter {
        "|" => 1,
        ";" => 2,
        "^" => 3,
        _ => 0,
    }
}

/// 建一个只有几行的下拉状态; 这些选项都是常量, 不用搜索.
fn select_state(
    window: &mut Window,
    cx: &mut Context<PbixApp>,
    items: Vec<&'static str>,
    index: usize,
) -> Entity<SelectState<SearchableVec<&'static str>>> {
    cx.new(|cx| {
        SelectState::new(
            SearchableVec::new(items),
            Some(gpui_kit::component::IndexPath::default().row(index)),
            window,
            cx,
        )
    })
}

/// 今天的本地日期, 形如 `2026-12-15`.
///
/// "每天只查一次"按本地日历算, 不是"距上次 24 小时"——早上开机就该查得到.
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
        // Howard Hinnant 的 civil_from_days: 把"1970 起的第几天"换成公历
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

/// 开窗前读一次记住的主题; 主题铺早了才没有首帧闪白.
pub fn initial_dark() -> bool {
    Settings::load().dark
}

impl Settings {
    /// 设置文件是手改得了的, 认不出的值退回逗号, 别把导出搞崩.
    fn delimiter_byte(&self) -> u8 {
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
    fn path() -> Option<PathBuf> {
        Some(crate::paths::data_dir().join("settings.json"))
    }

    fn load() -> Self {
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

    fn save(&self) {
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
enum UpdatePhase {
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

/// 树列表头"全部展开/全部收起"小图标(Lucide chevrons-up-down / chevrons-down-up).
const EXPAND_ALL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 15 5 5 5-5"/><path d="m7 9 5-5 5 5"/></svg>"#;
const COLLAPSE_ALL_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m7 20 5-5 5 5"/><path d="m7 4 5 5 5-5"/></svg>"#;
/// 空页面投放区图标: 上传箭头 + 最近文件图标(Lucide upload / file).
const UPLOAD_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M12 16V4"/><path d="m7 9 5-5 5 5"/><path d="M4 16v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/></svg>"#;
const FILE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6"/></svg>"#;

/// Gitee 官方图标(24 视窗, currentColor); 组件内置图标包里没有, 用内联 SVG 字节.
const GITEE_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><path d="M11.984 0A12 12 0 0 0 0 12a12 12 0 0 0 12 12a12 12 0 0 0 12-12A12 12 0 0 0 12 0zm6.09 5.333c.328 0 .593.266.592.593v1.482a.594.594 0 0 1-.593.592H9.777c-.982 0-1.778.796-1.778 1.778v5.63c0 .327.266.592.593.592h5.63c.982 0 1.778-.796 1.778-1.778v-.296a.593.593 0 0 0-.592-.593h-4.15a.59.59 0 0 1-.592-.592v-1.482a.593.593 0 0 1 .593-.592h6.815c.327 0 .593.265.593.592v3.408a4 4 0 0 1-4 4H5.926a.593.593 0 0 1-.593-.593V9.778a4.444 4.444 0 0 1 4.445-4.444h8.296Z"/></svg>"#;

/// 从哪个源查版本. 两边都是公开仓库, 只需要匿名读.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum UpdateSource {
    Github,
    Gitee,}

impl UpdateSource {
    fn label(self) -> &'static str {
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

    fn home(self) -> &'static str {
        match self {
            Self::Github => "https://github.com/tansen87/pbix2csv",
            Self::Gitee => "https://gitee.com/tansen87/pbix2csv",
        }
    }

    /// 设置文件里存的是小写名字, 手改错了就退回 GitHub.
    fn from_setting(text: &str) -> Self {
        match text {
            "gitee" => Self::Gitee,
            _ => Self::Github,
        }
    }

    fn as_setting(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitee => "gitee",
        }
    }
}

/// 导出规则下拉里的文字; 符号直接写进标签, 下拉收起时也能看见用的是哪个
const DELIMITER_LABELS: [&str; 4] = ["逗号 ,", "竖线 |", "分号 ;", "尖角号 ^"];
const QUOTE_LABELS: [&str; 2] = ["全部字段", "仅必要"];
const QUOTE_CHAR_LABELS: [&str; 2] = ["双写 \"\"", "下划线 _"];
const EOL_LABELS: [&str; 2] = ["CRLF", "LF"];
const SPACE_LABELS: [&str; 2] = ["保留原样", "换成空格"];

/// 输入框和下拉框共用一个宽度, 右栏就有一列整齐的控件
const FIELD_W: f32 = 132.;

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
///
/// 自己是 windows 子系统所以没有控制台, 但子进程是控制台程序, 系统会为它新开一个
/// 控制台窗口, 表现就是点"检查更新"时闪一个黑框.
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
///
/// 返回 `Ok(None)` 表示"仓库还没发过版本"(HTTP 404), 和"检查失败"要分开说.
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
fn format_mb(bytes: u64) -> String {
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
///
/// 不引 `sha2`, 用系统自带的 `certutil -hashfile` 算, 少一个依赖.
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

/// 发布说明只留前几行: 卡片只有 288 宽, 一整篇 changelog 会把它撑爆.
fn notes_preview(notes: &str) -> String {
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
struct LoadedFile {
    path: PathBuf,
    tables: Vec<TableView>,
    /// 树节点展开状态; 默认展开
    expanded: bool,
    /// 与 `tables` 对齐: 这张表要不要导出
    included: Vec<bool>,
    /// 与 `tables[i].columns` 对齐的勾选状态
    choice: Vec<Vec<bool>>,
    /// 每张表上次导出的结果, 用来在列表里打标记
    exported: Vec<Option<ExportSummary>>,
}

fn new_loaded_file(path: PathBuf, tables: Vec<TableView>) -> LoadedFile {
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

pub struct PbixApp {
    worker: Arc<Worker>,
    settings: Settings,
    /// 当前主题是不是暗色; 和 `settings.dark` 同步, 但要能立刻用于渲染
    dark: bool,
    /// 右栏标题显示的路径: 当前选中的表所在文件, 或者正在读取的文件
    file: Option<PathBuf>,
    /// 已经读完的文件; 单文件时只有一项
    files: Vec<LoadedFile>,
    /// 当前右侧列清单对应 `files[active]`
    active: usize,
    /// 右侧栏正在看哪张表的列(当前文件内下标)
    selected: Option<usize>,
    /// 本次导出要跑的表(文件下标, 表下标), 以及跑到第几个
    queue: Vec<(usize, usize)>,
    queue_pos: usize,
    /// 正在写的那张表(文件下标, 表下标)
    current_table: Option<(usize, usize)>,
    /// 后台线程当前装的是哪个文件
    worker_loaded: Option<usize>,
    /// 导出时正在等 worker 打开第几个文件
    export_wait_open: Option<usize>,
    /// 本批已写出的总字节
    batch_bytes: u64,
    /// 本批已经写完几张
    batch_tables: usize,
    /// 本批已写完的表是否都通过了导出后校验
    batch_verified: bool,
    /// 批量选择后正在逐个读取元数据的 pbix 队列
    batch_mode: bool,
    pending_files: Vec<PathBuf>,
    pending_pos: usize,
    /// 批量读取时失败的文件及原因
    batch_errors: Vec<String>,
    /// 底部提示条是否显示; 只有用户点 × 才关
    toast_open: bool,
    /// 提示条的自动关闭计时编号, 避免旧计时器关掉后来的新提示
    toast_id: u64,
    stage: Stage,
    rows_done: u64,
    rows_total: u64,
    segment: usize,
    segments: usize,
    /// 建流阶段: 正在准备第几列(共几列)、列名; None 表示已经在写行了
    preparing: Option<(usize, usize, String)>,
    /// 校验 CSV 阶段的进度(已读字节, 总字节); None 表示还没进入校验
    verify_progress: Option<(u64, u64)>,
    error: Option<String>,
    /// 一次性提示(例如"已取消"), 下次操作时清掉
    notice: Option<String>,
    cancel: Arc<AtomicBool>,
    cancel_requested: bool,
    polling: bool,
    null_input: Entity<InputState>,
    /// 设置里「行数上限」的输入框; 空表示不限
    limit_input: Entity<InputState>,
    /// 本次导出生效的行数上限(开导时解析一次, 导出途中改设置不影响当前这批)
    export_limit: Option<u64>,
    /// 当前下拉选中的导出格式(下一次导出生效)
    export_format: ExportFormat,
    /// 这一批导出固定用的格式; 导出途中改下拉不影响当前队列
    batch_format: ExportFormat,
    /// 标题栏导出按钮左边的格式下拉: CSV / Parquet
    format_select: Entity<SelectState<SearchableVec<&'static str>>>,
    /// 列清单上方的搜索框; 只过滤显示, 不改勾选
    column_filter: Entity<InputState>,
    /// 左侧表列表上方的搜索框
    table_filter: Entity<InputState>,
    /// 检查更新的阶段; 只有点开那张卡片才会去查
    update: UpdatePhase,
    /// 上次查完的时刻, 用来显示"x 秒前"
    update_checked_at: Option<Instant>,
    /// 更新卡片现在是不是开着; 用来把"刚打开"和"渲染时又报了一次 open"分开
    update_open: bool,
    /// 设置窗口开着吗
    settings_open: bool,
    /// 设置弹窗左栏当前选中的分类
    settings_nav: SettingsNav,
    /// 设置里的文件名前缀输入框
    prefix_input: Entity<InputState>,
    /// 设置页顶部的搜索框
    settings_search: Entity<InputState>,
    /// 导出规则的五组下拉: 分隔符 / 引号 / 引号字符 / 换行 / 字段内换行
    delimiter_select: Entity<SelectState<SearchableVec<&'static str>>>,
    quote_select: Entity<SelectState<SearchableVec<&'static str>>>,
    quote_char_select: Entity<SelectState<SearchableVec<&'static str>>>,
    eol_select: Entity<SelectState<SearchableVec<&'static str>>>,
    space_select: Entity<SelectState<SearchableVec<&'static str>>>,
    stopwatch: Entity<Stopwatch>,
    table_scroll: ScrollHandle,
    column_scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    _window_closed: Subscription,
}

impl PbixApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // 关掉最后一个窗口就退出进程, 否则窗口没了进程还挂在任务栏里
        let window_closed = cx.on_window_closed(|cx, _| cx.quit());

        let settings = Settings::load();
        let dark = settings.dark;
        let null_text = settings.null_text.clone();

        let null_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("例如 NULL")
                .default_value(null_text)
        });

        let stopwatch = cx.new(|_| Stopwatch::new());

        let column_filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索列名"));
        // 输入框自己是个实体, 敲字只会通知它; 这里订阅一次, 好让列表跟着重画
        cx.observe(&column_filter, |_, _, cx| cx.notify()).detach();

        let table_filter = cx.new(|cx| InputState::new(window, cx).placeholder("搜索表名"));
        cx.observe(&table_filter, |_, _, cx| cx.notify()).detach();

        let settings_search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索设置"));
        cx.observe(&settings_search, |_, _, cx| cx.notify()).detach();

        let limit_now = settings.row_limit.clone();
        let limit_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("留空则不限行数")
                .default_value(limit_now)
        });
        // 和前缀一样边打边存; 非法内容在点导出时再拦
        cx.observe(&limit_input, |view, _, cx| {
            let value = view.limit_input.read(cx).value().to_string();
            if view.settings.row_limit != value {
                view.settings.row_limit = value;
                view.settings.save();
                cx.notify();
            }
        })
        .detach();

        let prefix_now = settings.prefix.clone();
        let prefix_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("p2c_")
                .default_value(prefix_now)
        });
        // 前缀是边打边存的: 没有"保存"按钮, 关掉设置也不该丢
        cx.observe(&prefix_input, |view, _, cx| {
            let value = view.prefix_input.read(cx).value().to_string();
            if view.settings.prefix != value {
                view.settings.prefix = value;
                view.settings.save();
                cx.notify();
            }
        })
        .detach();

        // 导出规则的五组下拉: 初始选中项按当前设置取, 之后靠 SelectEvent 回写
        let delimiter_select = select_state(
            window,
            cx,
            DELIMITER_LABELS.to_vec(),
            delimiter_index(&settings.delimiter),
        );
        let quote_select = select_state(
            window,
            cx,
            QUOTE_LABELS.to_vec(),
            if settings.quote_all { 0 } else { 1 },
        );
        let quote_char_select = select_state(
            window,
            cx,
            QUOTE_CHAR_LABELS.to_vec(),
            if settings.quote_to_underscore { 1 } else { 0 },
        );
        let eol_select = select_state(
            window,
            cx,
            EOL_LABELS.to_vec(),
            if settings.crlf { 0 } else { 1 },
        );
        let space_select = select_state(
            window,
            cx,
            SPACE_LABELS.to_vec(),
            if settings.sanitize_space { 1 } else { 0 },
        );
        let export_format = ExportFormat::from_setting(&settings.export_format);
        let format_select = select_state(
            window,
            cx,
            vec!["CSV", "Parquet"],
            if export_format == ExportFormat::Parquet { 1 } else { 0 },
        );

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
            batch_errors: Vec::new(),
            toast_open: false,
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
            null_input,
            limit_input,
            export_limit: None,
            export_format,
            batch_format: export_format,
            format_select,
            column_filter,
            table_filter,
            update: UpdatePhase::Idle,
            update_checked_at: None,
            update_open: false,
            settings_open: false,
            settings_nav: SettingsNav::Appearance,
            prefix_input,
            settings_search,
            delimiter_select,
            quote_select,
            quote_char_select,
            eol_select,
            space_select,
            stopwatch,
            table_scroll: ScrollHandle::new(),
            column_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            _window_closed: window_closed,
        };
        // 下拉选中即写回设置: 只认 Confirm(Some(..)), 收起菜单/清空不当作改动
        cx.subscribe(
            &app.delimiter_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    let delimiter = match *label {
                        "竖线 |" => "|",
                        "分号 ;" => ";",
                        "尖角号 ^" => "^",
                        _ => ",",
                    };
                    view.set_delimiter(delimiter.to_string(), cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &app.quote_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    view.set_quote_all(*label == "全部字段", cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &app.quote_char_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    view.set_quote_to_underscore(*label == "下划线 _", cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &app.eol_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    view.set_crlf(*label == "CRLF", cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &app.space_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    view.set_sanitize_space(*label == "换成空格", cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &app.format_select,
            |view, _, event: &SelectEvent<SearchableVec<&'static str>>, cx| {
                if let SelectEvent::Confirm(Some(label)) = event {
                    let format = if *label == "Parquet" {
                        ExportFormat::Parquet
                    } else {
                        ExportFormat::Csv
                    };
                    view.set_export_format(format, cx);
                }
            },
        )
        .detach();

        // 开了"启动时自动检查"就先静默查一次; 同一天只查一次, 别每次开窗都去烦 GitHub
        if app.settings.auto_check_update && app.settings.update_checked_on != today_stamp() {
            app.start_update_check(cx);
        }
        app
    }

    fn visible_columns_in(&self, file_ix: usize, table_ix: usize) -> Vec<(usize, ColumnRow)> {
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
                    ColumnRow {
                        name: c.name.clone(),
                        ty: c.ty.clone(),
                        hidden: c.hidden,
                    },
                )
            })
            .collect()
    }

    fn visible_columns(&self, table_ix: usize) -> Vec<(usize, ColumnRow)> {
        self.visible_columns_in(self.active, table_ix)
    }

    fn selected_column_count(&self) -> usize {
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

    fn select_all_columns(&mut self, value: bool, cx: &mut Context<Self>) {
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
        cx.notify();
    }

    fn toggle_column(&mut self, table_ix: usize, col: usize, value: bool, cx: &mut Context<Self>) {
        if let Some(item) = self.files.get_mut(self.active) {
            if let Some(flags) = item.choice.get_mut(table_ix) {
                if let Some(slot) = flags.get_mut(col) {
                    *slot = value;
                }
            }
        }
        cx.notify();
    }

    fn toggle_hidden(&mut self, value: bool, cx: &mut Context<Self>) {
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
        cx.notify();
    }

    fn set_quote_all(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.settings.quote_all == value {
            return;
        }
        self.settings.quote_all = value;
        self.settings.save();
        cx.notify();
    }

    fn set_quote_to_underscore(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.settings.quote_to_underscore == value {
            return;
        }
        self.settings.quote_to_underscore = value;
        self.settings.save();
        cx.notify();
    }

    /// 表 / 列共用的一格总开关, 替掉原来的"全选 + 全不选"两个按钮.
    ///
    /// 三态一次说清: 全选是实心勾, 选了一部分是实心横杠, 一个没选是空格子.
    /// 点一下在"全选"和"全不选"之间切; 想只取消某几行, 用行上的勾.
    fn render_select_toggle(
        &self,
        id: &'static str,
        all: bool,
        some: bool,
        columns: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let primary = cx.theme().primary;
        let fg = cx.theme().primary_foreground;
        let border = cx.theme().border;
        let card = cx.theme().secondary;
        let disabled = self.stage == Stage::Exporting;

        let mut box_el = div()
            .id(id)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .w(px(16.))
            .h(px(16.))
            .rounded(px(4.))
            .border_1()
            .border_color(if all || some { primary } else { border })
            .bg(if all || some { primary } else { card });

        if all {
            box_el = box_el.child(Icon::new(IconName::Check).xsmall().text_color(fg));
        } else if some {
            box_el = box_el
                .child(div().w(px(7.)).h(px(1.5)).rounded_full().bg(fg));
        }

        if disabled {
            return box_el.opacity(0.5).into_any_element();
        }

        box_el
            .cursor_pointer()
            .hover(move |style| style.border_color(primary))
            .on_click(cx.listener(move |view, _, _, cx| {
                let next = !all;
                if columns {
                    view.select_all_columns(next, cx);
                } else {
                    view.set_all_tables(next, cx);
                }
            }))
            .into_any_element()
    }

    fn set_crlf(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.settings.crlf == value {
            return;
        }
        self.settings.crlf = value;
        self.settings.save();
        cx.notify();
    }

    fn set_delimiter(&mut self, value: String, cx: &mut Context<Self>) {
        if self.settings.delimiter == value {
            return;
        }
        self.settings.delimiter = value;
        self.settings.save();
        cx.notify();
    }

    fn set_sanitize_space(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.settings.sanitize_space == value {
            return;
        }
        self.settings.sanitize_space = value;
        self.settings.save();
        cx.notify();
    }

    /// 设置窗口的开关; 打开时把前缀输入框对齐到当前值.
    fn set_settings_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.settings_open = open;
        cx.notify();
    }

    fn set_settings_nav(&mut self, nav: SettingsNav, cx: &mut Context<Self>) {
        if self.settings_nav == nav {
            return;
        }
        self.settings_nav = nav;
        cx.notify();
    }

    fn set_auto_open_folder(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.auto_open_folder = value;
        self.settings.save();
        cx.notify();
    }

    fn set_export_format(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        if self.export_format == format {
            return;
        }
        self.export_format = format;
        self.settings.export_format = format.as_str().to_string();
        self.settings.save();
        cx.notify();
    }

    fn set_verify_after_export(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.settings.verify_after_export == value {
            return;
        }
        self.settings.verify_after_export = value;
        self.settings.save();
        cx.notify();
    }

    fn set_auto_check_update(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.auto_check_update = value;
        self.settings.save();
        cx.notify();
    }

    /// 换源之后把结果清掉: 上一个源的"已是最新"放在新源上没有任何意义.
    fn set_update_source(&mut self, value: UpdateSource, cx: &mut Context<Self>) {
        if self.settings.update_source == value.as_setting() {
            return;
        }
        self.settings.update_source = value.as_setting().to_string();
        self.settings.save();
        self.update = UpdatePhase::Idle;
        self.update_checked_at = None;
        cx.notify();
    }

    /// 把导出的各项偏好回到出厂值(主题与更新偏好在别处, 不在这里动),
/// 顺带把两个输入框里的字也换回来 —— 只改字段的话面板上还显示旧值.
    fn reset_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

        self.null_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.limit_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.prefix_input.update(cx, |state, cx| {
            state.set_value(default_prefix(), window, cx)
        });
        // 下拉是实体状态, 光改 settings 不会跟着动, 得把它们拨回默认那一项
        self.delimiter_select.update(cx, |state, cx| {
            state.set_selected_value(&DELIMITER_LABELS[0], window, cx)
        });
        self.quote_select.update(cx, |state, cx| {
            state.set_selected_value(&QUOTE_LABELS[1], window, cx)
        });
        self.quote_char_select.update(cx, |state, cx| {
            state.set_selected_value(&QUOTE_CHAR_LABELS[1], window, cx)
        });
        self.eol_select.update(cx, |state, cx| {
            state.set_selected_value(&EOL_LABELS[0], window, cx)
        });
        self.space_select.update(cx, |state, cx| {
            state.set_selected_value(&SPACE_LABELS[1], window, cx)
        });
        self.format_select.update(cx, |state, cx| {
            state.set_selected_value(&"CSV", window, cx)
        });
        cx.notify();
    }

    fn open_settings_file(&mut self) {
        // 文件可能还没落盘(第一次运行), 先写一份再让资源管理器定位到它
        self.settings.save();
        if let Some(path) = Settings::path() {
            let _ = std::process::Command::new("explorer").arg("/select,").arg(path).spawn();
        }
    }

    /// 亮暗切换: 改全局语义色, 顺带记住选择.
    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.dark = !self.dark;
        self.settings.dark = self.dark;
        self.settings.save();
        crate::palette::apply(cx, self.dark);
        cx.notify();
    }

    /// 点开"检查更新"时才去查一次; 网络在后台跑, 界面立刻进 `Checking`.
    fn start_update_check(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update, UpdatePhase::Checking) {
            return;
        }
        self.update = UpdatePhase::Checking;
        cx.notify();

        // 查哪个源在发起这一刻就定下来, 中途切换设置也不會影响这次请求
        let source = UpdateSource::from_setting(&self.settings.update_source);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { fetch_latest_release(source) })
                .await;
            let _ = this.update(cx, |app, cx| app.finish_update_check(result, cx));
        })
        .detach();
    }

    fn finish_update_check(
        &mut self,
        result: Result<Option<Release>, String>,
        cx: &mut Context<Self>,
    ) {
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
        cx.notify();
    }

    /// 下载安装包 → 校验 sha256 → 静默跑安装器 → 退出.
    ///
    /// 安装器是 per-user 的(不要 UAC), 静默时它自己在 `.onInit` 里把旧进程 taskkill,
    /// 所以这里只需要发起、然后立刻退出, 别跟它抢文件锁.
    fn start_install(&mut self, installer: String, sha256: String, cx: &mut Context<Self>) {
        self.update = UpdatePhase::Downloading {
            downloaded: 0,
            total: None,
        };
        cx.notify();

        let track = Arc::new(DownloadTrack::default());
        let track_bg = Arc::clone(&track);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = download_and_verify(&installer, &sha256, track_bg);
            let _ = tx.send(outcome);
        });

        cx.spawn(async move |this, cx| {
            loop {
                // 150ms 一次的轮询: 既搬下载进度, 也等后台线程的最终结果
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;

                let downloaded = track.downloaded.load(Ordering::Relaxed);
                let total = track.total.load(Ordering::Relaxed);

                match rx.try_recv() {
                    Ok(Ok(path)) => {
                        let _ = this.update(cx, |app, cx| {
                            app.update = UpdatePhase::Installing;
                            cx.notify();
                        });
                        // 安装器接手, 应用退出; 装完由用户在开始菜单里重新打开
                        let _ = std::process::Command::new(&path).arg("/S").spawn();
                        let _ = this.update(cx, |_, cx| cx.quit());
                        break;
                    }
                    Ok(Err(message)) => {
                        let _ = this.update(cx, |app, cx| {
                            app.update = UpdatePhase::Failed {
                                message: format!("下载失败: {message}"),
                            };
                            cx.notify();
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let _ = this.update(cx, |app, cx| {
                            app.update = UpdatePhase::Failed {
                                message: "下载失败: 后台线程异常退出".to_string(),
                            };
                            cx.notify();
                        });
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        let _ = this.update(cx, |app, cx| {
                            if matches!(app.update, UpdatePhase::Downloading { .. }) {
                                app.update = UpdatePhase::Downloading {
                                    downloaded,
                                    total: (total > 0).then_some(total),
                                };
                                cx.notify();
                            }
                        });
                    }
                }
            }
        })
        .detach();
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择 pbix 文件 (可多选)".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let files: Vec<PathBuf> = paths.into_iter().filter(|p| is_pbix(p)).collect();
                if files.len() > 1 {
                    let _ = this.update(cx, |view, cx| view.start_batch(files, cx));
                } else if let Some(path) = files.into_iter().next() {
                    let _ = this.update(cx, |view, cx| view.load(path, cx));
                }
            }
        })
        .detach();
    }

    /// 单个打开: 当成只有一个文件的列表来读.
    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.load_files(vec![path], cx);
    }

    /// 像队列里追加更多 pbix, 已有的文件保留.
    fn choose_files_append(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要加入队列的 pbix 文件".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |view, cx| view.append_files(paths, cx));
            }
        })
        .detach();
    }

    fn append_files(&mut self, mut files: Vec<PathBuf>, cx: &mut Context<Self>) {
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
            cx.notify();
            return;
        }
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
        self.stopwatch
            .update(cx, |stopwatch, cx| stopwatch.start("耗时", cx));
        self.load_next_pending(cx);
        self.start_polling(cx);
        cx.notify();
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
    fn remove_file(&mut self, file_ix: usize, cx: &mut Context<Self>) {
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
            cx.notify();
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
        cx.notify();
    }

    /// 批量选择后只是把模型读进来、列在左侧; 导不导、导哪些由用户点导出决定.
    fn start_batch(&mut self, files: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.load_files(files, cx);
    }

    fn load_files(&mut self, mut files: Vec<PathBuf>, cx: &mut Context<Self>) {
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
            cx.notify();
            return;
        }

        let multi = files.len() > 1;
        self.batch_mode = multi;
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
        self.stage = Stage::Loading;
        self.toast_open = multi;

        self.stopwatch.update(cx, |stopwatch, cx| {
            stopwatch.start(if multi { "耗时" } else { "解析" }, cx)
        });
        self.load_next_pending(cx);
        self.start_polling(cx);
        cx.notify();
    }

    fn load_next_pending(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.pending_files.get(self.pending_pos).cloned() else {
            self.finish_meta_loading(cx);
            return;
        };
        if let Some(dir) = path.parent() {
            self.settings.last_dir = Some(dir.to_path_buf());
            self.settings.save();
        }
        self.file = Some(path.clone());
        self.worker_loaded = None;
        self.stopwatch.update(cx, |stopwatch, cx| {
            stopwatch.start(if self.batch_mode { "耗时" } else { "解析" }, cx)
        });
        self.worker.send(Command::Open(path));
        cx.notify();
    }

    fn finish_meta_loading(&mut self, cx: &mut Context<Self>) {
        self.stopwatch.update(cx, |stopwatch, cx| stopwatch.stop(cx));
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
            cx.notify();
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
            self.schedule_toast_autoclose(cx);
        }
        cx.notify();
    }

    /// 「已加载文件」这类提示 5 秒后自动收起; 导出进度、错误提示不受影响.
    fn schedule_toast_autoclose(&mut self, cx: &mut Context<Self>) {
        self.toast_id = self.toast_id.wrapping_add(1);
        let id = self.toast_id;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(5))
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.toast_id == id
                    && view.stage == Stage::Ready
                    && view.toast_open
                    && view
                        .notice
                        .as_deref()
                        .map(|s| s.starts_with("已加载"))
                        .unwrap_or(false)
                {
                    view.toast_open = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 选一张表: 切到它所属的文件, 右侧列清单跟着更新.
    fn select_table(
        &mut self,
        file_ix: usize,
        table_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active = file_ix;
        self.selected = Some(table_ix);
        if let Some(item) = self.files.get(file_ix) {
            self.file = Some(item.path.clone());
        }
        self.column_filter
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    /// 指定文件里这张表要导出的列名; 空的说明一列都没勾.
    fn columns_of_at(&self, file_ix: usize, table_ix: usize) -> Vec<String> {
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

    fn included_entries(&self) -> Vec<(usize, usize)> {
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

    fn included_count(&self) -> usize {
        self.files
            .iter()
            .map(|f| f.included.iter().filter(|on| **on).count())
            .sum()
    }

    /// 勾选/取消一张表.
    fn toggle_table(
        &mut self,
        file_ix: usize,
        table_ix: usize,
        value: bool,
        cx: &mut Context<Self>,
    ) {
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
        cx.notify();
    }

    fn set_all_tables(&mut self, value: bool, cx: &mut Context<Self>) {
        for item in &mut self.files {
            for slot in &mut item.included {
                *slot = value;
            }
        }
        cx.notify();
    }

    fn toggle_file_expanded(&mut self, file_ix: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.files.get_mut(file_ix) {
            item.expanded = !item.expanded;
        }
        cx.notify();
    }

    fn set_all_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        for item in &mut self.files {
            item.expanded = expanded;
        }
        cx.notify();
    }

    /// 导出所有勾选的表: 不弹路径框, 直接写到各自 pbix 同目录的 `p2c_表名.csv`.
    ///
    /// 多文件时输出文件名带 pbix 名: `<前缀><pbix名>_<表名>.<格式>`, 避免同名表互相覆盖.
    fn export_included(&mut self, cx: &mut Context<Self>) {
        if self.stage == Stage::Exporting || self.stage == Stage::Loading {
            return;
        }

        let picked = self.included_entries();
        if picked.is_empty() {
            self.error = Some("至少勾一张表".into());
            cx.notify();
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
                cx.notify();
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
                cx.notify();
                return;
            }
        }

        self.settings.row_limit = self.limit_input.read(cx).value().to_string();
        let row_limit = match parse_row_limit(&self.settings.row_limit) {
            Ok(limit) => limit,
            Err(message) => {
                self.error = Some(message);
                self.toast_open = true;
                self.settings_nav = SettingsNav::Export;
                self.settings_open = true;
                cx.notify();
                return;
            }
        };
        self.export_limit = row_limit;
        self.export_format = ExportFormat::from_setting(&self.settings.export_format);
        self.batch_format = self.export_format;
        self.settings.null_text = self.null_input.read(cx).value().to_string();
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
        // 提示条随导出出现, 之后要不要关由用户决定
        self.toast_open = true;

        self.stopwatch
            .update(cx, |stopwatch, cx| stopwatch.start("耗时", cx));
        if self.export_current(cx) {
            self.start_polling(cx);
        }
        cx.notify();
    }

    /// 推进队列: 必要时先让 worker 打开对应 pbix, 再把当前的导出命令发出去.
    ///
    /// 返回 true 表示还在继续(等事件), false 表示已收尾或出错.
    fn export_current(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(&(file_ix, table_ix)) = self.queue.get(self.queue_pos) else {
            self.finish_batch(cx);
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
            cx.notify();
            return true;
        }

        self.send_export_command(file_ix, table_ix, cx)
    }

    fn send_export_command(&mut self, file_ix: usize, table_ix: usize, cx: &mut Context<Self>) -> bool {
        let Some(item) = self.files.get(file_ix) else {
            return false;
        };
        let Some(table) = item.tables.get(table_ix).cloned() else {
            return false;
        };
        let Some(dir) = item
            .path
            .parent()
            .map(Path::to_path_buf)
        else {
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
        // 一开局就是建流阶段: 先给个"准备列 1/N", 别让界面停在 0 / 总数 行上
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
        cx.notify();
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

    fn finish_batch(&mut self, cx: &mut Context<Self>) {
        let done_count = self.queue.len();
        self.stage = Stage::Done;
        self.current_table = None;
        self.queue.clear();
        self.queue_pos = 0;
        self.verify_progress = None;
        self.preparing = None;
        self.export_wait_open = None;
        self.stopwatch.update(cx, |stopwatch, cx| stopwatch.stop(cx));
        let limit_note = self
            .export_limit
            .map(|n| format!(", 每张最多 {n} 行"))
            .unwrap_or_default();
        let verify_note = if self.batch_verified { ", 已校验" } else { "" };
        if done_count > 1 {
            self.notice = Some(format!(
                "已导出 {done_count} 张表{limit_note}{verify_note}, 校验文件在 data 目录"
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
        cx.notify();
    }

    fn request_cancel(&mut self, cx: &mut Context<Self>) {
        let can_cancel = self.stage == Stage::Exporting
            || (self.batch_mode && self.stage == Stage::Loading);
        if !can_cancel {
            return;
        }
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel_requested = true;
        cx.notify();
    }

    /// 80ms 一次把后台事件搬到主线程; 收到终态事件后退出.
    fn start_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;

        let worker = Arc::clone(&self.worker);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;

                let events = worker.drain();
                if events.is_empty() {
                    // 后台线程没了却没有任何终态事件: 别让界面一直转,
                    // 补一条失败出来, 用户至少知道发生了什么
                    if worker.is_finished() {
                        let failed = vec![Event::Failed {
                            stage: "导出",
                            message: "后台线程已退出, 没有返回结果".into(),
                        }];
                        let finished = this
                            .update(cx, |view, cx| view.on_events(failed, cx))
                            .unwrap_or(true);
                        if finished {
                            break;
                        }
                    }
                    continue;
                }

                let finished = this
                    .update(cx, |view, cx| view.on_events(events, cx))
                    .unwrap_or(true);
                if finished {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_events(&mut self, events: Vec<Event>, cx: &mut Context<Self>) -> bool {
        let mut finished = false;

        for event in events {
            match event {
                Event::Opened(tables) => {
                    if let Some(file_ix) = self.export_wait_open.take() {
                        // 导出途中为切文件而打开模型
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
                        } else if !self.export_current(cx) {
                            finished = true;
                        }
                    } else if self.cancel_requested {
                        // 批量读取模型时点了取消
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
                        let path = self.file.clone().unwrap_or_default();
                        let idx = self.files.len();
                        self.record_recent(&path);
                        self.files.push(new_loaded_file(path, tables));
                        self.worker_loaded = Some(idx);
                        self.pending_pos += 1;
                        if self.pending_pos < self.pending_files.len() {
                            self.load_next_pending(cx);
                        } else {
                            self.finish_meta_loading(cx);
                            finished = true;
                        }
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
                    // 开始写行了, 建流那一段的提示就该让位给行数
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
                        // 半截文件没有任何价值, 直接删掉, 免得被当成结果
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
                            // 还有下一张: 接着派, 轮询不停
                            if !self.export_current(cx) {
                                finished = true;
                            }
                        } else {
                            self.finish_batch(cx);
                            finished = true;
                        }
                    }
                }
                Event::Failed { stage, message } => {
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
                        // 读取某个 pbix 失败: 记下来跳过它, 继续读后面的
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
                            self.load_next_pending(cx);
                        } else {
                            self.finish_meta_loading(cx);
                            finished = true;
                        }
                    }
                }
            }
        }

        if finished {
            self.polling = false;
            self.cancel_requested = false;
            self.stopwatch.update(cx, |stopwatch, cx| stopwatch.stop(cx));
        }
        cx.notify();
        finished
    }

    fn percent(&self) -> f32 {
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
    fn toast_title(&self) -> String {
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
                self.pending_files.len()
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
    fn toast_detail(&self) -> String {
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
}

/// 列行渲染用的轻量快照.
struct ColumnRow {
    name: String,
    ty: String,
    hidden: bool,
}

/// 本次操作的耗时(解析 / 导出), 不是程序开了多久.
///
/// 解析完成或导出结束后就停住, 显示最后那次用了多久; 下一次操作开始时重新计时.
/// 单独一个实体: 每秒的重绘只落在这一小块上, 不会带着上千行的列清单一起重排.
/// 200ms 轮询而不是整秒 sleep, 是为了让跳字落在真实秒边界上, 长期跑也不会漂.
struct Stopwatch {
    label: &'static str,
    started: Option<Instant>,
    frozen: Option<Duration>,
    /// 供渲染判断: 正在走还是已经停了
    running: bool,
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

    /// 开始计时; 已经在走就不打断(避免重复点导出时把前面的秒数清零)
    fn start(&mut self, label: &'static str, cx: &mut Context<Self>) {
        self.label = label;
        if self.running {
            return;
        }
        self.started = Some(Instant::now());
        self.frozen = None;
        self.running = true;
        self.spawn_ticks(cx);
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(started) = self.started.take() {
            self.frozen = Some(started.elapsed());
        }
        self.running = false;
        cx.notify();
    }

    fn elapsed(&self) -> Option<Duration> {
        match (&self.started, self.frozen) {
            (Some(started), _) => Some(started.elapsed()),
            (None, Some(frozen)) => Some(frozen),
            (None, None) => None,
        }
    }

    fn spawn_ticks(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let mut shown = u64::MAX;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;

                let Ok(state) = this.update(cx, |view, _| {
                    view.running
                        .then(|| view.started.map(|s| s.elapsed().as_secs()))
                        .flatten()
                }) else {
                    break;
                };

                let Some(secs) = state else {
                    // 已经停了, 这个循环就结束; 下次 start 会重新起一个
                    break;
                };
                if secs != shown {
                    shown = secs;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            }
        })
        .detach();
    }
}

impl Render for Stopwatch {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let text = match self.elapsed() {
            Some(elapsed) => format!("{} {}", self.label, format_uptime(elapsed)),
            None => String::new(),
        };

        div().text_xs().text_color(muted).child(text)
    }
}

/// 高频为 0 的字段不写: 只给"上次检查"这种一句话用的相对时间.
fn format_ago(elapsed: Duration) -> String {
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

/// 高位为 0 就不写那个字段: 59 秒内只写秒, 满 60 秒才带分, 满 60 分才带时.
fn format_uptime(elapsed: Duration) -> String {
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

impl Render for PbixApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = cx.theme().background;
        let foreground = cx.theme().foreground;
        let maximized = window.is_maximized();

        let mut root = div()
            .id("app-root")
            .flex()
            .flex_col()
            .size_full()
            .bg(page)
            .text_color(foreground)
            .p_2()
            .on_drop::<ExternalPaths>(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                let files: Vec<PathBuf> = paths
                    .0
                    .iter()
                    .flat_map(|p| expand_pbix_path(p))
                    .collect();
                if files.len() > 1 {
                    view.start_batch(files, cx);
                } else if let Some(path) = files.into_iter().next() {
                    view.load(path, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .child(self.render_left_card(cx))
                    .child(self.render_right_card(maximized, cx)),
            );

        // 提示条是根节点的最后一个子节点, 所以盖在两张卡片之上
        if self.toast_open && !self.toast_title().is_empty() {
            root = root.child(self.render_toast(cx));
        }

        // 设置是居中遮罩, 盖在提示条之上
        if self.settings_open {
            root = root.child(self.render_settings_dialog(cx));
        }

        root
    }
}

impl PbixApp {
    /// 左边那张卡片: 字标 + 打开文件的图标, 下面是表列表.
    fn render_left_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = cx.theme().secondary;
        let border = cx.theme().border;
        let radius = cx.theme().radius_lg;
        let muted = cx.theme().muted_foreground;

        let busy = self.stage == Stage::Loading || self.stage == Stage::Exporting;

        div()
            .flex()
            .flex_col()
            .w(px(264.))
            .flex_shrink_0()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .bg(surface)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h_10()
                    .pl_2()
                    .pr_2()
                    // 原来这里是 `pbix2csv` 字标, 换成一排窗口级动作:
                    // 设置(先占位) + 检查更新; 拖窗口交给右边的空白区
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .h_full()
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .small()
                                    .text_color(muted)
                                    .icon(Icon::new(IconName::Settings))
                                    .tooltip("设置")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.set_settings_open(true, cx)
                                    })),
                            )
                            .child(self.render_update_trigger(cx))
                            // 图标显示"当前是哪一档": 亮色太阳, 暗色月亮
                            .child(
                                Button::new("toggle-theme")
                                    .ghost()
                                    .small()
                                    .text_color(muted)
                                    .icon(Icon::new(if self.dark {
                                        IconName::Moon
                                    } else {
                                        IconName::Sun
                                    }))
                                    .tooltip(if self.dark { "切到亮色" } else { "切到暗色" })
                                    .on_click(cx.listener(|view, _, _, cx| view.toggle_theme(cx))),
                            ),
                    )
                    // 空白处也能拖窗口
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .window_control_area(WindowControlArea::Drag),
                    )
                    // 解析耗时留在这里(那会儿还没有提示条); 导出的耗时在提示条里显示,
                    // 同一个实体只在其中一处出现, 不会重复
                    .child(if self.stage == Stage::Loading {
                        self.stopwatch.clone().into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    // 打开文件: 用 ghost 小按钮, 好处是自带 tooltip 和忙时禁用;
                    // 图标尺寸由按钮尺寸决定(和窗口三键同为 12px), 再把颜色压成 muted,
                    // 不然它会用正文色, 看着比右边的窗口键重. 系统选择框支持多选:
                    // 选一个就是单文件, 选多个自动进批量导出
                    .children(if !busy && !self.files.is_empty() {
                        Some(
                            Button::new("add-files")
                                .ghost()
                                .small()
                                .text_color(muted)
                                .label("添加")
                                .tooltip("向队列添加更多 pbix")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.choose_files_append(cx)
                                })),
                        )
                    } else {
                        None
                    })
                    .child(
                        Button::new("choose-file")
                            .ghost()
                            .small()
                            .text_color(cx.theme().muted_foreground)
                            .icon(Icon::new(IconName::FolderOpen))
                            .tooltip("打开 .pbix（可多选）")
                            .disabled(busy)
                            .on_click(cx.listener(|view, _, _, cx| view.choose_file(cx))),
                    ),
            )
            // 还没打开文件时左边不该有"表 / 0 0 / 全选"这一条 —— 空列表没有意义,
            // 只有标题行的那几个图标是全局的, 一直留着
            .children(if self.file.is_some() {
                Some(self.render_table_pane(cx))
            } else {
                None
            })
    }

    /// 屏幕正中那一个设置窗口.
    ///
    /// 外观和"检查更新"卡片同一套两层壳(米色壳 + 亮面板), 只是从弹层换成了
    /// 居中的一层遮罩; 点遮罩或右上角的 × 关掉.
    fn render_settings_dialog(&self, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let page = cx.theme().background;
        let surface = cx.theme().popover;
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;
        let hover = cx.theme().muted;
        // 在米色底上, muted 和底色太接近; 悬停用更深一档的描边色才看得出来
        let hover_strong = cx.theme().border;

        // 两格分段: 主题只有亮暗两档
        let theme_seg = |on_dark: bool, cx: &mut Context<Self>| {
            let pill = |id: &'static str, label: &'static str, on: bool, dark: bool| {
                let mut pill = div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.))
                    .px(px(12.))
                    .rounded(px(6.))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.dark != dark {
                            view.toggle_theme(cx);
                        }
                    }));
                pill = if on {
                    pill.bg(surface)
                        .border_1()
                        .border_color(border)
                        .text_color(foreground)
                        .font_weight(FontWeight::MEDIUM)
                } else {
                    pill.text_color(muted)
                        .hover(move |style| style.bg(surface.opacity(0.55)))
                };
                pill.child(label).into_any_element()
            };

            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(8.))
                .border_1()
                .border_color(border)
                .bg(hover)
                .child(pill("set-theme-light", "亮色", !on_dark, false))
                .child(pill("set-theme-dark", "暗色", on_dark, true))
        };

        // 更新源: 两格分段, 和主题那组同一个画法
        let source_seg = |current: UpdateSource, cx: &mut Context<Self>| {
            let pill = |id: &'static str, label: &'static str, on: bool, value: UpdateSource| {
                let mut pill = div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(24.))
                    .px(px(12.))
                    .rounded(px(6.))
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.set_update_source(value, cx);
                    }));
                pill = if on {
                    pill.bg(surface)
                        .border_1()
                        .border_color(border)
                        .text_color(foreground)
                        .font_weight(FontWeight::MEDIUM)
                } else {
                    pill.text_color(muted)
                        .hover(move |style| style.bg(surface.opacity(0.55)))
                };
                pill.child(label).into_any_element()
            };

            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(8.))
                .border_1()
                .border_color(border)
                .bg(hover)
                .child(pill(
                    "set-source-github",
                    "GitHub",
                    current == UpdateSource::Github,
                    UpdateSource::Github,
                ))
                .child(pill(
                    "set-source-gitee",
                    "Gitee",
                    current == UpdateSource::Gitee,
                    UpdateSource::Gitee,
                ))
        };

        let query = self.settings_search.read(cx).value().trim().to_lowercase();

        struct SRow {
            search: String,
            el: AnyElement,
        }

        // 一行一项: 标签 + 解释在一行里, 右边是控件, 和参考图里的行样式一致
        let row = |label: &'static str, control: AnyElement, hint: &'static str| SRow {
            search: format!("{label} {hint}").to_lowercase(),
            el: Self::settings_row(label, control, hint, muted),
        };

        // 每个分组是一张圆角卡片, 行与行之间用一条小横线隔开; 没有命中搜索的行不显示
        let section = |title: &'static str, rows: Vec<SRow>| -> Option<AnyElement> {
            let title_match = query.is_empty() || title.to_lowercase().contains(&query);
            let visible: Vec<AnyElement> = rows
                .into_iter()
                .filter(|r| title_match || r.search.contains(&query))
                .map(|r| r.el)
                .collect();
            if visible.is_empty() {
                return None;
            }
            let mut card = div()
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(border)
                .bg(surface)
                .overflow_hidden();
            for (i, r) in visible.into_iter().enumerate() {
                if i > 0 {
                    card = card.child(div().h(px(1.)).flex_shrink_0().bg(border));
                }
                card = card.child(r);
            }
            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_xs().text_color(muted).child(title))
                    .child(card)
                    .into_any_element(),
            )
        };

        let close = div()
            .id("settings-close")
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .w(px(22.))
            .h(px(22.))
            .rounded(px(6.))
            .text_color(muted)
            .hover(move |style| style.bg(hover_strong).text_color(foreground))
            .child(Icon::new(IconName::Close).xsmall())
            .on_click(cx.listener(|view, _, _, cx| view.set_settings_open(false, cx)));

        let card = {
            // 左栏导航: 点哪一项, 右栏滚到对应分组
            let nav_item = |id: &'static str, label: &'static str, target: SettingsNav, cx: &mut Context<Self>| {
                let active = self.settings_nav == target;
                let mut item = div()
                    .id(id)
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .text_sm()
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let ix = match target {
                            SettingsNav::Appearance => 0,
                            SettingsNav::Export => 1,
                            SettingsNav::Update => 2,
                            SettingsNav::About => 3,
                        };
                        view.settings_search
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        view.settings_scroll.scroll_to_top_of_item(ix);
                        view.set_settings_nav(target, cx);
                        cx.notify();
                    }));
                // 选中项有底色 + 左侧竖条; 鼠标停上去时, 选中项和未选中项都有轻微的底色反馈
                item = if active {
                    item.bg(surface)
                        .text_color(foreground)
                        .font_weight(FontWeight::MEDIUM)
                        .hover(move |style| style.bg(hover_strong))
                } else {
                    item.text_color(muted)
                        .hover(move |style| style.bg(hover_strong).text_color(foreground))
                };
                item.child(label).into_any_element()
            };

// 右栏不再按导航切换内容: 四组设置在同一页里从上到下排开,
            // 每一组是一张卡片, 左边的导航只负责跳到对应分组.
            let appearance_section = section(
                "外观",
                vec![row(
                    "主题",
                    theme_seg(self.dark, cx).into_any_element(),
                    "亮暗切换只影响界面",
                )],
            );
            let mut export_rows: Vec<SRow> = self
                .csv_rule_rows(cx)
                .into_iter()
                .map(|(label, hint, el)| SRow {
                    search: format!("{label} {hint}").to_lowercase(),
                    el,
                })
                .collect();
            export_rows.push(row(
                "行数上限",
                div()
                    .w(px(FIELD_W))
                    .child(Input::new(&self.limit_input).small())
                    .into_any_element(),
                "每张表导前 N 行",
            ));
            export_rows.push(row(
                "文件名前缀",
                div()
                    .w(px(FIELD_W))
                    .child(Input::new(&self.prefix_input).small())
                    .into_any_element(),
                "「前缀+表名.csv」",
            ));
            export_rows.push(row(
                "导出后校验",
                Switch::new("set-verify-after")
                    .checked(self.settings.verify_after_export)
                    .accessibility_label("导出后校验 CSV")
                    .on_click(cx.listener(|view, value: &bool, _, cx| {
                        view.set_verify_after_export(*value, cx)
                    }))
                    .into_any_element(),
                "重读 CSV 核对行列并写校验文件",
            ));
            export_rows.push(row(
                "自动打开文件夹",
                Switch::new("set-auto-folder")
                    .checked(self.settings.auto_open_folder)
                    .accessibility_label("导完后自动打开所在文件夹")
                    .on_click(cx.listener(|view, value: &bool, _, cx| {
                        view.set_auto_open_folder(*value, cx)
                    }))
                    .into_any_element(),
                "导出完成后打开所在目录",
            ));
            let export_section = section("导出", export_rows);

            let update_section = section(
                "更新",
                vec![
                    row(
                        "自动检查更新",
                        Switch::new("set-auto-update")
                            .checked(self.settings.auto_check_update)
                            .accessibility_label("启动时自动检查更新")
                            .on_click(cx.listener(|view, value: &bool, _, cx| {
                                view.set_auto_check_update(*value, cx)
                            }))
                            .into_any_element(),
                        "启动时检查一次, 每天最多一次",
                    ),
                    row(
                        "更新源",
                        source_seg(
                            UpdateSource::from_setting(&self.settings.update_source),
                            cx,
                        )
                        .into_any_element(),
                        "",
                    ),
                ],
            );

            let about_section = section(
                "关于",
                vec![
                    row(
                        "版本",
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("pbix2csv v{}", env!("CARGO_PKG_VERSION")))
                            .into_any_element(),
                        "当前安装的版本号",
                    ),
                    row(
                        "仓库",
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("set-open-github")
                                    .ghost()
                                    .xsmall()
                                    .text_color(muted)
                                    .tooltip("在 GitHub 上打开仓库")
                                    .icon(Icon::default().path("icons/github.svg"))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.open_url(UpdateSource::Github.home())
                                    })),
                            )
                            .child(
                                Button::new("set-open-gitee")
                                    .ghost()
                                    .xsmall()
                                    .text_color(muted)
                                    .tooltip("在 Gitee 上打开仓库")
                                    .icon(Icon::default().data(GITEE_SVG))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.open_url(UpdateSource::Gitee.home())
                                    })),
                            )
                            .into_any_element(),
                        "在浏览器里打开源码仓库",
                    ),
                    row(
                        "设置文件",
                        Button::new("set-open-settings")
                            .ghost()
                            .xsmall()
                            .label("打开设置文件")
                            .on_click(cx.listener(|view, _, _, _| view.open_settings_file()))
                            .into_any_element(),
                        "位于软件目录的 data\\settings.json",
                    ),
                ],
            );

            let mut sections: Vec<AnyElement> = Vec::new();
            for s in [
                appearance_section,
                export_section,
                update_section,
                about_section,
            ]
            .into_iter()
            .flatten()
            {
                sections.push(s);
            }
            if sections.is_empty() {
                sections.push(
                    div()
                        .py(px(24.))
                        .text_xs()
                        .text_color(muted)
                        .child("没有匹配的设置")
                        .into_any_element(),
                );
            }

            // 单层卡片: 只保留一圈描边, 不再套"米色外壳 + 内层面板"的两层边框.
            // 顶部标题、左侧导航、右侧滚动内容和底部操作条之间用留白和细线分组.
            div()
                .id("settings-card")
                .w(relative(0.78))
                .min_w(px(600.))
                .max_w(px(760.))
                .h(relative(0.9))
                .min_h(px(440.))
                .max_h(px(660.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(px(14.))
                .border_1()
                .border_color(border)
                .bg(page)
                .shadow(vec![
                    BoxShadow::new(px(0.), px(18.), hsla(0., 0., 0., 0.18))
                        .blur_radius(px(20.))
                        .spread_radius(px(-4.)),
                    BoxShadow::new(px(0.), px(4.), hsla(0., 0., 0., 0.10))
                        .blur_radius(px(6.))
                        .spread_radius(px(-3.)),
                ])
                // 卡片内部的点击不要冒泡到遮罩, 否则点控件也会把设置关掉
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .h(px(48.))
                        .px(px(20.))
                        .border_b_1()
                        .border_color(border)
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("设置"),
                        )
                        .child(close),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(
                            div()
                                .w(px(176.))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .px(px(12.))
                                .pt(px(14.))
                                .child(nav_item("nav-appearance", "外观", SettingsNav::Appearance, cx))
                                .child(nav_item("nav-export", "导出", SettingsNav::Export, cx))
                                .child(nav_item("nav-update", "更新", SettingsNav::Update, cx))
                                .child(nav_item("nav-about", "关于", SettingsNav::About, cx)),
                        )
                        .child(
                            div()
                                .relative()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(20.))
                                        .pt(px(14.))
                                        .pb(px(2.))
                                        .child(
                                            div()
                                                .w_full()
                                                .child(
                                                    Input::new(&self.settings_search)
                                                        .small()
                                                        .bg(surface)
                                                        .border_1()
                                                        .border_color(border),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .id("settings-pane")
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_h_0()
                                        .overflow_y_scroll()
                                        .track_scroll(&self.settings_scroll)
                                        .px(px(20.))
                                        .pt(px(16.))
                                        .pb(px(16.))
                                        .gap(px(24.))
                                        .children(sections),
                                )
                                .child(
                                    Scrollbar::vertical(&self.settings_scroll)
                                        .id("settings-scrollbar")
                                        // 平时不占视线, 滚轮一动才浮出来, 停一会儿自己淡出
                                        .mode(ScrollbarMode::Scrolling)
                                        .styles(|styles| {
                                            styles
                                                .track(|track| track.bg(page).border_color(page))
                                                .track_hover(|track| track.bg(page).border_color(page))
                                                .track_active(|track| track.bg(page).border_color(page))
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .h(px(52.))
                        .px(px(20.))
                        .border_t_1()
                        .border_color(border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child("改动会自动保存"),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                Button::new("set-reset-defaults")
                                    .outline()
                                    .small()
                                    .label("恢复默认")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.reset_defaults(window, cx)
                                    })),
                            ),
                        ),
                )
        };

        div()
            .id("settings-overlay")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(24.))
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.28))
            // 点设置卡片外的遮罩关闭; 卡片内部会拦住冒泡, 不会误关.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, _, cx| view.set_settings_open(false, cx)),
            )
            .occlude()
            .child(card)
            .into_any_element()
    }

/// 左卡片标题行的"检查更新": 点一下开卡片, 同时去查一次最新 release.
    ///
    /// 卡片按方案 B(发布单)排版: 顶行是状态 + 当前版本 + 更新源, 版本号和主按钮
    /// 并排放在标题层, 更新内容按条列出; 底栏放检查记录, 次要操作降为文字链.
    fn render_update_trigger(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let weak = cx.entity().downgrade();
        let current = env!("CARGO_PKG_VERSION");

        Popover::new("check-update")
            .anchor(Anchor::TopLeft)
            .offset(px(6.))
            .appearance(false)
            .on_open_change(cx.listener(|view, open: &bool, _, cx| {
                // 只在"由关到开"那一刻去查; 这个回调每次渲染都会报一次 open,
                // 不加这道门就会每帧重开一次检查, 永远停在"正在检查"
                let was_open = view.update_open;
                view.update_open = *open;
                if *open && !was_open {
                    view.start_update_check(cx);
                }
            }))
            .trigger(
                Button::new("update-trigger")
                    .ghost()
                    .small()
                    .text_color(muted)
                    .icon(Icon::new(IconName::RefreshCw))
                    .tooltip("检查更新"),
            )
            .content(move |_, _, cx| {
                let muted = cx.theme().muted_foreground;
                let border = cx.theme().border;
                let page = cx.theme().background;
                let surface = cx.theme().popover;
                let foreground = cx.theme().foreground;
                let danger = cx.theme().danger;
                let primary = cx.theme().primary;

                let (phase, checked_at, source) = weak
                    .upgrade()
                    .map(|app| {
                        let app = app.read(cx);
                        (
                            app.update.clone(),
                            app.update_checked_at,
                            UpdateSource::from_setting(&app.settings.update_source),
                        )
                    })
                    .unwrap_or((UpdatePhase::Idle, None, UpdateSource::Github));

                let checking = matches!(phase, UpdatePhase::Checking);
                let busy = matches!(
                    phase,
                    UpdatePhase::Checking
                        | UpdatePhase::Downloading { .. }
                        | UpdatePhase::Installing
                );

                // 顶行: 状态(可带一个墨青小圆点) + 当前版本; 右侧是查询的源
                let status = match &phase {
                    UpdatePhase::Available { .. } => div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(primary))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(primary)
                                .child("有新版本"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family("Consolas")
                                .text_color(muted)
                                .child(format!("· 当前 v{current}")),
                        )
                        .into_any_element(),
                    UpdatePhase::Latest { version } => div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(div().text_xs().text_color(foreground).child("已是最新"))
                        .child(
                            div()
                                .text_xs()
                                .font_family("Consolas")
                                .text_color(muted)
                                .child(format!("· 当前 {version}")),
                        )
                        .into_any_element(),
                    UpdatePhase::Checking => div()
                        .text_xs()
                        .text_color(foreground)
                        .child("正在检查…")
                        .into_any_element(),
                    UpdatePhase::Downloading { .. } => div()
                        .text_xs()
                        .text_color(foreground)
                        .child("正在下载安装包…")
                        .into_any_element(),
                    UpdatePhase::Installing => div()
                        .text_xs()
                        .text_color(foreground)
                        .child("正在安装，应用随后退出")
                        .into_any_element(),
                    UpdatePhase::NoRelease => div()
                        .text_xs()
                        .text_color(foreground)
                        .child("还没有发布版本")
                        .into_any_element(),
                    UpdatePhase::Failed { .. } => div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(danger)
                        .child("检查失败")
                        .into_any_element(),
                    UpdatePhase::Idle => div()
                        .text_xs()
                        .text_color(muted)
                        .child("还没检查过")
                        .into_any_element(),
                };

                // 正文: 版本号 + 主按钮占标题层, 下面是按条列出的更新内容
                let body: AnyElement = match &phase {
                    UpdatePhase::Idle => div()
                        .text_xs()
                        .text_color(muted)
                        .child("点开这张卡片就会查询最新版本")
                        .into_any_element(),
                    UpdatePhase::Checking => div()
                        .flex()
                        .flex_col()
                        .child(Progress::new("update-progress").loading(true))
                        .into_any_element(),
                    UpdatePhase::Latest { version } => div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family("Consolas")
                                .child(version.clone()),
                        )
                        .into_any_element(),
                    UpdatePhase::Available {
                        version,
                        url,
                        notes,
                        installer,
                        sha256,
                    } => {
                        // 安装包和校验文件都齐了才给"下载并安装", 缺一个就只留下载页
                        let auto = installer.is_some() && sha256.is_some();
                        let cta: AnyElement = if auto {
                            let installer = installer.clone().unwrap();
                            let sha = sha256.clone().unwrap();
                            let weak_install = weak.clone();
                            Button::new("update-install")
                                .primary()
                                .small()
                                .label("下载并安装")
                                .icon(Icon::new(IconName::ArrowDown))
                                .on_click(move |_, _, cx| {
                                    if let Some(app) = weak_install.upgrade() {
                                        let installer = installer.clone();
                                        let sha = sha.clone();
                                        let _ = app.update(cx, |app, cx| {
                                            app.start_install(installer, sha, cx)
                                        });
                                    }
                                })
                                .into_any_element()
                        } else {
                            let url = url.clone();
                            Button::new("update-open-page")
                                .primary()
                                .small()
                                .label("打开下载页")
                                .on_click(move |_, _, cx| cx.open_url(&url))
                                .into_any_element()
                        };

                        let note_rows = notes
                            .lines()
                            .map(str::trim)
                            .filter(|line| !line.is_empty())
                            .map(|line| {
                                if line == "…" {
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .pl(px(12.))
                                        .child(line.to_string())
                                        .into_any_element()
                                } else {
                                    div()
                                        .flex()
                                        .items_start()
                                        .gap(px(9.))
                                        .child(
                                            div()
                                                .w(px(3.))
                                                .h(px(3.))
                                                .mt(px(6.))
                                                .rounded_full()
                                                .bg(muted)
                                                .flex_none(),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(line.to_string()),
                                        )
                                        .into_any_element()
                                }
                            })
                            .collect::<Vec<_>>();

                        div()
                            .flex()
                            .flex_col()
                            .gap(px(11.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .text_2xl()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .font_family("Consolas")
                                            .child(version.clone()),
                                    )
                                    .child(cta),
                            )
                            .children(if note_rows.is_empty() {
                                None
                            } else {
                                Some(div().flex().flex_col().gap(px(6.)).children(note_rows))
                            })
                            .children(if !auto {
                                Some(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("这个 release 没有安装包附件，只能手动下载"),
                                )
                            } else {
                                None
                            })
                            .into_any_element()
                    }
                    UpdatePhase::Downloading { downloaded, total } => {
                        let downloaded = *downloaded;
                        let total = *total;
                        let size_text = match total {
                            Some(t) => format!("{} / {}", format_mb(downloaded), format_mb(t)),
                            None => format!("{} / 总大小未知", format_mb(downloaded)),
                        };
                        let row = div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(muted).child(size_text));
                        match total {
                            Some(t) if t > 0 => {
                                let pct = (downloaded as f32 / t as f32 * 100.).clamp(0., 100.);
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.))
                                    .child(Progress::new("update-download").value(pct))
                                    .child(
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .child(format!("{pct:.0}%")),
                                        ),
                                    )
                                    .into_any_element()
                            }
                            _ => div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .child(Progress::new("update-download").loading(true))
                                .child(row)
                                .into_any_element(),
                        }
                    }
                    UpdatePhase::Installing => div()
                        .flex()
                        .flex_col()
                        .child(Progress::new("update-install-progress").loading(true))
                        .into_any_element(),
                    UpdatePhase::NoRelease => div()
                        .text_xs()
                        .text_color(muted)
                        .child("这个源上暂时没有 release，先按源码自己编")
                        .into_any_element(),
                    UpdatePhase::Failed { message } => div()
                        .text_xs()
                        .text_color(muted)
                        .child(format!("{message} · 需要能连上 {}", source.label()))
                        .into_any_element(),
                };

                let ago = checked_at.map(|at| format!("上次检查 {}", format_ago(at.elapsed())));

                // 底栏: 左边检查记录(检查中换成正在查哪个源), 右边两个文字链
                let footer_left = if checking {
                    format!("正在查询 {} 的最新版本", source.label())
                } else if busy {
                    String::new()
                } else {
                    ago.unwrap_or_default()
                };

                let mut links = div().flex().items_center().gap(px(8.));
                if let UpdatePhase::Available {
                    url,
                    installer,
                    sha256,
                    ..
                } = &phase
                {
                    if installer.is_some() && sha256.is_some() {
                        let url = url.clone();
                        links = links.child(
                            Button::new("update-open-page-link")
                                .ghost()
                                .small()
                                .label("下载页")
                                .icon(Icon::new(IconName::ExternalLink))
                                .text_color(primary)
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        );
                    }
                }
                if !busy {
                    let weak_retry = weak.clone();
                    links = links.child(
                        Button::new("update-retry")
                            .ghost()
                            .small()
                            .label("重新检查")
                            .icon(Icon::new(IconName::RefreshCw))
                            .text_color(muted)
                            .on_click(move |_, _, cx| {
                                if let Some(app) = weak_retry.upgrade() {
                                    let _ = app.update(cx, |app, cx| app.start_update_check(cx));
                                }
                            }),
                    );
                }

                let footer = div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .pt(px(10.))
                    .mt(px(12.))
                    .border_t_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(footer_left),
                    )
                    .child(links);

                // 和提示条、导出规则同一套两层壳, 宽度按方案 B 放到 320
                div()
                    .w(px(320.))
                    .rounded(px(16.))
                    .border_1()
                    .border_color(border)
                    .bg(page)
                    .p(px(6.))
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(10.), hsla(0., 0., 0., 0.10))
                            .blur_radius(px(8.))
                            .spread_radius(px(-3.)),
                        BoxShadow::new(px(0.), px(3.), hsla(0., 0., 0., 0.08))
                            .blur_radius(px(3.))
                            .spread_radius(px(-3.)),
                    ])
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .rounded(px(11.))
                            .border_1()
                            .border_color(border)
                            .bg(surface)
                            .px(px(16.))
                            .pt(px(14.))
                            .pb(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .child(status)
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family("Consolas")
                                            .text_color(muted)
                                            // 从哪个源查的, 得让用户看见, 否则两个地址结果不同会以为坏了
                                            .child(source.label()),
                                    ),
                            )
                            .child(body)
                            .child(footer),
                    )
            })
    }

    /// 标题栏里紧挨导出按钮的格式下拉: CSV(默认) / Parquet.
    fn render_format_select(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let exporting = self.stage == Stage::Exporting;
        div()
            .w(px(102.))
            .flex_shrink_0()
            .opacity(if exporting { 0.55 } else { 1. })
            .child(
                Select::new(&self.format_select)
                    .id("export-format-select")
                    .small()
                    .accessibility_label("导出格式"),
            )
    }

    /// 标题行里的导出按钮, 紧挨着"CSV 导出规则"那个设置按钮的右边.
    ///
    /// 平时是"导出", 导出中原地变"取消"; 进度不在这里, 交给底部提示条.
    fn render_export_action(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let exporting = self.stage == Stage::Exporting;
        let batch_loading = self.batch_mode && self.stage == Stage::Loading;
        let busy_for_cancel = exporting || batch_loading;

        let included_entries = self.included_entries();
        let included = included_entries.len();
        let all_have_columns = included_entries
            .iter()
            .all(|&(file_ix, table_ix)| !self.columns_of_at(file_ix, table_ix).is_empty());
        let can_export = (self.stage == Stage::Ready || self.stage == Stage::Done)
            && included > 0
            && all_have_columns;

        if busy_for_cancel {
            Button::new("cancel")
                .outline()
                .small()
                .label(if self.cancel_requested {
                    "取消中…"
                } else {
                    "取消"
                })
                .disabled(self.cancel_requested)
                .on_click(cx.listener(|view, _, _, cx| view.request_cancel(cx)))
                .into_any_element()
        } else {
            Button::new("export")
                .primary()
                .small()
                .label(match included {
                    0 => "导出".to_string(),
                    1 => "导出".to_string(),
                    n => format!("导出 {n} 张表"),
                })
                .disabled(!can_export)
                .on_click(cx.listener(|view, _, _, cx| view.export_included(cx)))
                .into_any_element()
        }
    }

    /// 右边那张卡片: 路径 + 导出设置 + 三个窗口按钮, 下面是列清单和状态条.
    fn render_right_card(&self, maximized: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = cx.theme().secondary;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius_lg;

        // 路径分两段画: 目录可以中间省略, 文件名必须完整.
        // 合成一个字符串交给 `truncate()` 的话, 挤掉的正好是末尾的文件名.
        let (path_dir, path_name) = match &self.file {
            Some(path) => {
                let full = path.display().to_string();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                match full.strip_suffix(&name) {
                    Some(dir) => (dir.to_string(), name),
                    None => (full, String::new()),
                }
            }
            None => (String::new(), String::new()),
        };

        let body = if self.file.is_none() {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_empty_state(cx))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_column_pane(cx))
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .rounded(radius)
            .border_1()
            .border_color(border)
            .bg(surface)
            .overflow_hidden()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h_10()
                    .pl_4()
                    .pr_2()
                    .child(
                        div()
                            .id("title-drag")
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .h_full()
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                if self.file.is_some() {
                                    div()
                                        .flex()
                                        .items_center()
                                        .min_w_0()
                                        .max_w_full()
                                        .text_xs()
                                        .text_color(muted)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                // 不给 flex_1: 路径短时按自身宽度排版, 不往右推;
                                                // 路径长时靠默认的收缩吃掉多余宽度, 文件名那块不收缩
                                                .min_w_0()
                                                .whitespace_nowrap()
                                                // 中间省略会丢掉最多一个字的宽度, 靠右对齐把这截空白
                                                // 让到左边去; 否则它正好夹在 "\" 和文件名之间, 像多打了个空格
                                                .text_right()
                                                .text_overflow(TextOverflow::TruncateMiddle(
                                                    "…".into(),
                                                ))
                                                .child(path_dir),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .min_w_0()
                                                .max_w_full()
                                                .whitespace_nowrap()
                                                // 文件名太离谱时也得省略, 省略在中间,
                                                // 至少还看得见扩展名
                                                .text_overflow(TextOverflow::TruncateMiddle(
                                                    "…".into(),
                                                ))
                                                .child(path_name),
                                        )
                                        .into_any_element()
                                } else {
                                    div()
                                        .max_w_full()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child("未选择文件")
                                        .into_any_element()
                                },
                            ),
                    )
                    // 格式下拉紧挨在导出按钮左边
                    .child(self.render_format_select(cx))
                    // 导出按钮紧挨在标题栏右侧, 再往右才是窗口按钮
                    .child(self.render_export_action(cx))
                    .child(self.render_window_buttons(maximized, cx)),
            )
            .child(body)
    }

    /// 设置页统一的一行: 标签 | 说明 | 右侧控件, 水平排开.
    fn settings_row(
        label: &'static str,
        control: AnyElement,
        hint: &'static str,
        muted: Hsla,
    ) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap_4()
            .px(px(16.))
            .py(px(12.))
            .child(
                div()
                    .w(px(112.))
                    .flex_shrink_0()
                    .text_sm()
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_xs()
                    .text_color(muted)
                    .child(hint),
            )
            .child(div().flex_shrink_0().flex().items_center().child(control))
            .into_any_element()
    }

    /// 设置弹窗"CSV 格式"分组: 分隔符 / 引号 / 引号字符 / 换行 / 字段内换行 / 空值占位.
    ///
    /// 五组规则都是几选一, 用下拉比分段省地方; 宽度和下面的输入框对齐成一列.
    fn csv_rule_rows(&self, cx: &mut Context<Self>) -> Vec<(&'static str, &'static str, AnyElement)> {
        let delimiter = self.settings.delimiter.clone();
        let quote_all = self.settings.quote_all;
        let quote_to_underscore = self.settings.quote_to_underscore;
        let crlf = self.settings.crlf;
        let sanitize_space = self.settings.sanitize_space;
        let null_empty = self.settings.null_text.trim().is_empty();
        let null_input = self.null_input.clone();

        let muted = cx.theme().muted_foreground;

        // 一行一项: 标签 + 说明 + 右侧控件, 和设置页其他卡片行同一个样式
        let row = |label: &'static str, control: AnyElement, hint: &'static str| {
            (label, hint, Self::settings_row(label, control, hint, muted))
        };

        let dropdown = |id: &'static str,
                        state: &Entity<SelectState<SearchableVec<&'static str>>>,
                        label: &'static str| {
            div()
                .w(px(FIELD_W))
                .child(Select::new(state).id(id).small().accessibility_label(label))
                .into_any_element()
        };

        let delimiter_row = row(
            "分隔符",
            dropdown("sel-delimiter", &self.delimiter_select, "分隔符"),
            match delimiter.as_str() {
                "|" => "字段之间用竖线隔开",
                ";" => "字段之间用分号隔开",
                "^" => "字段之间用尖角号隔开",
                _ => "字段之间用逗号隔开",
            },
        );

        let quote_row = row(
            "引号",
            dropdown("sel-quote", &self.quote_select, "引号"),
            if quote_all {
                "每个字段都套双引号"
            } else {
                "含分隔符或换行的才加"
            },
        );

        let quote_char_row = row(
            "引号字符",
            dropdown("sel-quote-char", &self.quote_char_select, "引号字符"),
            if quote_to_underscore {
                "字段内双引号换成下划线"
            } else {
                "按标准写成两个双引号"
            },
        );

        let eol_row = row(
            "换行",
            dropdown("sel-eol", &self.eol_select, "换行"),
            if crlf {
                "每行以 CRLF 结尾"
            } else {
                "每行以 LF 结尾"
            },
        );

        let sanitize_row = row(
            "字段内换行",
            dropdown("sel-space", &self.space_select, "字段内换行"),
            if sanitize_space {
                "CR、LF、TAB 换成空格"
            } else {
                "字段里的换行原样保留"
            },
        );

        let null_row = row(
            "空值占位",
            div()
                .w(px(FIELD_W))
                .child(Input::new(&null_input).small())
                .into_any_element(),
            if null_empty {
                "留空则什么都不写"
            } else {
                "写成这段文字"
            },
        );

        vec![
            delimiter_row,
            quote_row,
            quote_char_row,
            eol_row,
            sanitize_row,
            null_row,
        ]
    }

    fn render_window_buttons(
        &self,
        maximized: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().muted;
        // 关闭用红色, 和另外两个区分开; 图标在红底上转成米白, 不然看不见
        let danger = cx.theme().danger;
        let danger_fg = cx.theme().danger_foreground;

        let button = |id: &'static str,
                      icon: IconName,
                      area: WindowControlArea,
                      cx: &mut Context<Self>| {
            let is_close = matches!(area, WindowControlArea::Close);
            let (hover_bg, hover_fg) = if is_close {
                (danger, danger_fg)
            } else {
                (hover, muted)
            };

            let mut el = div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(26.))
                .h(px(26.))
                .rounded(px(6.))
                .text_color(muted)
                .window_control_area(area)
                .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                .child(Icon::new(icon).xsmall());

            el = match area {
                WindowControlArea::Min => {
                    el.on_click(cx.listener(|_, _, window, _| window.minimize_window()))
                }
                WindowControlArea::Max => {
                    el.on_click(cx.listener(|_, _, window, _| window.zoom_window()))
                }
                WindowControlArea::Close => el.on_click(cx.listener(|_, _, window, _| {
                    window.remove_window();
                })),
                WindowControlArea::Drag => el,
            };
            el
        };

        div()
            .flex()
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(button("win-min", IconName::Minus, WindowControlArea::Min, cx))
            .child(button(
                "win-max",
                if maximized {
                    IconName::Minimize
                } else {
                    IconName::Maximize
                },
                WindowControlArea::Max,
                cx,
            ))
            .child(button("win-close", IconName::Close, WindowControlArea::Close, cx))
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let hover = cx.theme().muted;
        let primary = cx.theme().primary;

        let recent: Vec<PathBuf> = self
            .settings
            .recent_files
            .iter()
            .map(PathBuf::from)
            .filter(|p| p.is_file() && is_pbix(p))
            .take(6)
            .collect();

        let mut center = div()
            .w_full()
            .max_w(px(560.))
            .flex()
            .flex_col()
            .items_center()
            // 图标 + 文案 + 选择按钮
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .w(px(34.))
                            .h(px(34.))
                            .rounded(px(9.))
                            .bg(primary.opacity(0.10))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::default()
                                    .data(UPLOAD_SVG)
                                    .with_size(px(18.))
                                    .text_color(primary),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(11.))
                            .text_base()
                            .font_weight(FontWeight::MEDIUM)
                            .child("拖入 .pbix 文件"),
                    )
                    .child(
                        div()
                            .mt(px(3.))
                            .text_xs()
                            .text_color(muted)
                            .child("也可以点击下方按钮, 一次选择多个文件"),
                    )
                    .child(
                        div().mt(px(14.)).child(
                            Button::new("choose-file-empty")
                                .primary()
                                .label("选择文件")
                                .on_click(cx.listener(|view, _, _, cx| view.choose_file(cx))),
                        ),
                    ),
            );

        if !recent.is_empty() {
            let mut list = div()
                .w_full()
                .flex()
                .flex_col()
                .rounded(px(10.))
                .border_1()
                .border_color(border)
                .bg(cx.theme().popover)
                .overflow_hidden();
            for (ix, path) in recent.iter().enumerate() {
                let target = path.clone();
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let dir = path
                    .parent()
                    .map(|d| d.display().to_string())
                    .unwrap_or_default();
                let mut row = div()
                    .id(("recent-file", ix))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(9.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover.opacity(0.65)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.load(target.clone(), cx);
                    }))
                    .child(
                        div()
                            .w(px(30.))
                            .h(px(30.))
                            .flex_shrink_0()
                            .rounded(px(8.))
                            .border_1()
                            .border_color(border)
                            .bg(border.opacity(0.45))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::default()
                                    .data(FILE_SVG)
                                    .with_size(px(15.))
                                    .text_color(muted),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().text_sm().child(name))
                            .child(
                                div()
                                    .mt(px(1.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(dir),
                            ),
                    )
                    .child(
                        Icon::new(IconName::ChevronRight)
                            .xsmall()
                            .text_color(muted),
                    );
                if ix > 0 {
                    row = row.border_t_1().border_color(border.opacity(0.7));
                }
                list = list.child(row);
            }
            center = center.child(
                div()
                    .w_full()
                    .mt(px(30.))
                    .child(
                        div()
                            .px(px(8.))
                            .pb(px(4.))
                            .text_xs()
                            .text_color(muted)
                            .child("最近打开"),
                    )
                    .child(list),
            );
        }

        div()
            .id("drop-zone")
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .p(px(16.))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(primary.opacity(0.05)))
            .child(
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(12.))
                    .border_1()
                    .border_dashed()
                    .border_color(border)
                    .bg(cx.theme().popover.opacity(0.55))
                    .px(px(48.))
                    .py(px(32.))
                    .child(center),
            )
    }

    fn render_table_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        // 滚动条的槽要和卡片同色, 只留那根滑块, 不要一条灰带
        let surface = cx.theme().secondary;
        let query = self.table_filter.read(cx).value().trim().to_lowercase();
        let filtering = !query.is_empty();
        let busy = self.stage == Stage::Loading || self.stage == Stage::Exporting;

        let mut list = div().flex().flex_col().gap_1();
        if self.files.is_empty() {
            list = list.child(div().px_3().py_2().text_sm().text_color(muted).child(
                match self.stage {
                    Stage::Loading => "正在读取",
                    Stage::Empty => "",
                    _ => "没有可导出的表",
                },
            ));
        }
        let mut shown_any = false;

        for (file_ix, item) in self.files.iter().enumerate() {
            let file_name = item
                .path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let checked = item.included.iter().filter(|on| **on).count();
            let file_matches = filtering && file_name.to_lowercase().contains(&query);
            let matched_indices: Vec<usize> = (0..item.tables.len())
                .filter(|&ix| {
                    !filtering
                        || file_matches
                        || item.tables[ix].name.to_lowercase().contains(&query)
                })
                .collect();
            if matched_indices.is_empty() {
                continue;
            }
            shown_any = true;
            let expanded = item.expanded || filtering;

            // 树根节点: 整个 pbix 文件; 点击展开/收起下面的表
            list = list.child(
                div()
                    .id(("file-node", file_ix))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px_2()
                    .py(px(6.))
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().muted))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.toggle_file_expanded(file_ix, cx);
                    }))
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall()
                        .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(file_name),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{checked}/{}", item.tables.len())),
                    )
                    .child(
                        Button::new(("file-remove", file_ix))
                            .ghost()
                            .xsmall()
                            .text_color(muted)
                            .icon(Icon::new(IconName::Close))
                            .tooltip("从队列移除")
                            .tooltip_placement(gpui_kit::base::Placement::Bottom)
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                view.remove_file(file_ix, cx);
                            })),
                    ),
            );

            if !expanded {
                continue;
            }

            let mut children = div()
                .flex()
                .flex_col()
                .gap_1()
                .ml(px(10.))
                .pl(px(8.))
                .border_l_1()
                .border_color(cx.theme().border);
            for ix in matched_indices {
                let table = &item.tables[ix];
                let focused = self.active == file_ix && self.selected == Some(ix);
                let included = item.included.get(ix).copied().unwrap_or(false);
                let mark = item.exported.get(ix).cloned().flatten();
                let writing =
                    self.stage == Stage::Exporting && self.current_table == Some((file_ix, ix));
                let verifying = writing && self.verify_progress.is_some();
                let table_key = file_ix * 100_000 + ix;

                let mut text = div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(table.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{} 行 · {} 列", count(table.rows), table.columns.len())),
                    );

                // 导出的那张表在这里留个记号: 什么时候导的、用了多久
                if writing {
                    text = text.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(if verifying { "正在校验" } else { "正在导出" }),
                    );
                } else if let Some(summary) = &mark {
                    text = text.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(muted)
                            .child(Icon::new(IconName::Check).xsmall())
                            .child(format!(
                                "已导出 · {} · {}",
                                format_uptime(summary.elapsed),
                                bytes(summary.bytes)
                            )),
                    );
                }

                let mut row = div()
                    .id(("table-row", table_key))
                    .flex()
                    .items_start()
                    .gap_2()
                    .px_2()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .cursor_pointer()
                    .hover(|style| style.bg(cx.theme().muted))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_table(file_ix, ix, window, cx);
                    }))
                    .child(
                        div().pt_1().child(
                            Checkbox::new(("table-include", table_key))
                                .checked(included)
                                .disabled(self.stage == Stage::Exporting)
                                .on_click(cx.listener(move |view, value: &bool, _, cx| {
                                    view.toggle_table(file_ix, ix, *value, cx);
                                })),
                        ),
                    )
                    .child(text);

                if focused {
                    row = row.bg(cx.theme().selection);
                }
                children = children.child(row);
            }
            list = list.child(children);
        }

        if !self.files.is_empty() && !shown_any && filtering {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child("没有匹配的表"),
            );
        }

        let included_total = self.included_count();
        let table_total: usize = self.files.iter().map(|f| f.tables.len()).sum();
        let all_tables = table_total > 0 && included_total == table_total;
        let some_tables = included_total > 0 && included_total < table_total;

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px_2()
                    .h_9()
                    .child(self.render_select_toggle(
                        "tables-toggle",
                        all_tables,
                        some_tables,
                        false,
                        cx,
                    ))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::MEDIUM)
                            .child("表"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{included_total}/{table_total}")),
                    )
                    // 搜索框和表头、展开/收起全部压在同一行里: 浅底色输入框, 不带搜索图标
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(56.))
                            .child(
                                Input::new(&self.table_filter)
                                    .small()
                                    .cleanable(true)
                                    .bordered(false)
                                    .bg(cx.theme().muted)
                                    .rounded(px(7.)),
                            ),
                    )
                    .child(
                        Button::new("tables-expand-all")
                            .ghost()
                            .xsmall()
                            .text_color(muted)
                            .icon(Icon::default().data(EXPAND_ALL_SVG))
                            .tooltip("全部展开")
                            .tooltip_placement(gpui_kit::base::Placement::Bottom)
                            .disabled(self.files.is_empty())
                            .on_click(cx.listener(|view, _, _, cx| view.set_all_expanded(true, cx))),
                    )
                    .child(
                        Button::new("tables-collapse-all")
                            .ghost()
                            .xsmall()
                            .text_color(muted)
                            .icon(Icon::default().data(COLLAPSE_ALL_SVG))
                            .tooltip("全部收起")
                            .tooltip_placement(gpui_kit::base::Placement::Bottom)
                            .disabled(self.files.is_empty())
                            .on_click(cx.listener(|view, _, _, cx| view.set_all_expanded(false, cx))),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("table-list")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.table_scroll)
                            .px_2()
                            .pb_2()
                            .child(list),
                    )
                    .child(
                        Scrollbar::vertical(&self.table_scroll)
                            .id("table-scrollbar")
                            .mode(ScrollbarMode::Scrolling)
                            .styles(|styles| {
                                styles
                                    .track(|track| track.bg(surface).border_color(surface))
                                    .track_hover(|track| track.bg(surface).border_color(surface))
                                    .track_active(|track| track.bg(surface).border_color(surface))
                            }),
                    ),
            )
    }

    fn render_column_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let radius = cx.theme().radius;
        // 同上: 槽用卡片色, 视觉上只有滑块
        let surface = cx.theme().secondary;

        let table_ix = self.selected;
        let visible_all = table_ix.map(|ix| self.visible_columns(ix)).unwrap_or_default();
        let total = visible_all.len();
        let picked = self.selected_column_count();
        let can_toggle = self.stage != Stage::Exporting;

        // 列多的时候按名字找很费眼, 搜索只过滤显示, 勾选状态还是按真实列号记
        let query = self.column_filter.read(cx).value().trim().to_lowercase();
        let visible: Vec<(usize, ColumnRow)> = if query.is_empty() {
            visible_all
        } else {
            visible_all
                .into_iter()
                .filter(|(_, c)| c.name.to_lowercase().contains(&query))
                .collect()
        };
        let filtering = !query.is_empty();

        let all_cols = total > 0 && picked == total;
        let some_cols = picked > 0 && picked < total;

        let mut header = div()
            .flex()
            .items_center()
            .gap_2()
            .px_6()
            .h_10()
            .child(self.render_select_toggle("columns-toggle", all_cols, some_cols, true, cx))
            .child(div().text_xs().text_color(muted).child("列"))
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("已选 {picked} / {total}")),
            )
            // 搜索框挨着"已选"放, 不再单独占一行; 宽度只够看几个字, 够用了
            .children(if table_ix.is_some() {
                Some(div().w(px(168.)).ml_1().child(Input::new(&self.column_filter).small()))
            } else {
                None
            });

        // 过滤时补一个"匹配多少条", 否则看不出来列表被筛过
        if filtering {
            header = header.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("匹配 {}", visible.len())),
            );
        }

        // 表没勾时列清单照样能看能改, 但要说清楚它这次不导出
        let excluded = table_ix
            .map(|ix| {
                !self
                    .files
                    .get(self.active)
                    .and_then(|f| f.included.get(ix))
                    .copied()
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if excluded {
            header = header.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger.opacity(0.8))
                    .child("该表不导出"),
            );
        }

        let header = header
            .child(div().flex_1())
            .child(
                Checkbox::new("show-hidden")
                    .small()
                    .checked(self.settings.include_hidden)
                    .label("隐藏列")
                    .on_click(cx.listener(|view, checked: &bool, _, cx| {
                        view.toggle_hidden(*checked, cx);
                    })),
            );

        let mut rows = div().flex().flex_col();
        for (col_ix, col) in &visible {
            let col_ix = *col_ix;
            let checked = table_ix
                .and_then(|t| {
                    self.files
                        .get(self.active)
                        .and_then(|f| f.choice.get(t))
                        .and_then(|flags| flags.get(col_ix))
                        .copied()
                })
                .unwrap_or(false);
            let tix = table_ix.unwrap_or(0);

            // 悬停底色不顶到卡片边: 左边 8px 和表列表对齐, 右边多留 16px 给滚动条,
            // 不然滑块会压在色块上
            let row = div()
                .id(("column-row", col_ix))
                .flex()
                .items_center()
                .gap_3()
                .h_8()
                .ml_2()
                .mr_4()
                .pl_4()
                .pr_4()
                .rounded(radius)
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().muted))
                // 整行都能切换这一列, 不用非得点到前面那个小方块
                .on_click(cx.listener(move |view, _, _, cx| {
                    if !can_toggle {
                        return;
                    }
                    view.toggle_column(tix, col_ix, !checked, cx);
                }))
                .child(
                    // 只画不接事件: 点击交给整行, 免得同一个点击被处理两次
                    Checkbox::new(("column-check", col_ix))
                        .checked(checked)
                        .disabled(!can_toggle),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(col.name.clone()),
                )
                .child(
                    div()
                        .w_20()
                        // 取消原来给"隐藏"标记预留的整条宽, 类型名右缘对齐表头
                        // "隐藏列" 的列字; 标记本身只在隐藏列上内联出现
                        .mr(px(-8.))
                        .text_right()
                        .text_xs()
                        .text_color(muted)
                        .child(col.ty.clone()),
                )
                .children(if col.hidden {
                    Some(
                        div()
                            .flex_shrink_0()
                            .w_8()
                            .text_xs()
                            .text_color(muted)
                            .child("隐藏"),
                    )
                } else {
                    None
                });

            rows = rows.child(row);
        }

        if visible.is_empty() {
            let text = if filtering {
                "没有匹配的列"
            } else {
                "选中一张表后在这里挑列"
            };
            rows = rows.child(
                div()
                    .px_6()
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child(text),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .rounded(radius)
            .child(header)
            // 搜索框已经挪到表头那一行, 这里不再单独占一条
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("column-list")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.column_scroll)
                            .child(rows),
                    )
                    .child(
                        Scrollbar::vertical(&self.column_scroll)
                            .id("column-scrollbar")
                            .mode(ScrollbarMode::Scrolling)
                            .styles(|styles| {
                                styles
                                    .track(|track| track.bg(surface).border_color(surface))
                                    .track_hover(|track| track.bg(surface).border_color(surface))
                                    .track_active(|track| track.bg(surface).border_color(surface))
                            }),
                    ),
            )
    }

    /// 底部居中的提示条: 进度、结果、失败都落在这里, 只有点 × 才关.
    fn render_toast(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = cx.theme().popover;
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        let hover = cx.theme().muted;

        let exporting = self.stage == Stage::Exporting;
        let busy = exporting || (self.batch_mode && self.stage == Stage::Loading);
        let failed = self.error.is_some();

        let title = self.toast_title();
        let detail = self.toast_detail();

        // 打开所在文件夹做成"点结果"本身: 提示条里不再多一格按钮,
        // 结果那行拿到全部宽度, 长表名不会被挤掉.
        // 失败时点标题是"关掉错误", 不该顺手开一个文件夹, 所以那种情况下不给入口.
        let open_dir = self
            .file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .filter(|_| !failed);

        let mut title_row = div()
            .id("toast-open-folder")
            .flex()
            .items_center()
            .gap_2()
            .mx(px(-8.))
            .px(px(8.))
            .py(px(2.))
            .rounded(px(6.));

        let status_icon = if failed {
            div()
                .flex_shrink_0()
                .w(px(8.))
                .h(px(8.))
                .rounded_full()
                .bg(cx.theme().danger)
                .into_any_element()
        } else if busy {
            div()
                .flex_shrink_0()
                .w(px(8.))
                .h(px(8.))
                .rounded_full()
                .bg(cx.theme().success)
                .into_any_element()
        } else {
            Icon::new(IconName::Check)
                .xsmall()
                .text_color(muted)
                .into_any_element()
        };

        title_row = title_row
            .child(status_icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(title),
            );

        // 行尾不再放图标和"打开"两个字, 那一行就只剩文案; 提示交给 tooltip
        // 本次操作的耗时: 导出中逐秒走, 结束后停在最后那个值
        title_row = title_row.child(self.stopwatch.clone());

        if let Some(dir) = open_dir {
            title_row = title_row
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .tooltip_show_delay(Duration::from_millis(350))
                .tooltip(|window, cx| Tooltip::new("打开所在文件夹").build(window, cx))
                .on_click(cx.listener(move |_, _, _, _| {
                    // explorer 打开目录, 失败也不值得打扰用户
                    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                }));
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .flex_1()
            .min_w_0()
            .child(title_row);

        if busy {
            // 建流阶段没有行数可算百分比, 走不确定态, 别画一个假的 0%
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(if self.preparing.is_some()
                        || self.export_wait_open.is_some()
                        || (self.batch_mode && self.stage == Stage::Loading)
                    {
                        Progress::new("toast-prep").loading(true).value(0.)
                    } else {
                        Progress::new("toast-progress").value(self.percent())
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(muted)
                            .child(detail),
                    ),
            );
        }

        let close = div()
            .id("toast-close")
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .w(px(22.))
            .h(px(22.))
            .rounded(px(6.))
            .text_color(muted)
            .hover(move |style| style.bg(hover))
            .child(Icon::new(IconName::Close).xsmall())
            .on_click(cx.listener(|view, _, _, cx| {
                view.toast_open = false;
                cx.notify();
            }));

        div()
            .id("toast")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(16.))
            .flex()
            .justify_center()
            // 提示条盖在卡片上, 别让点击落到下面的列表
            .occlude()
            .child(
                // 外层: 比内容深一档的米色, 充当"边框那一圈"
                div()
                    .w(px(480.))
                    .rounded(px(16.))
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().background)
                    .p(px(6.))
                    // 卡片和提示条颜色太近, 没有阴影就分不出层次
                    .shadow(vec![
                        BoxShadow::new(px(0.), px(10.), hsla(0., 0., 0., 0.10))
                            .blur_radius(px(8.))
                            .spread_radius(px(-3.)),
                        BoxShadow::new(px(0.), px(3.), hsla(0., 0., 0., 0.08))
                            .blur_radius(px(3.))
                            .spread_radius(px(-3.)),
                    ])
                    // 内层: 内容面板, 比外层亮, 圆角跟着缩一档
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .rounded(px(11.))
                            .border_1()
                            .border_color(border)
                            .bg(surface)
                            .px_4()
                            .py_3()
                            .child(body)
                            .child(close),
                    ),
            )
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

fn count(value: u64) -> String {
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

fn bytes(value: u64) -> String {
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
