//! pbix2csv 桌面端.
//!
//! `gpui_kit::init` 必须先于开窗; 窗口由 `open_window` 包一层 `Root`,
//! 这样对话框、通知、tooltip 才有地方挂.
//!
//! 标题栏是自绘的(`appears_transparent = true` 让 Windows 不再画非客户区),
//! 所以最小化/最大化/关闭由 `app.rs` 里的三个 `WindowControlArea` 负责.

// 发布版不挂控制台: 双击 exe 不该先弹一个黑框. debug 保持 console,
// 本地跑的时候还能看见 panic / 日志.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod palette;
mod paths;
mod window_fix;
mod window_icon;
mod worker;

use app::PbixApp;
use gpui_kit::*;

/// 图标在编译期就嵌进来, 运行时不依赖外部文件.
const ICON_PNG: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/p2c_icon.png"));

/// 交给 gpui 的那份(目前只有 Linux/macOS 后端会读它).
fn load_icon() -> Option<std::sync::Arc<image::RgbaImage>> {
    image::load_from_memory(ICON_PNG)
        .ok()
        .map(|img| std::sync::Arc::new(img.to_rgba8()))
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            // 动画一律开, 不看系统的"动画效果"开关.
            // gpui-base 在 init 时会读 SPI_GETCLIENTAREAANIMATION, 关了就静音所有过渡:
            // 建流时的进度条会静止成一段, 看起来像卡死.宁可动, 也不要让人以为没反应.
            gpui_kit::base::set_reduce_motion_preference(
                gpui_kit::base::ReduceMotionPreference::Allow,
                cx,
            );
            // 主题按上次的记忆铺; 必须在开窗之前, 否则第一帧会闪一下默认色
            let dark = app::initial_dark();
            palette::apply(cx, dark);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(220.), px(140.)),
                    size: size(px(1000.), px(680.)),
                })),
                window_min_size: Some(size(px(880.), px(560.))),
                icon: load_icon(),
                titlebar: Some(TitlebarOptions {
                    title: Some("pbix2csv".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                // 赶在第一帧之前把 DWM 描的强调色细线去掉
                window_fix::remove_os_border(window);
                // gpui 的 Windows 后端不处理 WindowOptions.icon, 自己挂一次
                window_icon::apply(window, ICON_PNG);
                cx.new(|cx| PbixApp::new(window, cx))
            })
            .detach_and_log_err(cx);

            // 开窗时 gpui-kit 会按系统外观重新加载一次注册主题, 把上面那层色冲掉;
            // 所以窗建好之后要再铺一遍, 否则选了暗色也还是亮色
            palette::apply(cx, dark);
        });
}