//! 离屏渲染预览: 不需要开窗口就能把各状态画成 PNG, 用于检查布局.
//!
//! `cargo test -p pbix2csv-gui preview_screens -- --ignored --nocapture --offline`

#![cfg(test)]

use std::io::BufWriter;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use cpui::{Context, Offscreen, Theme};

use crate::app::{new_loaded_file, AppState, RightTab, SettingsNav, Stage, UpdatePhase};
use crate::theme::{warm_dark, warm_light};
use crate::worker::{ColumnView, TableView};

fn sample_paths() -> Vec<(PathBuf, Vec<TableView>)> {
    let sales = vec![
        ColumnView {
            name: "OrderID".into(),
            ty: "Int64".into(),
            hidden: false,
        },
        ColumnView {
            name: "OrderDate".into(),
            ty: "Date".into(),
            hidden: false,
        },
        ColumnView {
            name: "CustomerName".into(),
            ty: "String".into(),
            hidden: false,
        },
        ColumnView {
            name: "Region".into(),
            ty: "String".into(),
            hidden: false,
        },
        ColumnView {
            name: "Amount".into(),
            ty: "Decimal".into(),
            hidden: false,
        },
        ColumnView {
            name: "TaxRate".into(),
            ty: "Double".into(),
            hidden: false,
        },
        ColumnView {
            name: "RowId".into(),
            ty: "Int64".into(),
            hidden: true,
        },
    ];
    let calendar = vec![
        ColumnView {
            name: "Date".into(),
            ty: "Date".into(),
            hidden: false,
        },
        ColumnView {
            name: "Year".into(),
            ty: "Int64".into(),
            hidden: false,
        },
        ColumnView {
            name: "Quarter".into(),
            ty: "Int64".into(),
            hidden: false,
        },
        ColumnView {
            name: "MonthName".into(),
            ty: "String".into(),
            hidden: false,
        },
    ];
    vec![
        (
            PathBuf::from(r"D:\Data\2026\SalesAnalytics.pbix"),
            vec![
                TableView {
                    name: "Sales".into(),
                    rows: 1_250_000,
                    columns: sales.clone(),
                },
                TableView {
                    name: "Calendar".into(),
                    rows: 1_095,
                    columns: calendar.clone(),
                },
            ],
        ),
        (
            PathBuf::from(r"D:\Data\2026\Finance\FinanceReport.pbix"),
            vec![
                TableView {
                    name: "FactGL".into(),
                    rows: 860_400,
                    columns: sales.clone(),
                },
                TableView {
                    name: "BalanceSheet".into(),
                    rows: 12_480,
                    columns: calendar.clone(),
                },
            ],
        ),
    ]
}

fn load_sample(app: &mut AppState) {
    for (path, tables) in sample_paths() {
        app.files.push(new_loaded_file(path, tables));
    }
    app.file = Some(app.files[0].path.clone());
    app.active = 0;
    app.selected = Some(0);
    app.stage = Stage::Ready;
    app.batch_mode = true;
}

fn save_snapshot(target: &Offscreen, name: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("ui-preview");
    std::fs::create_dir_all(&dir).unwrap();
    let snapshot = target.snapshot();
    let path = dir.join(format!("{name}.png"));
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = png::Encoder::new(BufWriter::new(file), snapshot.width, snapshot.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let mut data = Vec::with_capacity(snapshot.pixels.len() * 4);
    for px in &snapshot.pixels {
        data.extend_from_slice(&[
            ((px >> 16) & 0xff) as u8,
            ((px >> 8) & 0xff) as u8,
            (px & 0xff) as u8,
            255,
        ]);
    }
    writer.write_image_data(&data).unwrap();
    println!("wrote {}", path.display());
}

fn render(state: &mut AppState, theme: Theme, name: &str) {
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(theme);
    ctx.frame(&mut target, state);
    ctx.frame(&mut target, state);
    save_snapshot(&target, name);
}

fn click_at(
    ctx: &mut Context,
    target: &mut Offscreen,
    state: &mut AppState,
    (x, y): (f32, f32),
) {
    ctx.input.pointer = Some((x, y));
    ctx.input.pressed = false;
    ctx.input.released = false;
    ctx.input.down = false;
    ctx.frame(target, state);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(target, state);
    ctx.input.pressed = false;
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(target, state);
    ctx.input.released = false;
    ctx.frame(target, state);
}

#[allow(dead_code)]
fn label_center(ctx: &Context, label: &str) -> Option<(f32, f32)> {
    use cpui::accesskit::Role;
    ctx.accessibility().nodes.iter().find_map(|(_, node)| {
        if node.role() == Role::Button && node.label().as_deref() == Some(label) {
            node.bounds()
                .map(|b| (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
        } else {
            None
        }
    })
}

#[test]
#[ignore]
fn preview_screens() {
    let light = warm_light();
    let dark = warm_dark();

    let mut empty = AppState::new();
    empty.settings.auto_check_update = false;
    empty.stage = Stage::Empty;
    render(&mut empty, light, "01-empty-light");
    render(&mut empty, dark, "02-empty-dark");

    let mut loaded = AppState::new();
    loaded.settings.auto_check_update = false;
    load_sample(&mut loaded);
    render(&mut loaded, light, "03-loaded-light");
    render(&mut loaded, dark, "04-loaded-dark");

    // 指针停在表节点勾选框上时, 整行都应有 hover 底色.
    let mut hover = AppState::new();
    hover.settings.auto_check_update = false;
    load_sample(&mut hover);
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(light);
    ctx.frame(&mut target, &mut hover);
    ctx.input.pointer = Some((48.0, 188.0));
    ctx.frame(&mut target, &mut hover);
    ctx.frame(&mut target, &mut hover);
    save_snapshot(&target, "16-loaded-hover-table-light");

    let mut settings = AppState::new();
    settings.settings.auto_check_update = false;
    load_sample(&mut settings);
    settings.settings_open = true;
    settings.settings_nav = SettingsNav::Export;
    render(&mut settings, light, "05-settings-light");
    render(&mut settings, dark, "06-settings-dark");

    let mut exporting = AppState::new();
    exporting.settings.auto_check_update = false;
    load_sample(&mut exporting);
    exporting.stage = Stage::Exporting;
    exporting.current_table = Some((0, 0));
    exporting.queue = vec![(0, 0), (0, 1), (1, 0)];
    exporting.queue_pos = 0;
    exporting.rows_done = 820_000;
    exporting.rows_total = 1_250_000;
    exporting.segment = 12;
    exporting.segments = 17;
    exporting.toast_open = true;
    exporting.stopwatch.start("耗时");
    render(&mut exporting, light, "07-exporting-light");
    render(&mut exporting, dark, "08-exporting-dark");

    let mut verifying = AppState::new();
    verifying.settings.auto_check_update = false;
    load_sample(&mut verifying);
    verifying.stage = Stage::Exporting;
    verifying.current_table = Some((0, 0));
    verifying.queue = vec![(0, 0)];
    verifying.verify_progress = Some((734_003_200, 1_073_741_824));
    verifying.toast_open = true;
    verifying.stopwatch.start("耗时");
    render(&mut verifying, light, "09-verifying-light");

    let mut update = AppState::new();
    update.settings.auto_check_update = false;
    update.update = UpdatePhase::Available {
        version: "v0.2.0".into(),
        url: "https://github.com/tansen87/pbix2csv/releases/tag/v0.2.0".into(),
        notes: "新增 Parquet 导出\n修复隐藏列过滤\n优化大文件导出内存\n改进设置页交互\n…".into(),
        installer: Some("https://example.com/pbix2csv-setup.exe".into()),
        sha256: Some("https://example.com/pbix2csv-setup.exe.sha256".into()),
    };
    update.update_checked_at = Some(Instant::now() - Duration::from_secs(40));
    update.settings_open = false;
    render(&mut update, light, "10-update-idle-light");

    // 点开检查更新弹层, 再塞入一个可用版本看卡片排版.
    let mut pop = AppState::new();
    pop.settings.auto_check_update = false;
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(light);
    ctx.frame(&mut target, &mut pop);
    ctx.frame(&mut target, &mut pop);
    // 左卡片标题栏第二个图标按钮: 设置 / 检查更新 / 主题.
    let point = (56.0, 28.0);
    click_at(&mut ctx, &mut target, &mut pop, point);
    pop.update = UpdatePhase::Available {
        version: "v0.2.0".into(),
        url: "https://github.com/tansen87/pbix2csv/releases/tag/v0.2.0".into(),
        notes: "新增 Parquet 导出\n修复隐藏列过滤\n优化大文件导出内存\n改进设置页交互\n…".into(),
        installer: Some("https://example.com/pbix2csv-setup.exe".into()),
        sha256: Some("https://example.com/pbix2csv-setup.exe.sha256".into()),
    };
    pop.update_checked_at = Some(Instant::now() - Duration::from_secs(40));
    ctx.frame(&mut target, &mut pop);
    ctx.frame(&mut target, &mut pop);
    save_snapshot(&target, "11-update-open-light");

    // 设置弹窗: 点卡片外遮罩应关闭.
    let mut scrim = AppState::new();
    scrim.settings.auto_check_update = false;
    load_sample(&mut scrim);
    scrim.settings_open = true;
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(light);
    ctx.frame(&mut target, &mut scrim);
    ctx.frame(&mut target, &mut scrim);
    assert!(scrim.settings_open);
    click_at(&mut ctx, &mut target, &mut scrim, (24.0, 360.0));
    assert!(!scrim.settings_open, "点击遮罩后设置弹窗应关闭");

    // 设置导航跳转到「关于」分组.
    let mut about = AppState::new();
    about.settings.auto_check_update = false;
    load_sample(&mut about);
    about.settings_open = true;
    about.settings_nav = SettingsNav::About;
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(light);
    ctx.frame(&mut target, &mut about);
    ctx.frame(&mut target, &mut about);
    ctx.frame(&mut target, &mut about);
    save_snapshot(&target, "14-settings-about-light");

    // 设置搜索过滤.
    let mut search = AppState::new();
    search.settings.auto_check_update = false;
    load_sample(&mut search);
    search.settings_open = true;
    search.settings_search = "行数".into();
    render(&mut search, light, "15-settings-search-light");
}

#[test]
#[ignore]
fn preview_tab_shows_rows() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
        .join("small.pbix");

    let mut state = AppState::new();
    state.settings.auto_check_update = false;
    state.settings.auto_open_folder = false;
    state.load_files(vec![src]);

    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(warm_light());
    for _ in 0..600 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(state.stage, Stage::Ready, "读取失败: {:?}", state.error);

    state.select_table(0, 0);
    state.set_right_tab(RightTab::Preview);
    for _ in 0..600 {
        ctx.frame(&mut target, &mut state);
        if !state.preview_loading
            && (state.preview_row_count() > 0 || state.preview_error.is_some())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        state.preview_error.is_none(),
        "预览失败: {:?}",
        state.preview_error
    );
    assert!(state.preview_row_count() > 0, "预览应有数据行");
    println!(
        "preview rows={} cols={:?} total={}",
        state.preview_row_count(),
        state.preview_columns,
        state.preview_total
    );
    ctx.frame(&mut target, &mut state);
    ctx.frame(&mut target, &mut state);
    save_snapshot(&target, "17-preview-light");

    // 切到列再切回预览: 命中前端缓存, 不应重新进入读取中.
    state.set_right_tab(RightTab::Columns);
    ctx.frame(&mut target, &mut state);
    state.set_right_tab(RightTab::Preview);
    ctx.frame(&mut target, &mut state);
    assert!(!state.preview_loading, "切回预览应直接命中缓存");
    assert!(state.preview_row_count() > 0, "缓存命中后应保留数据");

    // 改掉一列再改回来: 回来时命中缓存, 不再进入读取中.
    state.toggle_column(0, 0, false);
    for _ in 0..600 {
        ctx.frame(&mut target, &mut state);
        if !state.preview_loading && state.preview_row_count() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(state.preview_row_count() > 0, "改列后的预览应有数据");
    state.toggle_column(0, 0, true);
    ctx.frame(&mut target, &mut state);
    assert!(!state.preview_loading, "改回原列应命中预览缓存");
    assert_eq!(state.preview_row_count(), 100);

    // 拖动横向滚动条后, 表头应与数据列保持对齐.
    ctx.input.pointer = Some((400.0, 671.0));
    ctx.frame(&mut target, &mut state);
    ctx.frame(&mut target, &mut state);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut state);
    ctx.input.pointer = Some((540.0, 671.0));
    ctx.frame(&mut target, &mut state);
    ctx.input.pressed = false;
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut state);
    ctx.input.released = false;
    ctx.frame(&mut target, &mut state);
    ctx.frame(&mut target, &mut state);
    save_snapshot(&target, "19-preview-scrolled-light");

    let mut dark = Context::new(warm_dark());
    dark.frame(&mut target, &mut state);
    dark.frame(&mut target, &mut state);
    save_snapshot(&target, "18-preview-dark");
}

#[test]
#[ignore]
fn gui_export_small_pbix() {
    use cpui::accesskit::Role;

    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
        .join("small.pbix");
    let dir = std::env::temp_dir().join("pbix2csv-cpui-e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dst = dir.join("small.pbix");
    std::fs::copy(&src, &dst).expect("复制 small.pbix 失败");

    let mut state = AppState::new();
    state.settings.auto_check_update = false;
    state.settings.auto_open_folder = false;
    state.settings.verify_after_export = true;
    state.settings.export_format = "csv".into();
    state.settings.row_limit.clear();
    state.settings.prefix = "p2c_".into();
    state.settings.delimiter = ",".into();
    state.load_files(vec![dst.clone()]);

    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(warm_light());
    for _ in 0..600 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        state.stage,
        Stage::Ready,
        "读取 small.pbix 后应进入 Ready, error={:?}",
        state.error
    );
    assert!(!state.files.is_empty(), "应至少读到一个文件");
    println!(
        "loaded file with {} tables",
        state.files[0].tables.len()
    );
    state.select_table(0, 0);
    ctx.frame(&mut target, &mut state);

    let button = ctx.accessibility().nodes.iter().find_map(|(_, node)| {
        if node.role() == Role::Button
            && node
                .label()
                .as_deref()
                .is_some_and(|l| l.starts_with("导出"))
        {
            node.bounds()
                .map(|b| (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
        } else {
            None
        }
    });
    let point = button.expect("找不到导出按钮");
    click_at(&mut ctx, &mut target, &mut state, point);

    for _ in 0..1200 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Done || (state.stage == Stage::Ready && state.error.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        state.stage,
        Stage::Done,
        "导出应完成, error={:?}, notice={:?}",
        state.error,
        state.notice
    );
    assert!(state.error.is_none(), "导出出错: {:?}", state.error);

    let exported: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "csv"))
        .collect();
    assert!(!exported.is_empty(), "应在 pbix 同目录生成 CSV");
    let size = std::fs::metadata(&exported[0]).unwrap().len();
    assert!(size > 0, "导出的 CSV 不应为空");
    println!("exported {} ({} bytes)", exported[0].display(), size);
}

#[test]
#[ignore]
fn click_recent_loads_without_toggling() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
        .join("small.pbix");
    let dir = std::env::temp_dir().join("pbix2csv-cpui-recent");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dst = dir.join("recent.pbix");
    std::fs::copy(&src, &dst).expect("复制 small.pbix 失败");

    let mut state = AppState::new();
    state.settings.auto_check_update = false;
    state.settings.recent_files = vec![dst.to_string_lossy().to_string()];
    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(warm_light());
    ctx.frame(&mut target, &mut state);
    ctx.frame(&mut target, &mut state);
    save_snapshot(&target, "12-empty-recent-light");

    // 最近列表只有一行时在内容区中下部, 取行中心(见 12-empty-recent-light.png).
    let point = (500.0, 466.0);
    println!("recent row point = {point:?}");
    click_at(&mut ctx, &mut target, &mut state, point);
    for _ in 0..600 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(state.stage, Stage::Ready, "点击最近文件应加载成功");
    assert_eq!(state.files.len(), 1);
    let all_checked = state.files[0].choice.iter().all(|flags| flags.iter().all(|on| *on));
    let table_total = state.files[0].tables[0].columns.len();
    let visible_total = state.visible_columns(0).len();
    let picked = state.selected_column_count();
    println!(
        "all_checked={all_checked} picked={picked} visible={visible_total} table={table_total}"
    );
    assert!(all_checked, "点击最近文件不应顺手取消任何列");
    assert_eq!(picked, visible_total, "刚加载时所有可见列都应勾选");
}

#[test]
#[ignore]
fn gui_export_multi_file_queue() {
    use cpui::accesskit::Role;

    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("testdata")
        .join("small.pbix");
    let dir = std::env::temp_dir().join("pbix2csv-cpui-multi");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("alpha.pbix");
    let b = dir.join("beta.pbix");
    std::fs::copy(&src, &a).unwrap();
    std::fs::copy(&src, &b).unwrap();

    let mut state = AppState::new();
    state.settings.auto_check_update = false;
    state.settings.auto_open_folder = false;
    state.settings.verify_after_export = true;
    state.settings.export_format = "csv".into();
    state.settings.row_limit.clear();
    state.settings.prefix = "p2c_".into();
    state.load_files(vec![a, b]);

    let mut target = Offscreen::new(1040.0, 720.0, 1.0).unwrap();
    let mut ctx = Context::new(warm_light());
    for _ in 0..800 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(state.stage, Stage::Ready, "多文件读取失败: {:?}", state.error);
    assert_eq!(state.files.len(), 2, "应加载两个文件");
    assert!(state.batch_mode, "多文件应在批量模式");
    assert!(
        state.notice.as_deref().is_some_and(|n| n.starts_with("已加载 2 个文件")),
        "应显示已加载通知, 实际 {:?}",
        state.notice
    );
    ctx.frame(&mut target, &mut state);
    save_snapshot(&target, "13-multi-loaded-light");

    let button = ctx.accessibility().nodes.iter().find_map(|(_, node)| {
        if node.role() == Role::Button
            && node.label().as_deref() == Some("导出 2 张表")
        {
            node.bounds()
                .map(|b| (((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
        } else {
            None
        }
    });
    let point = button.expect("找不到「导出 2 张表」按钮");
    click_at(&mut ctx, &mut target, &mut state, point);

    for _ in 0..1500 {
        ctx.frame(&mut target, &mut state);
        if state.stage == Stage::Done || (state.stage == Stage::Ready && state.error.is_some()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        state.stage,
        Stage::Done,
        "多文件导出应完成, error={:?}",
        state.error
    );
    assert!(state.error.is_none(), "多文件导出出错: {:?}", state.error);
    assert_eq!(state.batch_tables, 2, "应导出两张表");

    let csvs: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".csv"))
        .collect();
    println!("exported: {csvs:?}");
    assert!(csvs.iter().any(|n| n.contains("alpha")), "缺少 alpha 的输出: {csvs:?}");
    assert!(csvs.iter().any(|n| n.contains("beta")), "缺少 beta 的输出: {csvs:?}");
}