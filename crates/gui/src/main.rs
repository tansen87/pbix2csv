//! pbix2csv 桌面端(S9 才动工).
//!
//! 开工前先读 `docs/DESIGN.md` 第 10 节: 
//! - `gpui_kit::init(cx)` 必须先于开窗；
//! - 解码/写盘全部放 `cx.background_executor()`, 主线程只消费事件；
//! - 进度事件按 100ms 或 5 万行节流, 否则渲染线程会被打满.

fn main() {
    eprintln!("GUI 尚未实现(计划在 S9).可先用 `pbix2csv probe` / `pbix2csv list`.");
}