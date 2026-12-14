//! pbix2csv 桌面端。
//!
//! `gpui_kit::init` 必须先于开窗; 窗口由 `open_window` 包一层 `Root`,
//! 这样对话框、通知、tooltip 才有地方挂。

mod app;
mod worker;

use app::PbixApp;
use gpui_kit::*;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: point(px(220.), px(140.)),
                    size: size(px(1000.), px(680.)),
                })),
                window_min_size: Some(size(px(760.), px(460.))),
                // 系统标题栏: 最小化 / 最大化 / 关闭都交给 Windows 自己画
                window_decorations: Some(WindowDecorations::Server),
                titlebar: Some(TitlebarOptions {
                    title: Some("pbix2csv".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| PbixApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}