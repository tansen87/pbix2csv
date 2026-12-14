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
                titlebar: Some(TitlebarOptions {
                    title: Some("pbix2csv".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| PbixApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}