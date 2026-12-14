//! pbix2csv 桌面端。
//!
//! `gpui_kit::init` 必须先于开窗; 窗口由 `open_window` 包一层 `Root`,
//! 这样对话框、通知、tooltip 才有地方挂.
//!
//! 标题栏是自绘的(`appears_transparent = true` 让 Windows 不再画非客户区),
//! 所以最小化/最大化/关闭由 `app.rs` 里的三个 `WindowControlArea` 负责.

mod app;
mod palette;
mod window_fix;
mod worker;

use app::PbixApp;
use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            palette::apply(cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(220.), px(140.)),
                    size: size(px(1000.), px(680.)),
                })),
                window_min_size: Some(size(px(760.), px(460.))),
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
                cx.new(|cx| PbixApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}