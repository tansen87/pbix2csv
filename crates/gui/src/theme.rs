//! 暖色主题(亮 / 暗两套), 映射到 CPUI 的 Theme 语义色.
//!
//! 沿用原来的暖米色 + 墨青配色: 画布是米色, 两块内容各自是一张浅一点的卡片,
//! 卡片之间留 8px 空隙. 暗色是同一套"纸"的夜景: 底色换成暖石墨, 主色抬亮一档.

use cpui::{Color, Theme};

/// 暖色浅色主题.
pub fn warm_light() -> Theme {
    let accent = Color::hex(0x2b5d63);
    Theme {
        background: Color::hex(0xefeae0),
        foreground: Color::hex(0x2d2a24),
        surface: Color::hex(0xfaf8f3),
        muted: Color::hex(0xede8dc),
        muted_foreground: Color::hex(0x8a8274),
        border: Color::hex(0xe2dccf),
        border_strong: Color::hex(0xcdc5b5),
        accent,
        accent_hover: Color::hex(0x35707a),
        accent_active: Color::hex(0x1f474c),
        accent_foreground: Color::hex(0xfaf8f3),
        switch_thumb_off: Color::hex(0xfaf8f3),
        secondary: Color::hex(0xede8dc),
        secondary_foreground: Color::hex(0x2d2a24),
        danger: Color::hex(0xc4402f),
        danger_hover: Color::hex(0xd04c39),
        danger_active: Color::hex(0xa8362a),
        danger_foreground: Color::hex(0xfaf8f3),
        success: Color::hex(0x2e7d4f),
        success_foreground: Color::hex(0xffffff),
        warning: Color::hex(0xb45309),
        warning_foreground: Color::hex(0xffffff),
        ring: accent.alpha(0.30),
        shadow: Color::hex(0x1f1b16).alpha(0.10),
        scrim: Color::hex(0x000000).alpha(0.28),
        tooltip: Color::hex(0xece3d2),
        tooltip_foreground: Color::hex(0x1f1b16),
        selection: Color::hex(0xe0d9c7),
        radius: 8.0,
        radius_lg: 10.0,
        ..Theme::light()
    }
}

/// 暖色深色主题.
pub fn warm_dark() -> Theme {
    let accent = Color::hex(0x35686f);
    Theme {
        background: Color::hex(0x1b1916),
        foreground: Color::hex(0xede6d9),
        surface: Color::hex(0x26231d),
        muted: Color::hex(0x2e2a22),
        muted_foreground: Color::hex(0x9c9384),
        border: Color::hex(0x3a352b),
        border_strong: Color::hex(0x4a4438),
        accent,
        accent_hover: Color::hex(0x3f7c84),
        accent_active: Color::hex(0x2a5359),
        accent_foreground: Color::hex(0xf5f8f8),
        switch_thumb_off: Color::hex(0xede6d9),
        secondary: Color::hex(0x2e2a22),
        secondary_foreground: Color::hex(0xede6d9),
        danger: Color::hex(0xd0553f),
        danger_hover: Color::hex(0xdb6249),
        danger_active: Color::hex(0xa8402e),
        danger_foreground: Color::hex(0xfbf3f0),
        success: Color::hex(0x4f9c73),
        success_foreground: Color::hex(0x0b1f14),
        warning: Color::hex(0xd9a04f),
        warning_foreground: Color::hex(0x1d1405),
        ring: accent.alpha(0.40),
        shadow: Color::hex(0x000000).alpha(0.35),
        scrim: Color::hex(0x000000).alpha(0.55),
        tooltip: Color::hex(0x2c2824),
        tooltip_foreground: Color::hex(0xefe9de),
        selection: Color::hex(0x3b3527),
        radius: 8.0,
        radius_lg: 10.0,
        ..Theme::dark()
    }
}

/// 弹层底色: 比卡片亮一档(暗色下比卡片也略亮).
pub fn popover(t: &Theme) -> Color {
    if t.is_dark() {
        Color::hex(0x2a2620)
    } else {
        Color::hex(0xfbf9f4)
    }
}