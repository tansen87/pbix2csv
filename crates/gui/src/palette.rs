//! 暖色主题(亮 / 暗两套).
//!
//! 参考 winc / Peek 那种编辑器外壳: 画布是米色, 两块内容各自是一张浅一点的卡片,
//! 卡片之间留 8px 空隙, 不画分隔竖线.整体只动全局语义色, 这样按钮、输入框、
//! 进度条、滚动条都跟着变, 不用在每个控件上再写一遍颜色.
//!
//! 暗色是同一套"纸"的夜景: 底色换成暖石墨, 主色抬亮一档才压得住,
//! 语义关系(米色壳 / 亮面板 / 一档选中 / 砖红错误)保持一致.

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

/// 在 `gpui_kit::init` 之后、开窗之前调一次; 切主题时再调一次.
///
/// 必须先 `change` 再 `update`: `change` 会加载该模式的注册主题, **覆盖掉**我们铺的色,
/// 写在同一个 `update` 里等于白写(Peek 那边踩过同一条).
pub fn apply(cx: &mut App, dark: bool) {
    Theme::change(
        if dark { ThemeMode::Dark } else { ThemeMode::Light },
        None,
        cx,
    );

    Theme::update(cx, |theme| {
        if dark {
            // 画布 / 卡片 / 悬停 / 描边, 一条暖石墨的阶
            theme.background = rgb(0x1b1916).into();
            theme.secondary = rgb(0x232019).into();
            theme.popover = rgb(0x26231d).into();
            theme.muted = rgb(0x2e2a22).into();
            theme.border = rgb(0x3a352b).into();

            // 文字三档
            theme.foreground = rgb(0xede6d9).into();
            theme.muted_foreground = rgb(0x9c9384).into();

            // 选中态用比悬停深一档的暖灰, 不用蓝色
            theme.selection = rgb(0x3b3527).into();

            // 主按钮: 墨青在暗底上要抬亮一档, 不然整块糊成一团
            theme.primary = rgb(0x35686f).into();
            theme.primary_hover = rgb(0x3f7c84).into();
            theme.primary_active = rgb(0x2a5359).into();
            theme.primary_foreground = rgb(0xf5f8f8).into();

            theme.scrollbar = rgb(0x1b1916).into();
            theme.scrollbar_thumb = rgb(0x4a4438).into();
            theme.scrollbar_thumb_hover = rgb(0x5c5546).into();

            // 红也压暗一档, 免得在夜景里跳出来
            theme.danger = rgb(0xd0553f).into();
            theme.danger_hover = rgb(0xdb6249).into();
            theme.danger_active = rgb(0xa8402e).into();
            theme.danger_foreground = rgb(0xfbf3f0).into();
        } else {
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

            // 主按钮: 墨青底 + 米白字(原来那套墨黑太压, 换成 A 墨青)
            theme.primary = rgb(0x2b5d63).into();
            theme.primary_hover = rgb(0x35707a).into();
            theme.primary_active = rgb(0x1f474c).into();
            theme.primary_foreground = rgb(0xfaf8f3).into();

            theme.scrollbar = rgb(0xefeae0).into();
            theme.scrollbar_thumb = rgb(0xd3cbba).into();
            theme.scrollbar_thumb_hover = rgb(0xb9af9b).into();

            // 红也用砖红, 别用系统那种艳红; 关闭按钮 hover 和错误文字共用它
            theme.danger = rgb(0xc4402f).into();
            theme.danger_hover = rgb(0xd04c39).into();
            theme.danger_active = rgb(0xa8362a).into();
            theme.danger_foreground = rgb(0xfaf8f3).into();
        }

        // 卡片用 10, 里面的按钮/输入框用 8
        theme.radius = px(8.);
        theme.radius_lg = px(10.);

        // `change` 之后 tokens 是"注册主题"算好的那套, 只改上面的字段带不动按钮:
        // `button_primary` 在注册主题里是显式值, 不回落到 `primary`. 这里手动对齐.
        let primary = theme.primary;
        let primary_hover = theme.primary_hover;
        let primary_active = theme.primary_active;
        let primary_fg = theme.primary_foreground;
        let danger = theme.danger;
        let danger_hover = theme.danger_hover;
        let danger_active = theme.danger_active;
        let danger_fg = theme.danger_foreground;

        // 面 / 字 / 描边这几档也顺手对齐一遍: tooltip 之类读的是 token 而不是字段
        let background = theme.background;
        let secondary = theme.secondary;
        let popover = theme.popover;
        let muted = theme.muted;
        let border = theme.border;
        let foreground = theme.foreground;
        let muted_foreground = theme.muted_foreground;
        let selection = theme.selection;

        theme.tokens.background = background.into();
        theme.tokens.secondary = secondary.into();
        theme.tokens.popover = popover.into();
        theme.tokens.muted = muted.into();
        theme.tokens.border = border.into();
        theme.tokens.foreground = foreground.into();
        theme.tokens.muted_foreground = muted_foreground.into();
        theme.tokens.selection = selection.into();
        // 开关: 未开轨用悬停那档暖灰, 滑块跟主按钮字色(米白 / 暗色抬亮)
        theme.tokens.switch = muted.into();
        theme.tokens.switch_thumb = primary_fg.into();

        theme.tokens.primary = primary.into();
        theme.tokens.primary_hover = primary_hover.into();
        theme.tokens.primary_active = primary_active.into();
        theme.tokens.button_primary = primary.into();
        theme.tokens.button_primary_hover = primary_hover.into();
        theme.tokens.button_primary_active = primary_active.into();
        theme.tokens.button_primary_foreground = primary_fg.into();
        // 进度条自己一个 token, 不跟着 primary 走
        theme.tokens.progress_bar = primary.into();
        theme.tokens.danger = danger.into();
        theme.tokens.button_danger = danger.into();
        theme.tokens.button_danger_hover = danger_hover.into();
        theme.tokens.button_danger_active = danger_active.into();
        theme.tokens.button_danger_foreground = danger_fg.into();
    });
}