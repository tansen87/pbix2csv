//! 暖色主题.
//!
//! 参考 winc / Peek 那种编辑器外壳: 画布是米色, 两块内容各自是一张浅一点的卡片,
//! 卡片之间留 8px 空隙, 不画分隔竖线.整体只动全局语义色, 这样按钮、输入框、
//! 进度条、滚动条都跟着变, 不用在每个控件上再写一遍颜色.

use gpui_kit::component::theme::Theme;
use gpui_kit::*;

/// 在 `gpui_kit::init` 之后、开窗之前调一次.
pub fn apply(cx: &mut App) {
    Theme::update(cx, |theme| {
        // 画布 / 卡片 / 悬停 / 描边, 一条暖灰的阶
        theme.background = rgb(0xefeae0).into();
        theme.secondary = rgb(0xfaf8f3).into();
        theme.popover = rgb(0xfbf9f4).into();
        theme.muted = rgb(0xede8dc).into();
        theme.border = rgb(0xe2dccf).into();

        // 文字三档
        theme.foreground = rgb(0x2d2a24).into();
        theme.muted_foreground = rgb(0x8a8274).into();

        // 选中态用比悬停深一档的暖灰, 不用蓝色
        theme.selection = rgb(0xe0d9c7).into();

        // 主按钮: 墨色底 + 米白字, 和整体同一套暖色
        theme.primary = rgb(0x2d2a24).into();
        theme.primary_hover = rgb(0x3d382f).into();
        theme.primary_active = rgb(0x1f1c17).into();
        theme.primary_foreground = rgb(0xfaf8f3).into();

        theme.scrollbar = rgb(0xefeae0).into();
        theme.scrollbar_thumb = rgb(0xd3cbba).into();
        theme.scrollbar_thumb_hover = rgb(0xb9af9b).into();

        // 红也用砖红, 别用系统那种艳红; 关闭按钮 hover 和错误文字共用它
        theme.danger = rgb(0xc4402f).into();
        theme.danger_hover = rgb(0xd04c39).into();
        theme.danger_active = rgb(0xa8362a).into();
        theme.danger_foreground = rgb(0xfaf8f3).into();

        // 卡片用 10, 里面的按钮/输入框用 8
        theme.radius = px(8.);
        theme.radius_lg = px(10.);
    });
}