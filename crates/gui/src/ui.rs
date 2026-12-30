//! CPUI 界面绘制: 暖米色双卡片布局 + 自绘标题栏.
//!
//! 所有状态都在 `AppState` 里, 这里每帧根据状态重画; 点击动作直接改状态.

use std::path::{Path, PathBuf};
use std::time::Duration;

use cpui::{Align, Color, IconName, Side, Style, Ui, Widget};

use crate::app::{count, format_uptime, AppState, RightTab, Stage, PREVIEW_ROWS};
use crate::theme::popover;

pub(crate) struct ColumnRow {
    pub(crate) name: String,
    pub(crate) ty: String,
    pub(crate) hidden: bool,
}

const TITLE_H: f32 = 40.0;

pub(crate) fn transparent() -> Color {
    Color::hex(0x000000).alpha(0.0)
}

pub(crate) fn render(app: &mut AppState, ui: &mut Ui<'_>) {
    let t = ui.theme();
    let win = ui.window_size();
    ui.container(
        Style::row()
            .size(win.0, win.1)
            .bg(t.background),
    )
    .children(|ui| {
        ui.container(
            Style::column()
                .w_fill()
                .h_fill()
                .bg(t.background),
        )
        .children(|ui| {
            // 主界面: 左右两张卡片, 外边距 8, 中间 8.
            ui.container(
                Style::row()
                    .w_fill()
                    .fill()
                    .p(8.0)
                    .gap(8.0),
            )
            .children(|ui| {
                left_card(ui, app);
                right_card(ui, app);
            });

            // 底部提示条盖在卡片上.
            if app.toast_open && !app.toast_title().is_empty() {
                toast(ui, app);
            }

            // 设置弹窗盖在最上层.
            if app.settings_open {
                crate::ui_settings::settings_dialog(ui, app);
            }
        });
    });
}

fn stopwatch_text(app: &AppState) -> String {
    app.stopwatch
        .elapsed()
        .map(|e| format!("{} {}", app.stopwatch.label, format_uptime(e)))
        .unwrap_or_default()
}

/// 自绘复选/三态框: 全选打勾, 部分选横杠, 未选空框. 返回是否点击.
pub(crate) fn toggle_box(
    ui: &mut Ui<'_>,
    checked: bool,
    partial: bool,
    disabled: bool,
) -> bool {
    let t = ui.theme();
    let filled = checked || partial;
    let bg = if filled { t.accent } else { t.surface };
    let border = if filled { t.accent } else { t.border };
    let box_style = Style::row()
        .w(16.0)
        .h(16.0)
        .rounded(4.0)
        .border(1.0, border)
        .bg(bg)
        .items_center()
        .justify_center();
    let (_, resp) = ui
        .container(box_style)
        .children_with_response(|ui| {
            if checked {
                ui.icon(IconName::Check)
                    .size(11.0)
                    .text_color(t.accent_foreground);
            } else if partial {
                ui.container(
                    Style::row()
                        .w(7.0)
                        .h(2.0)
                        .rounded(1.0)
                        .bg(t.accent_foreground),
                );
            }
        });
    if disabled { false } else { resp.clicked() }
}

fn tooltip_below(ui: &mut Ui<'_>, response: &cpui::Response, text: impl std::fmt::Display) {
    ui.tooltip_with(response, text).side(Side::Bottom);
}

/// 标题栏窗口按钮: 最小化 / 最大化(还原) / 关闭共用同一套尺寸与悬停样式.
struct WindowButton {
    icon: IconName,
    key: &'static str,
    danger: bool,
}

impl Widget for WindowButton {
    fn show(self, ui: &mut Ui<'_>) -> cpui::Response {
        let t = ui.theme();
        let hovered = ui.local(self.key, || false);
        let ((), response) = ui
            .container(
                Style::row()
                    .w(26.0)
                    .h(26.0)
                    .items_center()
                    .justify_center()
                    .rounded(6.0)
                    .bg(if hovered {
                        if self.danger { t.danger } else { t.muted }
                    } else {
                        transparent()
                    }),
            )
            .children_with_response(|ui| {
                let color = if hovered {
                    if self.danger {
                        t.danger_foreground
                    } else {
                        t.foreground
                    }
                } else {
                    t.muted_foreground
                };
                ui.icon(self.icon).size(12.0).text_color(color);
            });
        if response.hovered() != hovered {
            ui.local_mut(self.key, || false, |value| *value = response.hovered());
            ui.request_repaint_after(Duration::from_millis(16));
        }
        response
    }
}

fn window_buttons(ui: &mut Ui<'_>) {
    let maximized = ui.window_maximized();
    ui.row().gap(4.0).items_center().children(|ui| {
        if ui
            .add(WindowButton {
                icon: IconName::Minus,
                key: "p2c-window-min-hover",
                danger: false,
            })
            .aria_label("最小化")
            .tooltip("最小化")
            .clicked()
        {
            ui.minimize_window();
        }
        if ui
            .add(WindowButton {
                icon: if maximized {
                    IconName::WindowRestore
                } else {
                    IconName::WindowMaximize
                },
                key: "p2c-window-max-hover",
                danger: false,
            })
            .aria_label(if maximized { "还原" } else { "最大化" })
            .maximize_button()
            .tooltip(if maximized { "还原" } else { "最大化" })
            .clicked()
        {
            ui.set_window_maximized(!maximized);
        }
        if ui
            .add(WindowButton {
                icon: IconName::Close,
                key: "p2c-window-close-hover",
                danger: true,
            })
            .aria_label("关闭")
            .clicked()
        {
            ui.request_close();
        }
    });
}

fn left_card(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let busy = app.stage == Stage::Loading || app.stage == Stage::Exporting;
    let mut update_trigger: Option<cpui::Response> = None;

    ui.container(
        Style::column()
            .w(264.0)
            .h_fill()
            .bg(t.surface)
            .border(1.0, t.border)
            .rounded(t.radius_lg)
            .overflow_hidden(),
    )
    .children(|ui| {
        let ((), header) = ui
            .container(
                Style::row()
                    .w_fill()
                    .h(TITLE_H)
                    .items_center()
                    .px(8.0)
                    .gap(4.0),
            )
            .children_with_response(|ui| {
                if ui
                    .button("")
                    .icon(IconName::Gear)
                    .ghost()
                    .small()
                    .icon_only()
                    .aria_label("设置")
                    .w(28.0)
                    .tooltip("设置")
                    .clicked()
                {
                    app.settings_open = true;
                }

                // 检查更新: 点开卡片时才去查一次
                let trig = ui
                    .button("")
                    .icon(IconName::Refresh)
                    .ghost()
                    .small()
                    .icon_only()
                    .aria_label("检查更新")
                    .w(28.0)
                    .tooltip("检查更新")
                    .response();
                update_trigger = Some(trig);

                ui.spacer();

                if app.stage == Stage::Loading {
                    let text = stopwatch_text(app);
                    if !text.is_empty() {
                        ui.text(text)
                            .text_size(12.0)
                            .text_color(t.muted_foreground);
                    }
                }

                if !busy && !app.files.is_empty() {
                    if ui
                        .button("添加")
                        .ghost()
                        .small()
                        .tooltip("向队列添加更多 pbix")
                        .clicked()
                    {
                        app.choose_files_append(ui);
                    }
                }

                if ui
                    .button("")
                    .icon(IconName::FolderOpen)
                    .ghost()
                    .small()
                    .icon_only()
                    .aria_label("打开 pbix")
                    .w(28.0)
                    .tooltip("打开 .pbix（可多选）")
                    .disabled(busy)
                    .clicked()
                {
                    app.choose_file(ui);
                }
            });
        if header.pressed() {
            ui.drag_window();
        }
        if header.double_clicked() {
            ui.set_window_maximized(!ui.window_maximized());
        }

        if let Some(trig) = update_trigger {
            let was_open = app.update_open;
            let result = ui
                .popover(&trig)
                .side(Side::Bottom)
                .align(Align::Start)
                .w(360.0)
                .children(|ui| {
                    crate::ui_settings::update_card(ui, app);
                });
            let now_open = result.is_some();
            if now_open && !was_open {
                app.start_update_check();
                ui.request_repaint();
            }
            app.update_open = now_open;
        }

        if app.file.is_some() {
            table_pane(ui, app);
        }
    });
}

fn right_card(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let body_empty = app.file.is_none();

    ui.container(
        Style::column()
            .fill()
            .min_w(0.0)
            .bg(t.surface)
            .border(1.0, t.border)
            .rounded(t.radius_lg)
            .overflow_hidden(),
    )
    .children(|ui| {
        let (_, header) = ui
            .container(
                Style::row()
                    .w_fill()
                    .h(TITLE_H)
                    .items_center()
                    .pl(16.0)
                    .pr(8.0)
                    .gap(8.0),
            )
            .children_with_response(|ui| {
                // 路径: 目录可省略, 文件名完整; 空白处拖窗口.
                ui.container(
                    Style::row()
                        .fill()
                        .h_fill()
                        .min_w(0.0)
                        .items_center()
                        .gap(2.0),
                )
                .children(|ui| {
                    if let Some(path) = &app.file {
                        let full = path.display().to_string();
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let (dir, name) = match full.strip_suffix(&name) {
                            Some(dir) => (dir.to_string(), name),
                            None => (full, String::new()),
                        };
                        ui.container(Style::row().max_w(240.0)).children(|ui| {
                            ui.text(dir)
                                .text_size(12.0)
                                .text_color(t.muted_foreground)
                                .truncate()
                                .w_fill();
                        });
                        ui.container(Style::row().max_w(300.0)).children(|ui| {
                            ui.text(name)
                                .text_size(12.0)
                                .text_color(t.muted_foreground)
                                .truncate()
                                .w_fill();
                        });
                    } else {
                        ui.text("未选择文件")
                            .text_size(12.0)
                            .text_color(t.muted_foreground);
                    }
                });

                // 导出 / 取消按钮.
                let exporting = app.stage == Stage::Exporting;
                let batch_loading = app.batch_mode && app.stage == Stage::Loading;
                let busy_for_cancel = exporting || batch_loading;
                if busy_for_cancel {
                    let label = if app.cancel_requested {
                        "取消中…"
                    } else {
                        "取消"
                    };
                    if ui
                        .button(label)
                        .outline()
                        .small()
                        .disabled(app.cancel_requested)
                        .clicked()
                    {
                        app.request_cancel();
                    }
                } else {
                    let included_entries = app.included_entries();
                    let included = included_entries.len();
                    let all_have_columns = included_entries
                        .iter()
                        .all(|&(fi, ti)| !app.columns_of_at(fi, ti).is_empty());
                    let can_export = (app.stage == Stage::Ready || app.stage == Stage::Done)
                        && included > 0
                        && all_have_columns;
                    let label = if included > 1 {
                        format!("导出 {included} 张表")
                    } else {
                        "导出".to_string()
                    };
                    if ui
                        .button(label)
                        .primary()
                        .small()
                        .disabled(!can_export)
                        .clicked()
                    {
                        app.export_included(ui);
                    }
                }

                window_buttons(ui);
            });
        if header.pressed() {
            ui.drag_window();
        }
        if header.double_clicked() {
            ui.set_window_maximized(!ui.window_maximized());
        }

        if body_empty {
            empty_state(ui, app);
        } else {
            column_pane(ui, app);
        }
    });
}

fn empty_state(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let pop = popover(&t);
    let hovering = ui.files_hovering();
    let recent: Vec<PathBuf> = app
        .settings
        .recent_files
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.is_file() && is_pbix(p))
        .take(6)
        .collect();

    ui.container(Style::column().w_fill().fill().p(16.0)).children(|ui| {
        let zone = Style::column()
            .w_fill()
            .h_fill()
            .items_center()
            .justify_center()
            .rounded(12.0)
            .border(1.0, if hovering { t.accent } else { t.border })
            .border_dashed()
            .bg(if hovering {
                t.accent.alpha(0.08)
            } else {
                pop.alpha(0.55)
            })
            .px(48.0)
            .py(32.0);
        ui.container(zone).children(|ui| {
            let center = ui.container(
                Style::column()
                    .w_fill()
                    .max_w(560.0)
                    .items_center(),
            );
            center.children(|ui| {
                ui.container(
                    Style::row()
                        .w(34.0)
                        .h(34.0)
                        .rounded(9.0)
                        .bg(t.accent.alpha(0.10))
                        .items_center()
                        .justify_center(),
                )
                .children(|ui| {
                    ui.icon(IconName::Upload).size(18.0).text_color(t.accent);
                });
                ui.container(Style::column().pt(11.0)).children(|ui| {
                    ui.text("拖入 .pbix 文件")
                        .text_size(14.0)
                        .font_medium()
                        .text_color(t.foreground);
                });
                ui.container(Style::column().pt(3.0)).children(|ui| {
                    ui.text("也可以点击下方按钮, 一次选择多个文件")
                        .text_size(12.0)
                        .text_color(t.muted_foreground);
                });
                ui.container(Style::column().pt(14.0)).children(|ui| {
                    if ui.button("选择文件").primary().clicked() {
                        app.choose_file(ui);
                    }
                });

                if !recent.is_empty() {
                    ui.container(Style::column().w_fill().pt(30.0)).children(|ui| {
                        ui.container(Style::column().px(8.0).pb(4.0)).children(|ui| {
                            ui.text("最近打开")
                                .text_size(12.0)
                                .text_color(t.muted_foreground);
                        });
                        ui.container(
                            Style::column()
                                .w_fill()
                                .rounded(10.0)
                                .border(1.0, t.border)
                                .bg(pop),
                        )
                        .children(|ui| {
                            for (ix, path) in recent.iter().enumerate() {
                                ui.key(("recent", ix), |ui| {
                                    let name = path
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    let dir = path
                                        .parent()
                                        .map(|d| d.display().to_string())
                                        .unwrap_or_default();
                                    let hover_key = ("p2c-recent-hover", ix);
                                    let hovered = ui.local(hover_key, || false);
                                    let row = Style::row()
                                        .w_fill()
                                        .items_center()
                                        .gap(10.0)
                                        .px(12.0)
                                        .py(9.0)
                                        .bg(if hovered { t.muted } else { transparent() });
                                    let (_, resp) = ui
                                        .container(row)
                                        .children_with_response(|ui| {
                                            ui.container(
                                                Style::row()
                                                    .w(30.0)
                                                    .h(30.0)
                                                    .rounded(8.0)
                                                    .border(1.0, t.border)
                                                    .bg(t.border.alpha(0.45))
                                                    .items_center()
                                                    .justify_center(),
                                            )
                                            .children(|ui| {
                                                ui.icon(IconName::File)
                                                    .size(15.0)
                                                    .text_color(t.muted_foreground);
                                            });
                                            ui.container(
                                                Style::column()
                                                    .fill()
                                                    .min_w(0.0),
                                            )
                                            .children(|ui| {
                                                ui.text(name)
                                                    .text_size(13.0)
                                                    .text_color(t.foreground)
                                                    .truncate();
                                                ui.text(dir)
                                                    .text_size(12.0)
                                                    .text_color(t.muted_foreground)
                                                    .truncate();
                                            });
                                            ui.icon(IconName::ChevronRight)
                                                .size(13.0)
                                                .text_color(t.muted_foreground);
                                        });
                                    if resp.hovered() != hovered {
                                        ui.local_mut(hover_key, || false, |value| {
                                            *value = resp.hovered()
                                        });
                                        ui.request_repaint_after(Duration::from_millis(16));
                                    }
                                    if resp.clicked() {
                                        app.load(path.clone());
                                    }
                                    if ix + 1 < recent.len() {
                                        ui.container(
                                            Style::row().w_fill().h(1.0).bg(t.border.alpha(0.7)),
                                        );
                                    }
                                });
                            }
                        });
                    });
                }
            });
        });
    });
}

fn table_pane(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let busy = app.stage == Stage::Loading || app.stage == Stage::Exporting;

    // 表头单行工具栏: 三态全选 + 表 N/M + 浅底搜索框 + 展开/收起.
    let included_total = app.included_count();
    let table_total: usize = app.files.iter().map(|f| f.tables.len()).sum();
    let all_tables = table_total > 0 && included_total == table_total;
    let some_tables = included_total > 0 && included_total < table_total;

    ui.container(
        Style::row()
            .w_fill()
            .h(36.0)
            .items_center()
            .gap(4.0)
            .px(8.0),
    )
    .children(|ui| {
        if toggle_box(ui, all_tables, some_tables, busy) {
            app.set_all_tables(!all_tables);
        }
        ui.text("表")
            .text_size(12.0)
            .font_medium()
            .text_color(t.foreground);
        ui.text(format!("{included_total}/{table_total}"))
            .text_size(12.0)
            .text_color(t.muted_foreground);

        // 浅底色无图标搜索框: 占满剩余宽度.
        ui.container(
            Style::row()
                .fill()
                .min_w(56.0)
                .h(24.0)
                .rounded(7.0)
                .bg(t.muted)
                .items_center()
                .px(6.0),
        )
        .children(|ui| {
            let _ = ui
                .text_input(&mut app.table_filter)
                .placeholder("搜索表名")
                .small()
                .unframed()
                .w_fill();
        });

        if ui
            .button("")
            .icon(IconName::ExpandAll)
            .ghost()
            .small()
            .icon_only()
            .aria_label("全部展开")
            .w(26.0)
            .disabled(app.files.is_empty())
            .tooltip("全部展开")
            .clicked()
        {
            app.set_all_expanded(true);
        }

        if ui
            .button("")
            .icon(IconName::CollapseAll)
            .ghost()
            .small()
            .icon_only()
            .aria_label("全部收起")
            .w(26.0)
            .disabled(app.files.is_empty())
            .tooltip("全部收起")
            .clicked()
        {
            app.set_all_expanded(false);
        }
    });

    let query = app.table_filter.trim().to_lowercase();
    let filtering = !query.is_empty();

    // 先把过滤后的可见项算出来, 避免在闭包里长时间借用 files.
    let mut visible_files: Vec<(usize, Vec<usize>)> = Vec::new();
    for (fi, item) in app.files.iter().enumerate() {
        let file_name = item
            .path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let file_matches = filtering && file_name.to_lowercase().contains(&query);
        let matched: Vec<usize> = (0..item.tables.len())
            .filter(|&ti| {
                !filtering
                    || file_matches
                    || item.tables[ti].name.to_lowercase().contains(&query)
            })
            .collect();
        if !matched.is_empty() {
            visible_files.push((fi, matched));
        }
    }
    let shown_any = !visible_files.is_empty();

    ui.scroll()
        .w_fill()
        .fill()
        .px(8.0)
        .pb(8.0)
        .children(|ui| {
            ui.container(Style::column().w_fill().gap(4.0)).children(|ui| {
                if app.files.is_empty() {
                    let text = match app.stage {
                        Stage::Loading => "正在读取",
                        Stage::Empty => "",
                        _ => "没有可导出的表",
                    };
                    ui.container(Style::column().px(12.0).py(8.0)).children(|ui| {
                        ui.text(text)
                            .text_size(13.0)
                            .text_color(t.muted_foreground);
                    });
                }

                for (fi, matched) in visible_files {
                    file_node(ui, app, fi, &matched, filtering, busy);
                }

                if !app.files.is_empty() && !shown_any && filtering {
                    ui.container(Style::column().px(12.0).py(8.0)).children(|ui| {
                        ui.text("没有匹配的表")
                            .text_size(13.0)
                            .text_color(t.muted_foreground);
                    });
                }
            });
        });
}

fn file_node(
    ui: &mut Ui<'_>,
    app: &mut AppState,
    fi: usize,
    matched: &[usize],
    filtering: bool,
    busy: bool,
) {
    let t = ui.theme();
    let Some(item) = app.files.get(fi) else {
        return;
    };
    let expanded = item.expanded || filtering;
    let file_name = item
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let checked = item.included.iter().filter(|on| **on).count();
    let total = item.tables.len();

    ui.key(("file", fi), |ui| {
        ui.container(
            Style::row()
                .w_fill()
                .h(32.0)
                .items_center()
                .gap(4.0)
                .px(8.0)
                .rounded(8.0),
        )
        .children(|ui| {
            let hover_key = ("p2c-file-hover", fi);
            let hovered = ui.local(hover_key, || false);
            let (_, main) = ui
                .container(
                    Style::row()
                        .fill()
                        .h_fill()
                        .items_center()
                        .gap(4.0)
                        .rounded(6.0)
                        .bg(if hovered { t.muted } else { transparent() }),
                )
                .children_with_response(|ui| {
                    ui.icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(13.0)
                    .text_color(t.muted_foreground);
                    ui.text(file_name.clone())
                        .text_size(13.0)
                        .text_color(t.foreground)
                        .truncate()
                        .w_fill();
                    ui.text(format!("{checked}/{total}"))
                        .text_size(12.0)
                        .text_color(t.muted_foreground);
                });
            if main.hovered() != hovered {
                ui.local_mut(hover_key, || false, |value| *value = main.hovered());
                ui.request_repaint_after(Duration::from_millis(16));
            }
            if main.clicked() {
                app.toggle_file_expanded(fi);
            }

            if ui
                .button("")
                .icon(IconName::Close)
                .ghost()
                .small()
                .icon_only()
                .aria_label("从队列移除")
                .w(24.0)
                .disabled(busy)
                .tooltip("从队列移除")
                .clicked()
            {
                app.remove_file(fi);
            }
        });

        if !expanded {
            return;
        }

        // 表节点: 仅保留缩进, 左侧不画小竖条.
        ui.container(
            Style::column()
                .w_fill()
                .pl(9.0)
                .gap(4.0),
        )
        .children(|ui| {
            for &ti in matched {
                table_row(ui, app, fi, ti);
            }
        });
    });
}

fn table_row(ui: &mut Ui<'_>, app: &mut AppState, fi: usize, ti: usize) {
    let t = ui.theme();
    let Some(item) = app.files.get(fi) else {
        return;
    };
    let Some(table) = item.tables.get(ti) else {
        return;
    };
    let name = table.name.clone();
    let rows = table.rows;
    let col_count = table.columns.len();
    let focused = app.active == fi && app.selected == Some(ti);
    let included = item.included.get(ti).copied().unwrap_or(false);
    let mark = item.exported.get(ti).cloned().flatten();
    let writing = app.stage == Stage::Exporting && app.current_table == Some((fi, ti));
    let verifying = writing && app.verify_progress.is_some();

    ui.key(("table", fi, ti), |ui| {
        let hover_key = ("p2c-table-hover", fi * 100_000 + ti);
        let hovered = ui.local(hover_key, || false);
        let bg = if focused {
            t.selection
        } else if hovered {
            t.muted
        } else {
            transparent()
        };
        let (_, row) = ui
            .container(
                Style::row()
                    .w_fill()
                    .items_start()
                    .gap(8.0)
                    .px(8.0)
                    .py(6.0)
                    .rounded(8.0)
                    .bg(bg),
            )
            .children_with_response(|ui| {
                // 勾选框: 单独接收点击, 只切换 included.
                ui.container(Style::column().pt(2.0)).children(|ui| {
                    if toggle_box(ui, included, false, false) {
                        app.toggle_table(fi, ti, !included);
                    }
                });

                let (_, body) = ui
                    .container(
                        Style::column()
                            .fill()
                            .min_w(0.0)
                            .gap(2.0),
                    )
                    .children_with_response(|ui| {
                        ui.text(name)
                            .text_size(13.0)
                            .text_color(t.foreground)
                            .truncate();
                        ui.text(format!("{} 行 · {} 列", crate::app::count(rows), col_count))
                            .text_size(12.0)
                            .text_color(t.muted_foreground);
                        if writing {
                            ui.text(if verifying { "正在校验" } else { "正在导出" })
                                .text_size(12.0)
                                .text_color(t.foreground);
                        } else if let Some(summary) = &mark {
                            ui.row().gap(4.0).items_center().children(|ui| {
                                ui.icon(IconName::Check)
                                    .size(12.0)
                                    .text_color(t.muted_foreground);
                                ui.text(format!(
                                    "已导出 · {} · {}",
                                    format_uptime(summary.elapsed),
                                    crate::app::bytes(summary.bytes)
                                ))
                                .text_size(12.0)
                                .text_color(t.muted_foreground);
                            });
                        }
                    });
                if body.clicked() {
                    app.select_table(fi, ti);
                }
            });
        // 用整行矩形判断 hover, 让勾选框和文字一起亮起来.
        let inside = ui
            .pointer()
            .is_some_and(|(x, y)| row.rect().contains(x, y));
        if inside != hovered {
            ui.local_mut(hover_key, || false, |value| *value = inside);
            ui.request_repaint_after(Duration::from_millis(16));
        }
    });
}

fn column_pane(ui: &mut Ui<'_>, app: &mut AppState) {
    if app.right_tab == RightTab::Preview {
        preview_pane(ui, app);
    } else {
        columns_pane(ui, app);
    }
}

/// 右侧卡片顶部的「列 / 预览」分段页签.
fn right_tabs(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    ui.container(
        Style::row()
            .rounded(8.0)
            .bg(t.muted)
            .p(2.0)
            .gap(2.0),
    )
    .children(|ui| {
        for (tab, label, key) in [
            (RightTab::Columns, "列", "p2c-tab-columns"),
            (RightTab::Preview, "预览", "p2c-tab-preview"),
        ] {
            let active = app.right_tab == tab;
            let hovered = ui.local(key, || false);
            let (_, resp) = ui
                .container(
                    Style::row()
                        .h(24.0)
                        .px(12.0)
                        .items_center()
                        .rounded(6.0)
                        .border(1.0, if active { t.border } else { transparent() })
                        .bg(if active {
                            popover(&t)
                        } else if hovered {
                            t.muted
                        } else {
                            transparent()
                        }),
                )
                .children_with_response(|ui| {
                    if active {
                        ui.text(label)
                            .text_size(13.0)
                            .font_medium()
                            .text_color(t.foreground);
                    } else {
                        ui.text(label)
                            .text_size(13.0)
                            .text_color(t.muted_foreground);
                    }
                });
            if resp.hovered() != hovered {
                ui.local_mut(key, || false, |value| *value = resp.hovered());
                ui.request_repaint_after(Duration::from_millis(16));
            }
            if resp.clicked() && !active {
                app.set_right_tab(tab);
                ui.request_repaint();
            }
        }
    });
}

fn columns_pane(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let table_ix = app.selected;
    let visible_all = table_ix
        .map(|ix| app.visible_columns(ix))
        .unwrap_or_default();
    let total = visible_all.len();
    let picked = app.selected_column_count();
    let can_toggle = app.stage != Stage::Exporting;

    let query = app.column_filter.trim().to_lowercase();
    let filtering = !query.is_empty();
    let visible: Vec<(usize, ColumnRow)> = if query.is_empty() {
        visible_all
    } else {
        visible_all
            .into_iter()
            .filter(|(_, c)| c.name.to_lowercase().contains(&query))
            .collect()
    };
    let all_cols = total > 0 && picked == total;
    let some_cols = picked > 0 && picked < total;
    let excluded = table_ix
        .map(|ix| {
            !app.files
                .get(app.active)
                .and_then(|f| f.included.get(ix))
                .copied()
                .unwrap_or(false)
        })
        .unwrap_or(false);

    ui.container(
        Style::row()
            .w_fill()
            .h(40.0)
            .items_center()
            .gap(8.0)
            .px(16.0),
    )
    .children(|ui| {
        right_tabs(ui, app);
        if toggle_box(ui, all_cols, some_cols, !can_toggle) {
            app.select_all_columns(!all_cols);
        }
        ui.text("列")
            .text_size(12.0)
            .text_color(t.muted_foreground);
        ui.text(format!("已选 {picked} / {total}"))
            .text_size(12.0)
            .text_color(t.muted_foreground);

        if table_ix.is_some() {
            ui.container(Style::row().w(168.0).h(24.0).rounded(7.0).bg(t.muted).items_center().px(6.0))
                .children(|ui| {
                    let _ = ui
                        .text_input(&mut app.column_filter)
                        .placeholder("搜索列名")
                        .small()
                        .unframed()
                        .w_fill();
                });
        }
        if filtering {
            ui.text(format!("匹配 {}", visible.len()))
                .text_size(12.0)
                .text_color(t.muted_foreground);
        }
        if excluded {
            ui.text("该表不导出")
                .text_size(12.0)
                .text_color(t.danger.alpha(0.8));
        }
        ui.spacer();
        // 隐藏列开关, 默认勾选.
        let (_, hidden_row) = ui
            .container(Style::row().items_center().gap(6.0))
            .children_with_response(|ui| {
                let _ = toggle_box(ui, app.settings.include_hidden, false, false);
                ui.text("隐藏列")
                    .text_size(12.0)
                    .text_color(t.muted_foreground);
            });
        if hidden_row.clicked() {
            app.toggle_hidden(!app.settings.include_hidden);
        }
    });

    ui.scroll()
        .w_fill()
        .fill()
        .children(|ui| {
            ui.container(Style::column().w_fill().pt(2.0).pb(8.0))
                .children(|ui| {
                    if visible.is_empty() {
                        let text = if filtering {
                            "没有匹配的列"
                        } else {
                            "选中一张表后在这里挑列"
                        };
                        ui.container(Style::column().px(24.0).py(8.0)).children(|ui| {
                            ui.text(text)
                                .text_size(13.0)
                                .text_color(t.muted_foreground);
                        });
                    }
                    let tix = table_ix.unwrap_or(0);
                    for (col_ix, col) in &visible {
                        let col_ix = *col_ix;
                        let checked = table_ix
                            .and_then(|ti| {
                                app.files
                                    .get(app.active)
                                    .and_then(|f| f.choice.get(ti))
                                    .and_then(|flags| flags.get(col_ix))
                                    .copied()
                            })
                            .unwrap_or(false);
                        ui.key(("col", col_ix), |ui| {
                            // 自己管 hover 状态: 不走 CPUI 过渡动画, 避免列行背景闪烁.
                            let hover_key = ("p2c-col-hover", col_ix);
                            let hovered = ui.local(hover_key, || false);
                            let (_, row) = ui
                                .container(
                                    Style::row()
                                        .w_fill()
                                        .h(32.0)
                                        .items_center()
                                        .gap(12.0)
                                        // 与表头「列」行的左右 16px 内边距对齐, 悬停底色内缩 8px.
                                        .mx(8.0)
                                        .pl(8.0)
                                        .pr(16.0)
                                        .rounded(8.0)
                                        .bg(if hovered { t.muted } else { transparent() }),
                                )
                                .children_with_response(|ui| {
                                    let _ = toggle_box(ui, checked, false, !can_toggle);
                                    ui.text(col.name.clone())
                                        .text_size(13.0)
                                        .text_color(t.foreground)
                                        .truncate()
                                        .w_fill();
                                    if col.hidden {
                                        ui.text("隐藏")
                                            .text_size(12.0)
                                            .text_color(t.muted_foreground);
                                    }
                                    ui.text(col.ty.clone())
                                        .text_size(12.0)
                                        .text_color(t.muted_foreground);
                                });
                            if row.hovered() != hovered {
                                ui.local_mut(hover_key, || false, |value| {
                                    *value = row.hovered()
                                });
                                ui.request_repaint_after(Duration::from_millis(16));
                            }
                            if row.clicked() && can_toggle {
                                app.toggle_column(tix, col_ix, !checked);
                            }
                        });
                    }
                });
        });
}

/// 预览页签: 工具栏 + 只读数据网格 / 加载 / 空 / 失败状态.
fn preview_pane(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    app.ensure_preview();

    let table_ix = app.selected;
    let table = table_ix.and_then(|ix| {
        app.files
            .get(app.active)
            .and_then(|f| f.tables.get(ix))
    });
    let table_name = table.map(|tb| tb.name.clone()).unwrap_or_default();
    let total_rows = table.map(|tb| tb.rows).unwrap_or(0);
    let picked = app.selected_column_count();
    let visible_total = table_ix
        .map(|ix| app.visible_columns(ix).len())
        .unwrap_or(0);

    ui.container(
        Style::row()
            .w_fill()
            .h(40.0)
            .items_center()
            .gap(10.0)
            .px(16.0),
    )
    .children(|ui| {
        right_tabs(ui, app);
        if table_ix.is_some() {
            ui.text(table_name.clone())
                .text_size(13.0)
                .font_medium()
                .text_color(t.foreground);
            ui.container(
                Style::row()
                    .w(3.0)
                    .h(3.0)
                    .rounded(1.5)
                    .bg(t.border_strong),
            );
            ui.text(format!("{} 行", count(total_rows)))
                .text_size(12.0)
                .text_color(t.muted_foreground);
        }
        ui.spacer();
        if table_ix.is_some() {
            ui.text(format!("按已选 {picked} / {visible_total} 列"))
                .text_size(12.0)
                .text_color(t.muted_foreground);
            if ui
                .button("")
                .icon(IconName::Refresh)
                .ghost()
                .small()
                .icon_only()
                .aria_label("重新读取预览")
                .w(28.0)
                .tooltip("重新读取预览")
                .clicked()
            {
                app.refresh_preview();
                ui.request_repaint();
            }
        }
    });

    let loaded_cols = app.preview_loaded_columns();
    if app.preview_loading && loaded_cols == 0 {
        preview_loading_state(ui, app);
    } else if let Some(err) = app.preview_error.clone() {
        preview_error_state(ui, app, &err);
    } else if table_ix.is_none() || app.files.is_empty() {
        preview_hint(
            ui,
            "选中一张表后在这里预览前 100 行",
            "预览只解第一段, 不改变导出队列与勾选状态",
            false,
        );
    } else if picked == 0 {
        preview_hint(
            ui,
            "没有勾选列, 先到「列」里勾选",
            "预览只显示当前勾选的列",
            false,
        );
    } else if app.preview_columns.is_empty() {
        preview_hint(
            ui,
            "选中一张表后在这里预览前 100 行",
            "预览只解第一段, 不改变导出队列与勾选状态",
            false,
        );
    } else if app.preview_total == 0 && !app.preview_loading {
        preview_hint(
            ui,
            "这张表没有数据行",
            "模型里没有可读取的行, 或这是 DirectQuery 表 (本地文件不含数据, 无法预览与导出)",
            true,
        );
    } else {
        preview_grid(ui, app);
    }
}

fn preview_loading_state(ui: &mut Ui<'_>, app: &AppState) {
    let t = ui.theme();
    ui.container(
        Style::column()
            .w_fill()
            .fill()
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(10.0),
    )
    .children(|ui| {
        ui.text("正在读取预览…")
            .text_size(13.0)
            .font_medium()
            .text_color(t.foreground);
        ui.container(Style::row().w(240.0)).children(|ui| {
            ui.progress(None);
        });
        let detail = if app.preview_columns.is_empty() {
            "正在读取第一段…".to_string()
        } else {
            format!("正在并行读取 {} 列…", app.preview_columns.len())
        };
        ui.text(detail)
            .text_size(12.0)
            .text_color(t.muted_foreground);
    });
}

fn preview_error_state(ui: &mut Ui<'_>, app: &mut AppState, message: &str) {
    let t = ui.theme();
    ui.container(
        Style::column()
            .w_fill()
            .fill()
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(10.0)
            .px(36.0),
    )
    .children(|ui| {
        ui.row().items_center().gap(7.0).children(|ui| {
            ui.container(
                Style::row()
                    .w(7.0)
                    .h(7.0)
                    .rounded(3.5)
                    .bg(t.danger),
            );
            ui.text("预览失败")
                .text_size(13.0)
                .font_medium()
                .text_color(t.danger);
        });
        ui.text(message.to_string())
            .text_size(12.0)
            .text_color(t.muted_foreground);
        if ui.button("重试").outline().small().clicked() {
            app.refresh_preview();
            ui.request_repaint();
        }
    });
}

fn preview_hint(ui: &mut Ui<'_>, title: &str, sub: &str, emphasized: bool) {
    let t = ui.theme();
    ui.container(
        Style::column()
            .w_fill()
            .fill()
            .min_h(0.0)
            .items_center()
            .justify_center()
            .gap(6.0)
            .px(36.0),
    )
    .children(|ui| {
        ui.text(title.to_string())
            .text_size(13.0)
            .text_color(if emphasized {
                t.foreground
            } else {
                t.muted_foreground
            });
        ui.text(sub.to_string())
            .text_size(12.0)
            .text_color(t.muted_foreground);
    });
}

fn display_units(text: &str) -> usize {
    text.chars()
        .map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 })
        .sum()
}

fn is_numeric_type(ty: &str) -> bool {
    matches!(ty, "Int64" | "Double" | "Decimal" | "Currency")
}

/// 只读数据网格: 固定表头 + 横向跟随滚动的数据区 + 底部状态行.
fn preview_grid(ui: &mut Ui<'_>, app: &AppState) {
    let t = ui.theme();
    let names = &app.preview_columns;
    let values = &app.preview_values;
    let row_count = app.preview_row_count();
    let table = app
        .selected
        .and_then(|ix| app.files.get(app.active).and_then(|f| f.tables.get(ix)));
    let metas: Vec<(String, bool)> = names
        .iter()
        .map(|name| {
            table
                .and_then(|tb| tb.columns.iter().find(|c| &c.name == name))
                .map(|c| (c.ty.clone(), c.hidden))
                .unwrap_or_else(|| (String::new(), false))
        })
        .collect();
    let widths: Vec<f32> = names
        .iter()
        .enumerate()
        .map(|(ci, name)| {
            let mut units = display_units(name);
            if let Some((ty, _)) = metas.get(ci) {
                units = units.max(display_units(ty).min(8));
            }
            if let Some(column) = values.get(ci).and_then(|v| v.as_ref()) {
                for cell in column {
                    if let Some(value) = cell {
                        units = units.max(display_units(value));
                    }
                }
            }
            ((units as f32) * 7.4 + 22.0).clamp(72.0, 260.0)
        })
        .collect();
    let total_width = 36.0 + widths.iter().sum::<f32>();

    ui.container(
        Style::column()
            .w_fill()
            .fill()
            .min_h(0.0),
    )
    .children(|ui| {
        // 表头: 自己也是双向滚动区(不显示滚动条), 横向偏移每帧跟随数据区.
        let ((), header) = ui
            .scroll()
            .both_axes()
            .w_fill()
            .h(44.0)
            .scrollbar(cpui::Scrollbar::Never)
            .bg(t.muted.alpha(0.45))
            .children_with_response(|ui| {
            ui.container(Style::row().h_fill().w(total_width))
                .children(|ui| {
                ui.container(
                    Style::row()
                        .w(36.0)
                        .h_fill()
                        .items_center()
                        .justify_end()
                        .pr(8.0),
                )
                .children(|ui| {
                    ui.text("#")
                        .text_size(11.0)
                        .text_color(t.muted_foreground);
                });
                for (ci, name) in names.iter().enumerate() {
                    let (ty, hidden) = metas
                        .get(ci)
                        .cloned()
                        .unwrap_or_else(|| (String::new(), false));
                    let numeric = is_numeric_type(&ty);
                    let mut cell = Style::column()
                        .w(widths[ci])
                        .h_fill()
                        .justify_center()
                        .px(10.0)
                        .gap(2.0);
                    cell = if numeric {
                        cell.items_end()
                    } else {
                        cell.items_start()
                    };
                    ui.container(cell).children(|ui| {
                        ui.row().items_center().gap(5.0).children(|ui| {
                            ui.text(name.clone())
                                .text_size(12.5)
                                .font_medium()
                                .text_color(t.foreground)
                                .truncate();
                            if hidden {
                                ui.container(
                                    Style::row()
                                        .px(4.0)
                                        .rounded(4.0)
                                        .border(1.0, t.border),
                                )
                                .children(|ui| {
                                    ui.text("隐藏")
                                        .text_size(10.0)
                                        .text_color(t.muted_foreground);
                                });
                            }
                        });
                        ui.text(ty)
                            .text_size(11.0)
                            .mono()
                            .text_color(t.muted_foreground);
                    });
                }
            });
        });
        ui.container(Style::row().w_fill().h(1.0).bg(t.border));

        // 数据区: 双向滚动.
        let ((), body) = ui
            .scroll()
            .both_axes()
            .w_fill()
            .fill()
            .min_h(0.0)
            .children_with_response(|ui| {
                ui.container(Style::column().w(total_width)).children(|ui| {
                    for ri in 0..row_count {
                        ui.container(Style::row().w_fill().h(30.0).items_center())
                            .hover(|s| s.bg(t.muted.alpha(0.55)))
                            .children(|ui| {
                            ui.container(
                                Style::row()
                                    .w(36.0)
                                    .h_fill()
                                    .items_center()
                                    .justify_end()
                                    .pr(8.0),
                            )
                            .children(|ui| {
                                ui.text(format!("{}", ri + 1))
                                    .text_size(11.0)
                                    .mono()
                                    .text_color(t.muted_foreground);
                            });
                            for ci in 0..names.len() {
                                let (ty, _) = metas
                                    .get(ci)
                                    .cloned()
                                    .unwrap_or_else(|| (String::new(), false));
                                let numeric = is_numeric_type(&ty);
                                let mut cell = Style::row()
                                    .w(widths[ci])
                                    .h_fill()
                                    .px(10.0)
                                    .items_center();
                                cell = if numeric { cell.justify_end() } else { cell };
                                ui.container(cell).children(|ui| {
                                    let column = values.get(ci).and_then(|v| v.as_ref());
                                    match column {
                                        // 这一列还没读完: 用浅色占位条
                                        None => {
                                            ui.container(
                                                Style::row()
                                                    .w((widths[ci] - 20.0).max(12.0))
                                                    .h(10.0)
                                                    .rounded(4.0)
                                                    .bg(t.muted),
                                            );
                                        }
                                        Some(column) => {
                                            match column.get(ri).and_then(|v| v.as_deref()) {
                                                Some(value) => {
                                                    let mut text = ui
                                                        .text(value)
                                                        .text_size(12.5)
                                                        .text_color(t.foreground);
                                                    if numeric {
                                                        text = text.mono().text_size(12.0);
                                                    }
                                                    text.truncate();
                                                }
                                                None => {
                                                    ui.text("NULL")
                                                        .text_size(12.0)
                                                        .italic()
                                                        .text_color(t.muted_foreground);
                                                }
                                            }
                                        }
                                    }
                                });
                            }
                        });
                        if ri + 1 < row_count {
                            ui.container(
                                Style::row()
                                    .w_fill()
                                    .h(1.0)
                                    .bg(t.border.alpha(0.55)),
                            );
                        }
                    }
                });
            });
        // 每帧把数据区的横向偏移同步给表头, 拖动滚动条时两边一起动.
        let x = ui.scroll_offset_x(&body);
        ui.set_scroll_offset_x(&header, x);

        ui.container(Style::row().w_fill().h(1.0).bg(t.border));
        ui.container(
            Style::row()
                .w_fill()
                .h(34.0)
                .items_center()
                .justify_between()
                .px(16.0),
        )
        .children(|ui| {
            let left_text = if app.preview_loading {
                format!(
                    "正在读取预览… 已读取 {} / {} 列",
                    app.preview_loaded_columns(),
                    names.len()
                )
            } else {
                format!("仅预览前 {PREVIEW_ROWS} 行")
            };
            ui.text(left_text)
                .text_size(12.0)
                .text_color(t.muted_foreground);
            ui.text(format!(
                "{} / {} 行",
                count(row_count as u64),
                count(app.preview_total)
            ))
            .text_size(12.0)
            .text_color(t.muted_foreground);
        });
    });
}

fn toast(ui: &mut Ui<'_>, app: &mut AppState) {
    let t = ui.theme();
    let pop = popover(&t);
    let exporting = app.stage == Stage::Exporting;
    let busy = exporting || (app.batch_mode && app.stage == Stage::Loading);
    let failed = app.error.is_some();
    let title = app.toast_title();
    let detail = app.toast_detail();
    let elapsed_text = stopwatch_text(app);
    let can_open_dir = !failed && app.file.as_deref().and_then(Path::parent).is_some();

    ui.container(
        Style::row()
            .absolute()
            .right(16.0)
            .bottom(16.0),
    )
    .children(|ui| {
        ui.container(
            Style::row()
                .w(480.0)
                .items_start()
                .gap(8.0)
                .rounded(12.0)
                .border(1.0, t.border)
                .bg(pop)
                .px(16.0)
                .py(12.0)
                .shadow(12.0, 4.0, t.shadow),
        )
        .children(|ui| {
            ui.container(Style::column().fill().min_w(0.0).gap(8.0)).children(|ui| {
                    // 标题行: 状态点 + 标题 + 耗时; 点标题打开所在文件夹.
                    let hover_key = "p2c-toast-title-hover";
                    let hovered = if can_open_dir {
                        ui.local(hover_key, || false)
                    } else {
                        false
                    };
                    let title_style = Style::row()
                        .w_fill()
                        .items_center()
                        .gap(8.0)
                        .rounded(6.0)
                        .bg(if hovered { t.muted } else { transparent() });
                    let (_, title_resp) = ui.container(title_style).children_with_response(|ui| {
                        if failed {
                            ui.container(
                                Style::row()
                                    .w(8.0)
                                    .h(8.0)
                                    .rounded(4.0)
                                    .bg(t.danger),
                            );
                        } else if busy {
                            ui.container(
                                Style::row()
                                    .w(8.0)
                                    .h(8.0)
                                    .rounded(4.0)
                                    .bg(t.success),
                            );
                        } else {
                            ui.icon(IconName::Check)
                                .size(13.0)
                                .text_color(t.muted_foreground);
                        }
                        ui.text(title)
                            .text_size(13.0)
                            .text_color(t.foreground)
                            .truncate()
                            .w_fill();
                        if !elapsed_text.is_empty() {
                            ui.text(elapsed_text)
                                .text_size(12.0)
                                .text_color(t.muted_foreground);
                        }
                    });
                    if can_open_dir {
                        if title_resp.hovered() != hovered {
                            ui.local_mut(hover_key, || false, |value| {
                                *value = title_resp.hovered()
                            });
                            ui.request_repaint_after(Duration::from_millis(16));
                        }
                        if title_resp.clicked() {
                            app.open_folder_of_file();
                        }
                        tooltip_below(ui, &title_resp, "打开所在文件夹");
                    }

                    if busy {
                        ui.row().w_fill().items_center().gap(12.0).children(|ui| {
                            let uncertain = app.preparing.is_some()
                                || app.export_wait_open.is_some()
                                || (app.batch_mode && app.stage == Stage::Loading);
                            if uncertain {
                                ui.progress(None);
                            } else {
                                ui.progress(Some((app.percent() as f64 / 100.0).clamp(0.0, 1.0)));
                            }
                            ui.text(detail)
                                .text_size(12.0)
                                .text_color(t.muted_foreground);
                        });
                    }
                });

                if ui
                    .button("")
                    .icon(IconName::Close)
                    .ghost()
                    .small()
                    .icon_only()
                    .aria_label("关闭提示")
                    .w(22.0)
                    .tooltip("关闭提示")
                    .clicked()
                {
                    app.toast_open = false;
                }
            });
        });
}

fn is_pbix(path: &Path) -> bool {
    path.extension()
        .map(|ext| ext.eq_ignore_ascii_case("pbix"))
        .unwrap_or(false)
}