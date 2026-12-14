//! 主界面。
//!
//! 一个窗口做一件事: 选 pbix → 选表 → 选输出 → 导出。
//! 所有耗时操作都通过 `worker` 发出去, 这里只维护"当前处于哪个阶段"和"要显示什么"。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::Sizable;
use gpui_kit::*;

use crate::worker::{Command, Event, ExportSummary, TableView, Worker};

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

pub struct PbixApp {
    worker: Arc<Worker>,
    file: Option<PathBuf>,
    tables: Vec<TableView>,
    selected: Option<usize>,
    out: Option<PathBuf>,
    stage: Stage,
    rows_done: u64,
    rows_total: u64,
    summary: Option<ExportSummary>,
    error: Option<String>,
    polling: bool,
}

impl PbixApp {
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            worker: Arc::new(Worker::spawn()),
            file: None,
            tables: Vec::new(),
            selected: None,
            out: None,
            stage: Stage::Empty,
            rows_done: 0,
            rows_total: 0,
            summary: None,
            error: None,
            polling: false,
        }
    }

    fn selected_table(&self) -> Option<&TableView> {
        self.selected.and_then(|ix| self.tables.get(ix))
    }

    fn choose_file(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 pbix 文件".into()),
        });

        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |view, cx| view.load(path, cx));
                }
            }
        })
        .detach();
    }

    fn load(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.file = Some(path.clone());
        self.tables.clear();
        self.selected = None;
        self.out = None;
        self.summary = None;
        self.error = None;
        self.rows_done = 0;
        self.rows_total = 0;
        self.stage = Stage::Loading;

        self.worker.send(Command::Open(path));
        self.start_polling(cx);
        cx.notify();
    }

    fn choose_output(&mut self, cx: &mut Context<Self>) {
        let Some(table) = self.selected_table() else {
            return;
        };
        let table_name = table.name.clone();

        let directory = self
            .file
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let suggested = format!("{}.csv", safe_file_stem(&table_name));

        let rx = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(path))) = rx.await {
                let _ = this.update(cx, |view, cx| view.export(table_name, path, cx));
            }
        })
        .detach();
    }

    fn export(&mut self, table: String, out: PathBuf, cx: &mut Context<Self>) {
        self.out = Some(out.clone());
        self.summary = None;
        self.error = None;
        self.rows_done = 0;
        self.rows_total = self.selected_table().map(|t| t.rows).unwrap_or(0);
        self.stage = Stage::Exporting;

        self.worker.send(Command::Export { table, out });
        self.start_polling(cx);
        cx.notify();
    }

    /// 80ms 一次把后台事件搬到主线程; 收到终态事件后退出。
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
                    self.tables = tables;
                    self.selected = if self.tables.is_empty() { None } else { Some(0) };
                    self.stage = Stage::Ready;
                    finished = true;
                }
                Event::Progress { rows, total } => {
                    self.rows_done = rows;
                    if total > 0 {
                        self.rows_total = total;
                    }
                }
                Event::Exported(summary) => {
                    self.rows_done = summary.rows;
                    self.summary = Some(summary);
                    self.stage = Stage::Done;
                    finished = true;
                }
                Event::Failed { stage, message } => {
                    self.error = Some(format!("{stage}失败：{message}"));
                    self.stage = if self.tables.is_empty() {
                        Stage::Empty
                    } else {
                        Stage::Ready
                    };
                    finished = true;
                }
            }
        }

        if finished {
            self.polling = false;
        }
        cx.notify();
        finished
    }

    fn percent(&self) -> f32 {
        if self.rows_total == 0 {
            return 0.;
        }
        (self.rows_done as f64 / self.rows_total as f64 * 100.) as f32
    }

    fn status_line(&self) -> String {
        match self.stage {
            Stage::Empty => "选择一个 .pbix 文件开始".into(),
            Stage::Loading => "正在解压并读取模型…".into(),
            Stage::Ready => match self.selected_table() {
                Some(t) => format!("{} · {} 行 × {} 列", t.name, count(t.rows), t.columns.len()),
                None => "模型里没有可导出的表".into(),
            },
            Stage::Exporting => format!(
                "正在导出 {} / {} 行",
                count(self.rows_done),
                count(self.rows_total)
            ),
            Stage::Done => match &self.summary {
                Some(s) => format!(
                    "已写出 {} 行 · {} · {:.1} 秒 → {}",
                    count(s.rows),
                    bytes(s.bytes),
                    s.elapsed.as_secs_f64(),
                    s.out
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                None => "导出完成".into(),
            },
        }
    }
}

impl Render for PbixApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background = cx.theme().background;
        let foreground = cx.theme().foreground;

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(self.render_header(cx))
            .child(self.render_body(cx))
            .child(self.render_footer(cx))
    }
}

impl PbixApp {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        div()
            .flex()
            .flex_col()
            .gap_1()
            .px_6()
            .py_4()
            .border_b_1()
            .border_color(border)
            .child(div().text_xl().child("pbix2csv"))
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child("把本地 .pbix 里的表原样导出成 CSV"),
            )
    }

    fn render_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_4()
            .px_6()
            .py_4()
            .child(self.render_file_row(cx))
            .child(self.render_tables(cx))
            .child(self.render_columns(cx))
    }

    fn render_file_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let path_text = match &self.file {
            Some(path) => path.display().to_string(),
            None => "尚未选择".into(),
        };

        div()
            .flex()
            .items_center()
            .gap_3()
            .child(div().w_20().text_sm().text_color(muted).child("文件"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(path_text),
            )
            .child(
                Button::new("choose-file")
                    .outline()
                    .small()
                    .label("选择…")
                    .disabled(self.stage == Stage::Loading || self.stage == Stage::Exporting)
                    .on_click(cx.listener(|view, _, _, cx| view.choose_file(cx))),
            )
    }

    fn render_tables(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        let mut list = div().flex().flex_col().gap_1();
        if self.tables.is_empty() {
            list = list.child(div().px_3().py_2().text_sm().text_color(muted).child(
                if self.stage == Stage::Loading {
                    "正在读取…"
                } else {
                    "选择 .pbix 文件后在此列出表"
                },
            ));
        }
        for (ix, table) in self.tables.iter().enumerate() {
            let selected = self.selected == Some(ix);
            let mut row = div()
                .id(("table-row", ix))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(cx.theme().radius)
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().muted))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.selected = Some(ix);
                    cx.notify();
                }))
                .child(div().text_sm().child(table.name.clone()))
                .child(
                    div()
                        .text_sm()
                        .text_color(muted)
                        .child(format!("{} 行 × {} 列", count(table.rows), table.columns.len())),
                );

            if selected {
                row = row.bg(cx.theme().selection);
            }
            list = list.child(row);
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .h_40()
            .child(div().text_sm().text_color(muted).child("表"))
            .child(
                div()
                    .id("tables-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded(cx.theme().radius)
                    .p_1()
                    .child(list),
            )
    }

    fn render_columns(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;

        let mut rows = div().flex().flex_col();
        if self.selected_table().is_none() {
            rows = rows.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(muted)
                    .child("选中一张表后在此列出列"),
            );
        }
        if let Some(table) = self.selected_table() {
            for (ix, column) in table.columns.iter().enumerate() {
                rows = rows.child(
                    div()
                        .id(("column-row", ix))
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_1()
                        .child(div().flex_1().min_w_0().truncate().text_sm().child(column.name.clone()))
                        .child(div().text_xs().text_color(muted).child(column.ty.clone()))
                        .child(
                            div()
                                .w_10()
                                .text_xs()
                                .text_color(muted)
                                .child(if column.hidden { "隐藏" } else { "" }),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(div().text_sm().text_color(muted).child("列"))
            .child(
                div()
                    .id("columns-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .border_1()
                    .border_color(border)
                    .rounded(cx.theme().radius)
                    .child(rows),
            )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;

        let can_export = self.stage == Stage::Ready || self.stage == Stage::Done;

        let mut left = div().flex().flex_col().flex_1().min_w_0().gap_1();
        left = left.child(div().text_sm().text_color(muted).child(self.status_line()));

        if self.stage == Stage::Loading {
            left = left.child(Progress::new("busy").loading(true).value(0.));
        } else if self.stage == Stage::Exporting {
            left = left.child(Progress::new("export").value(self.percent()));
        }

        if let Some(error) = &self.error {
            left = left.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }

        div()
            .flex()
            .items_center()
            .gap_4()
            .px_6()
            .py_4()
            .border_t_1()
            .border_color(border)
            .child(left)
            .child(
                Button::new("export")
                    .primary()
                    .label("导出 CSV…")
                    .disabled(!can_export)
                    .on_click(cx.listener(|view, _, _, cx| view.choose_output(cx))),
            )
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

/// 表名里可能有 `/` `:` 这类不能进文件名的字符。
fn safe_file_stem(name: &str) -> String {
    name.chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect()
}