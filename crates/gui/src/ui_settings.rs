//! 设置弹窗与检查更新卡片.

use std::sync::OnceLock;
use std::time::Duration;

use cpui::{Bitmap, IconName, Style, Theme, Ui};

use crate::app::{
    delimiter_index, format_ago, format_mb, AppState, SettingsNav, Stage, UpdatePhase,
    UpdateSource,
};
use crate::theme::popover;
use crate::ui::transparent;
use crate::worker::ExportFormat;

#[derive(Clone, Copy)]
enum SettingKind {
    Theme,
    Delimiter,
    Quote,
    QuoteChar,
    Eol,
    FieldNewline,
    NullText,
    RowLimit,
    Prefix,
    ExportFormat,
    Verify,
    AutoFolder,
    AutoCheckUpdate,
    UpdateSource,
    Repos,
    SettingsFile,
}

struct SettingSpec {
    label: &'static str,
    hint: String,
    kind: SettingKind,
}

fn spec(label: &'static str, hint: impl Into<String>, kind: SettingKind) -> SettingSpec {
    SettingSpec {
        label,
        hint: hint.into(),
        kind,
    }
}

fn open_url(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn close_button(ui: &mut Ui<'_>) -> bool {
    let t = ui.theme();
    let key = "p2c-settings-close-hover";
    let hovered = ui.local(key, || false);
    let ((), response) = ui
        .container(
            Style::row()
                .w(22.0)
                .h(22.0)
                .items_center()
                .justify_center()
                .rounded(6.0)
                .bg(if hovered { t.border } else { transparent() }),
        )
        .children_with_response(|ui| {
            ui.icon(IconName::Close).size(12.0).text_color(if hovered {
                t.foreground
            } else {
                t.muted_foreground
            });
        });
    if response.hovered() != hovered {
        ui.local_mut(key, || false, |value| *value = response.hovered());
        ui.request_repaint_after(Duration::from_millis(16));
    }
    response.clicked()
}

/// 屏幕正中那一个设置窗口: 单层圆角卡片 + 遮罩, 点遮罩或右上角 × 关闭.
pub(crate) fn settings_dialog(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let win = ui.window_size();
    let w = (win.0 * 0.78).clamp(600.0, 760.0);
    let h = (win.1 * 0.9).clamp(440.0, 660.0);

    ui.container(
        Style::row()
            .absolute()
            .inset(0.0)
            .items_center()
            .justify_center()
            .p(24.0)
            .bg(t.scrim),
    )
    .children(|ui| {
        // 整屏遮罩作为一个接收点击的容器; 卡片里的点击不冒泡到遮罩.
        let (card_rect, scrim_resp) = ui
            .container(
                Style::row()
                    .w_fill()
                    .h_fill()
                    .items_center()
                    .justify_center(),
            )
            .children_with_response(|ui| {
                let ((), card_resp) = ui
                    .container(
                        Style::column()
                            .w(w)
                            .h(h)
                            .rounded(14.0)
                            .border(1.0, t.border)
                            .bg(t.background)
                            .overflow_hidden()
                            .shadow(18.0, 4.0, t.shadow),
                    )
                    .children_with_response(|ui| {
                        // 头部
                        ui.container(
                            Style::row()
                                .w_fill()
                                .h(48.0)
                                .items_center()
                                .justify_between()
                                .px(20.0),
                        )
                        .children(|ui| {
                            ui.text("设置")
                                .text_size(13.0)
                                .font_medium()
                                .text_color(t.foreground);
                            if close_button(ui) {
                                app.settings_open = false;
                            }
                        });
                        ui.container(Style::row().w_fill().h(1.0).bg(t.border));

                        // 主体: 左导航 + 右搜索与内容
                        ui.container(
                            Style::row()
                                .w_fill()
                                .fill()
                                .min_h(0.0),
                        )
                        .children(|ui| {
                            // 左栏导航
                            ui.container(
                                Style::column()
                                    .w(176.0)
                                    .h_fill()
                                    .gap(2.0)
                                    .px(12.0)
                                    .pt(14.0),
                            )
                            .children(|ui| {
                                nav_item(ui, app, "外观", SettingsNav::Appearance);
                                nav_item(ui, app, "导出", SettingsNav::Export);
                                nav_item(ui, app, "关于", SettingsNav::About);
                            });

                            // 右栏: 搜索 + 滚动内容
                            ui.container(
                                Style::column()
                                    .fill()
                                    .min_w(0.0)
                                    .min_h(0.0),
                            )
                            .children(|ui| {
                                ui.container(
                                    Style::row()
                                        .w_fill()
                                        .px(20.0)
                                        .pt(14.0)
                                        .pb(2.0),
                                )
                                .children(|ui| {
                                    let _ = ui
                                        .text_input(&mut app.settings_search)
                                        .placeholder("搜索设置")
                                        .h(32.0)
                                        .w_fill();
                                });

                                settings_scroll(ui, app);
                            });
                        });

                        ui.container(Style::row().w_fill().h(1.0).bg(t.border));

                        // 底部固定条
                        ui.container(
                            Style::row()
                                .w_fill()
                                .h(52.0)
                                .items_center()
                                .justify_between()
                                .gap(8.0)
                                .px(20.0),
                        )
                        .children(|ui| {
                            ui.text("改动会自动保存")
                                .text_size(12.0)
                                .text_color(t.muted_foreground);
                            ui.container(Style::row()).children(|ui| {
                                if ui
                                    .button("恢复默认")
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    app.reset_defaults();
                                }
                            });
                        });
                    });
                card_resp.rect()
            });

        // 点卡片外的遮罩关闭; 点卡片内部不关.
        if scrim_resp.clicked() {
            let inside = ui
                .pointer()
                .map(|(x, y)| card_rect.contains(x, y))
                .unwrap_or(false);
            if !inside {
                app.settings_open = false;
            }
        }
    });
}

fn nav_item(ui: &mut Ui<'_>, app: &mut AppState, label: &'static str, target: SettingsNav) {
    let t = ui.theme();
    let active = app.settings_nav == target;
    // 自己管 hover 状态: 不走 CPUI 的过渡动画, 避免指针停在上面时背景闪烁.
    let key = match target {
        SettingsNav::Appearance => "p2c-nav-hover-appearance",
        SettingsNav::Export => "p2c-nav-hover-export",
        SettingsNav::About => "p2c-nav-hover-about",
    };
    let hovered = ui.local(key, || false);
    let bg = if active {
        t.surface
    } else if hovered {
        t.border
    } else {
        transparent()
    };
    let style = Style::row()
        .w_fill()
        .h(32.0)
        .items_center()
        .px(10.0)
        .rounded(8.0)
        .bg(bg);
    let (_, resp) = ui
        .container(style)
        .children_with_response(|ui| {
            let color = if active || hovered {
                t.foreground
            } else {
                t.muted_foreground
            };
            if active {
                ui.text(label)
                    .text_size(13.0)
                    .font_medium()
                    .text_color(color);
            } else {
                ui.text(label).text_size(13.0).text_color(color);
            }
        });
    if resp.hovered() != hovered {
        ui.local_mut(key, || false, |value| *value = resp.hovered());
        ui.request_repaint_after(Duration::from_millis(16));
    }
    if resp.clicked() {
        app.settings_search.clear();
        app.settings_nav = target;
        ui.request_repaint();
    }
}

/// 关于页顶部: 软件图标、名称、版本号与版权.
fn about_hero(ui: &mut Ui<'_>) {
    let t = ui.theme();
    static ICON: OnceLock<Bitmap> = OnceLock::new();
    let icon = ICON.get_or_init(|| {
        Bitmap::from_png(include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/p2c_icon.png"
        )))
        .expect("应用图标解码失败")
    });
    ui.container(
        Style::column()
            .w_fill()
            .items_center()
            .rounded(10.0)
            .bg(t.surface)
            .pt(28.0)
            .pb(24.0),
    )
    .children(|ui| {
        ui.image(icon).size(64, 64);
        ui.container(Style::column().items_center().gap(4.0).pt(10.0)).children(|ui| {
            ui.text("pbix2csv")
                .text_size(18.0)
                .font_semibold()
                .text_color(t.foreground);
            ui.text(format!("版本 {}", env!("CARGO_PKG_VERSION")))
                .text_size(12.0)
                .text_color(t.muted_foreground);
            ui.text("© 2026 tansen")
                .text_size(12.0)
                .text_color(t.muted_foreground);
        });
    });
}

fn settings_scroll(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let query = app.settings_search.trim().to_lowercase();

    // 各分组的行定义(按当前设置生成说明文字).
    let appearance_rows = vec![
        spec("主题", "亮暗切换只影响界面", SettingKind::Theme),
    ];

    let delimiter_hint = match app.settings.delimiter.as_str() {
        "|" => "字段之间用竖线隔开",
        ";" => "字段之间用分号隔开",
        "^" => "字段之间用尖角号隔开",
        _ => "字段之间用逗号隔开",
    };
    let quote_hint = if app.settings.quote_all {
        "每个字段都套双引号"
    } else {
        "含分隔符或换行的才加"
    };
    let quote_char_hint = if app.settings.quote_to_underscore {
        "字段内双引号换成下划线"
    } else {
        "按标准写成两个双引号"
    };
    let eol_hint = if app.settings.crlf {
        "每行以 CRLF 结尾"
    } else {
        "每行以 LF 结尾"
    };
    let space_hint = if app.settings.sanitize_space {
        "CR、LF、TAB 换成空格"
    } else {
        "字段里的换行原样保留"
    };
    let null_hint = if app.settings.null_text.trim().is_empty() {
        "留空则什么都不写"
    } else {
        "写成这段文字"
    };
    let prefix_hint = if app.export_format == ExportFormat::Parquet {
        "「前缀+表名.parquet」"
    } else {
        "「前缀+表名.csv」"
    };

    let export_rows = vec![
        spec("分隔符", delimiter_hint, SettingKind::Delimiter),
        spec("引号", quote_hint, SettingKind::Quote),
        spec("引号字符", quote_char_hint, SettingKind::QuoteChar),
        spec("换行", eol_hint, SettingKind::Eol),
        spec("字段内换行", space_hint, SettingKind::FieldNewline),
        spec("空值占位", null_hint, SettingKind::NullText),
        spec("行数上限", "每张表导前 N 行", SettingKind::RowLimit),
        spec("文件名前缀", prefix_hint, SettingKind::Prefix),
        spec(
            "导出格式",
            if app.export_format == ExportFormat::Parquet {
                "导出为 Parquet 文件"
            } else {
                "导出为 CSV 文件"
            },
            SettingKind::ExportFormat,
        ),
        spec(
            "导出后校验",
            "重读 CSV 核对行列并写校验文件",
            SettingKind::Verify,
        ),
        spec(
            "自动打开文件夹",
            "导出完成后打开所在目录",
            SettingKind::AutoFolder,
        ),
    ];

    let about_rows = vec![
        spec(
            "自动检查更新",
            "启动时检查一次, 每天最多一次",
            SettingKind::AutoCheckUpdate,
        ),
        spec("更新源", "", SettingKind::UpdateSource),
        spec("仓库", "在浏览器里打开源码仓库", SettingKind::Repos),
        spec(
            "设置文件",
            "位于软件目录的 data\\settings.json",
            SettingKind::SettingsFile,
        ),
    ];

    ui.scroll()
        .w_fill()
        .fill()
        .min_h(0.0)
        .px(20.0)
        .pt(16.0)
        .pb(16.0)
        .children(|ui| {
            ui.container(Style::column().w_fill().gap(24.0)).children(|ui| {
                if query.is_empty() && app.settings_nav == SettingsNav::About {
                    about_hero(ui);
                }
                let sections: [(&'static str, Vec<SettingSpec>); 3] = [
                    ("外观", appearance_rows),
                    ("导出", export_rows),
                    ("关于", about_rows),
                ];
                let mut shown_any = false;
                for (idx, (title, rows)) in sections.into_iter().enumerate() {
                    // 没搜索时只显示左栏当前选中的那一组; 搜索时跨分组过滤显示匹配项.
                    if query.is_empty() && idx != app.settings_nav.index() {
                        continue;
                    }
                    let title_match =
                        query.is_empty() || title.to_lowercase().contains(&query);
                    let visible: Vec<SettingSpec> = rows
                        .into_iter()
                        .filter(|r| {
                            title_match
                                || query.is_empty()
                                || r.label.to_lowercase().contains(&query)
                                || r.hint.to_lowercase().contains(&query)
                        })
                        .collect();
                    if visible.is_empty() {
                        continue;
                    }
                    shown_any = true;
                    render_section(ui, app, title, visible);
                }
                if !shown_any {
                    ui.text("没有匹配的设置")
                        .text_size(12.0)
                        .text_color(t.muted_foreground);
                }
            });
        });
}

fn render_section(ui: &mut Ui<'_>, app: &mut AppState, title: &'static str, rows: Vec<SettingSpec>) {
    let t = ui.theme();
    ui.container(Style::column().w_fill().gap(8.0)).children(|ui| {
        ui.text(title)
            .text_size(12.0)
            .text_color(t.muted_foreground);
        ui.container(
            Style::column()
                .w_fill()
                .rounded(10.0)
                .bg(t.surface),
        )
        .children(|ui| {
            let count = rows.len();
            for (ix, row) in rows.into_iter().enumerate() {
                setting_row(ui, app, row);
                if ix + 1 < count {
                    ui.container(Style::row().w_fill().h(1.0).mx(16.0).bg(t.border));
                }
            }
        });
    });
}

fn setting_row(ui: &mut Ui<'_>, app: &mut AppState, row: SettingSpec) {
    let t = ui.theme();
    ui.container(
        Style::row()
            .w_fill()
            .items_center()
            .gap(16.0)
            .px(16.0)
            .py(12.0),
    )
    .children(|ui| {
        ui.container(Style::row().w(112.0).items_center()).children(|ui| {
            ui.text(row.label)
                .text_size(13.0)
                .text_color(t.foreground);
        });
        ui.container(Style::row().fill().min_w(0.0).items_center()).children(|ui| {
            if !row.hint.is_empty() {
                ui.text(row.hint.clone())
                    .text_size(12.0)
                    .text_color(t.muted_foreground);
            }
        });
        ui.container(Style::row().items_center()).children(|ui| {
            render_control(ui, app, row.kind);
        });
    });
}

fn render_control(ui: &mut Ui<'_>, app: &mut AppState, kind: SettingKind) {
    match kind {
        SettingKind::Theme => {
            let mut dark = app.dark;
            let changed = ui.segmented(&mut dark).small().children(|group| {
                group.item(false, "亮色");
                group.item(true, "暗色");
            });
            if changed && dark != app.dark {
                app.toggle_theme(ui);
            }
        }
        SettingKind::Delimiter => {
            let mut idx = delimiter_index(&app.settings.delimiter);
            let opts = [
                (0usize, "逗号 ,"),
                (1usize, "竖线 |"),
                (2usize, "分号 ;"),
                (3usize, "尖角号 ^"),
            ];
            if ui.select(&mut idx, &opts).small().w(132.0).changed() {
                let value = match idx {
                    1 => "|",
                    2 => ";",
                    3 => "^",
                    _ => ",",
                };
                app.set_delimiter(value.to_string());
            }
        }
        SettingKind::Quote => {
            let mut idx = if app.settings.quote_all { 0usize } else { 1usize };
            let opts = [(0usize, "全部字段"), (1usize, "仅必要")];
            if ui.select(&mut idx, &opts).small().w(132.0).changed() {
                let value = idx == 0;
                if app.settings.quote_all != value {
                    app.settings.quote_all = value;
                    app.settings.save();
                }
            }
        }
        SettingKind::QuoteChar => {
            let mut idx = if app.settings.quote_to_underscore {
                1usize
            } else {
                0usize
            };
            let opts = [(0usize, "双写 \"\""), (1usize, "下划线 _")];
            if ui.select(&mut idx, &opts).small().w(132.0).changed() {
                let value = idx == 1;
                if app.settings.quote_to_underscore != value {
                    app.settings.quote_to_underscore = value;
                    app.settings.save();
                }
            }
        }
        SettingKind::Eol => {
            let mut idx = if app.settings.crlf { 0usize } else { 1usize };
            let opts = [(0usize, "CRLF"), (1usize, "LF")];
            if ui.select(&mut idx, &opts).small().w(132.0).changed() {
                let value = idx == 0;
                if app.settings.crlf != value {
                    app.settings.crlf = value;
                    app.settings.save();
                }
            }
        }
        SettingKind::FieldNewline => {
            let mut idx = if app.settings.sanitize_space {
                1usize
            } else {
                0usize
            };
            let opts = [(0usize, "保留原样"), (1usize, "换成空格")];
            if ui.select(&mut idx, &opts).small().w(132.0).changed() {
                let value = idx == 1;
                if app.settings.sanitize_space != value {
                    app.settings.sanitize_space = value;
                    app.settings.save();
                }
            }
        }
        SettingKind::NullText => {
            let changed = ui
                .text_input(&mut app.settings.null_text)
                .placeholder("例如 NULL")
                .small()
                .w(132.0)
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::RowLimit => {
            let changed = ui
                .text_input(&mut app.settings.row_limit)
                .placeholder("留空则不限行数")
                .small()
                .w(132.0)
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::Prefix => {
            let changed = ui
                .text_input(&mut app.settings.prefix)
                .placeholder("p2c_")
                .small()
                .w(132.0)
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::ExportFormat => {
            let mut idx = if app.export_format == ExportFormat::Parquet {
                1usize
            } else {
                0usize
            };
            let opts = [(0usize, "CSV"), (1usize, "Parquet")];
            let changed = ui
                .select(&mut idx, &opts)
                .small()
                .w(132.0)
                .disabled(app.stage == Stage::Exporting)
                .changed();
            if changed {
                app.set_export_format(if idx == 1 {
                    ExportFormat::Parquet
                } else {
                    ExportFormat::Csv
                });
            }
        }
        SettingKind::Verify => {
            let changed = ui
                .switch(&mut app.settings.verify_after_export, "")
                .aria_label("导出后校验 CSV")
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::AutoFolder => {
            let changed = ui
                .switch(&mut app.settings.auto_open_folder, "")
                .aria_label("导完后自动打开所在文件夹")
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::AutoCheckUpdate => {
            let changed = ui
                .switch(&mut app.settings.auto_check_update, "")
                .aria_label("启动时自动检查更新")
                .changed();
            if changed {
                app.settings.save();
            }
        }
        SettingKind::UpdateSource => {
            let mut idx = if UpdateSource::from_setting(&app.settings.update_source)
                == UpdateSource::Gitee
            {
                1usize
            } else {
                0usize
            };
            let changed = ui.segmented(&mut idx).small().children(|group| {
                group.item(0usize, "GitHub");
                group.item(1usize, "Gitee");
            });
            if changed {
                app.set_update_source(if idx == 1 {
                    UpdateSource::Gitee
                } else {
                    UpdateSource::Github
                });
            }
        }
        SettingKind::Repos => {
            ui.row().items_center().gap(8.0).children(|ui| {
                if ui
                    .button("GitHub")
                    .ghost()
                    .small()
                    .tooltip("在 GitHub 上打开仓库")
                    .clicked()
                {
                    open_url(UpdateSource::Github.home());
                }
                if ui
                    .button("Gitee")
                    .ghost()
                    .small()
                    .tooltip("在 Gitee 上打开仓库")
                    .clicked()
                {
                    open_url(UpdateSource::Gitee.home());
                }
            });
        }
        SettingKind::SettingsFile => {
            if ui
                .button("打开设置文件")
                .ghost()
                .small()
                .clicked()
            {
                app.open_settings_file();
            }
        }
    }
}

/// 左卡片标题行的"检查更新"弹出卡片(方案 B 发布单样式).
pub(crate) fn update_card(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let pop = popover(&t);
    let muted = t.muted_foreground;

    ui.container(
        Style::column()
            .w_fill()
            .gap(10.0)
            .rounded(10.0)
            .border(1.0, t.border)
            .bg(pop)
            .px(16.0)
            .pt(14.0)
            .pb(12.0),
    )
    .children(|ui| {
        let phase = app.update.clone();
        let source = UpdateSource::from_setting(&app.settings.update_source);
            let checking = matches!(phase, UpdatePhase::Checking);
            let busy = matches!(
                phase,
                UpdatePhase::Checking
                    | UpdatePhase::Downloading { .. }
                    | UpdatePhase::Installing
            );

            // 顶行: 状态 + 来源
            ui.row().w_fill().items_center().justify_between().gap(8.0).children(|ui| {
                status_text(ui, &phase, &t);
                ui.text(source.label().to_string())
                    .text_size(12.0)
                    .mono()
                    .text_color(muted);
            });

            // 正文
            match &phase {
                UpdatePhase::Idle => {
                    ui.text("点开这张卡片就会查询最新版本")
                        .text_size(12.0)
                        .text_color(muted);
                }
                UpdatePhase::Checking => {
                    ui.progress(None);
                }
                UpdatePhase::Latest { version } => {
                    ui.text(version.clone())
                        .text_size(20.0)
                        .font_semibold()
                        .mono()
                        .text_color(t.foreground);
                }
                UpdatePhase::Available {
                    version,
                    url,
                    notes,
                    installer,
                    sha256,
                } => {
                    let auto = installer.is_some() && sha256.is_some();
                    ui.row().w_fill().items_center().justify_between().gap(10.0).children(|ui| {
                        ui.text(version.clone())
                            .text_size(22.0)
                            .font_semibold()
                            .mono()
                            .text_color(t.foreground);
                        if auto {
                            let installer = installer.clone().unwrap();
                            let sha = sha256.clone().unwrap();
                            if ui
                                .button("下载并安装")
                                .primary()
                                .small()
                                .icon(IconName::ArrowDown)
                                .clicked()
                            {
                                app.start_install(installer, sha);
                            }
                        } else {
                            let url = url.clone();
                            if ui
                                .button("打开下载页")
                                .primary()
                                .small()
                                .clicked()
                            {
                                open_url(&url);
                            }
                        }
                    });
                    if !notes.is_empty() {
                        ui.container(Style::column().w_fill().gap(6.0)).children(|ui| {
                            for line in notes.lines().map(str::trim).filter(|l| !l.is_empty()) {
                                if line == "…" {
                                    ui.container(Style::column().pl(12.0)).children(|ui| {
                                        ui.text(line.to_string())
                                            .text_size(12.0)
                                            .text_color(muted);
                                    });
                                } else {
                                    ui.row().w_fill().items_start().gap(9.0).children(|ui| {
                                        ui.container(
                                            Style::row()
                                                .w(3.0)
                                                .h(3.0)
                                                .mt(6.0)
                                                .rounded(2.0)
                                                .bg(muted),
                                        );
                                        ui.text(line.to_string())
                                            .text_size(12.0)
                                            .text_color(muted)
                                            .w_fill();
                                    });
                                }
                            }
                        });
                    }
                    if !auto {
                        ui.text("这个 release 没有安装包附件，只能手动下载")
                            .text_size(12.0)
                            .text_color(muted);
                    }
                }
                UpdatePhase::Downloading { downloaded, total } => {
                    let size_text = match total {
                        Some(t) => format!("{} / {}", format_mb(*downloaded), format_mb(*t)),
                        None => format!("{} / 总大小未知", format_mb(*downloaded)),
                    };
                    match total {
                        Some(t) if *t > 0 => {
                            let pct = (*downloaded as f32 / *t as f32 * 100.0).clamp(0.0, 100.0);
                            ui.container(Style::column().w_fill().gap(8.0)).children(|ui| {
                                ui.progress(Some((pct as f64 / 100.0).clamp(0.0, 1.0)));
                                ui.row().w_fill().items_center().justify_between().children(|ui| {
                                    ui.text(size_text.clone())
                                        .text_size(12.0)
                                        .text_color(muted);
                                    ui.text(format!("{pct:.0}%"))
                                        .text_size(12.0)
                                        .text_color(muted);
                                });
                            });
                        }
                        _ => {
                            ui.container(Style::column().w_fill().gap(8.0)).children(|ui| {
                                ui.progress(None);
                                ui.text(size_text.clone())
                                    .text_size(12.0)
                                    .text_color(muted);
                            });
                        }
                    }
                }
                UpdatePhase::Installing => {
                    ui.progress(None);
                }
                UpdatePhase::NoRelease => {
                    ui.text("这个源上暂时没有 release，先按源码自己编")
                        .text_size(12.0)
                        .text_color(muted);
                }
                UpdatePhase::Failed { message } => {
                    ui.text(format!("{message} · 需要能连上 {}", source.label()))
                        .text_size(12.0)
                        .text_color(muted);
                }
            }

            // 底栏
            ui.container(Style::row().w_fill().h(1.0).mt(2.0).bg(t.border));
            ui.row().w_fill().items_center().justify_between().gap(8.0).children(|ui| {
                let footer_left = if checking {
                    format!("正在查询 {} 的最新版本", source.label())
                } else if busy {
                    String::new()
                } else {
                    app.update_checked_at
                        .map(|at| format!("上次检查 {}", format_ago(at.elapsed())))
                        .unwrap_or_default()
                };
                ui.container(Style::row().fill().min_w(0.0)).children(|ui| {
                    ui.text(footer_left)
                        .text_size(12.0)
                        .text_color(muted)
                        .truncate()
                        .w_fill();
                });
                ui.container(Style::row().items_center().gap(8.0)).children(|ui| {
                    if let UpdatePhase::Available {
                        url,
                        installer,
                        sha256,
                        ..
                    } = &phase
                    {
                        if installer.is_some() && sha256.is_some() {
                            let url = url.clone();
                            if ui
                                .button("下载页")
                                .link()
                                .small()
                                .icon_end(IconName::ExternalLink)
                                .clicked()
                            {
                                open_url(&url);
                            }
                        }
                    }
                    if !busy
                        && ui
                            .button("重新检查")
                            .ghost()
                            .small()
                            .icon(IconName::Refresh)
                            .clicked()
                    {
                        app.start_update_check();
                        ui.request_repaint();
                    }
                });
            });
    });
}

fn status_text(ui: &mut Ui<'_>, phase: &UpdatePhase, t: &Theme) {
    let muted = t.muted_foreground;
    match phase {
        UpdatePhase::Available { .. } => {
            ui.row().items_center().gap(7.0).children(|ui| {
                ui.container(
                    Style::row()
                        .w(6.0)
                        .h(6.0)
                        .rounded(3.0)
                        .bg(t.accent),
                );
                ui.text("有新版本")
                    .text_size(12.0)
                    .font_medium()
                    .text_color(t.accent);
                ui.text(format!("· 当前 v{}", env!("CARGO_PKG_VERSION")))
                    .text_size(12.0)
                    .mono()
                    .text_color(muted);
            });
        }
        UpdatePhase::Latest { version } => {
            ui.row().items_center().gap(7.0).children(|ui| {
                ui.text("已是最新")
                    .text_size(12.0)
                    .text_color(t.foreground);
                ui.text(format!("· 当前 {version}"))
                    .text_size(12.0)
                    .mono()
                    .text_color(muted);
            });
        }
        UpdatePhase::Checking => {
            ui.text("正在检查…")
                .text_size(12.0)
                .text_color(t.foreground);
        }
        UpdatePhase::Downloading { .. } => {
            ui.text("正在下载安装包…")
                .text_size(12.0)
                .text_color(t.foreground);
        }
        UpdatePhase::Installing => {
            ui.text("正在安装，应用随后退出")
                .text_size(12.0)
                .text_color(t.foreground);
        }
        UpdatePhase::NoRelease => {
            ui.text("还没有发布版本")
                .text_size(12.0)
                .text_color(t.foreground);
        }
        UpdatePhase::Failed { .. } => {
            ui.text("检查失败")
                .text_size(12.0)
                .font_medium()
                .text_color(t.danger);
        }
        UpdatePhase::Idle => {
            ui.text("还没检查过")
                .text_size(12.0)
                .text_color(muted);
        }
    }
}