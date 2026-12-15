//! 系统给窗口描的那圈线, 自己去不掉.
//!
//! 开着「强调色用于标题栏和窗口边框」时, Windows 会给每个带原生边框的窗口
//! 描一圈 1px 强调色线.我们把系统标题栏关掉了、整个客户区自己填满, 于是那圈线
//! 就露在左、右、下三条边上, 浅色主题下是一条蓝线.
//!
//! Win11 可以按窗口改这个颜色: `DWMWA_BORDER_COLOR` 设成 `DWMWA_COLOR_NONE`,
//! 投影保留.Win10 没这个属性, 调用会失败, 退回关掉 DWM 的非客户区渲染
//! (`DWMWA_NCRENDERING_POLICY = DWMNCRP_DISABLED`)——那圈线正是非客户区画的.
//! 代价是 Win10 上没有系统投影; 缩放命中是 gpui 自己算的, 不依赖它.
//!
//! 实测(Win10 19045): 中间试过的 `DwmExtendFrameIntoClientArea(-1)` 玻璃化去不掉
//! 这圈线, 反而多一层投影, 所以不用.做法与 `Peek/docs/index.md`
//! §platform::window::remove_os_border 一致.

use gpui_kit::*;

/// 在窗口出现后调一次.
pub fn remove_os_border(window: &Window) {
    #[cfg(windows)]
    {
        use raw_window_handle::HasWindowHandle;

        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let raw_window_handle::RawWindowHandle::Win32(win32) = handle.as_raw() {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::Graphics::Dwm::{
                    DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
                    DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute,
                };

                let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);
                let color = DWMWA_COLOR_NONE;
                // SAFETY: hwnd 来自 gpui 自己的平台窗口, 在我们持有的 &Window 生命周期内有效;
                // color 活得比这次调用久.
                let border = unsafe {
                    DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_BORDER_COLOR,
                        &color as *const u32 as *const core::ffi::c_void,
                        std::mem::size_of::<u32>() as u32,
                    )
                };

                if border.is_err() {
                    // Win10: 这圈线随非客户区一起画, 关掉非客户区渲染就没有了
                    let policy = DWMNCRP_DISABLED.0;
                    // SAFETY: 同一个 hwnd; policy 活得比这次调用久.
                    unsafe {
                        let _ = DwmSetWindowAttribute(
                            hwnd,
                            DWMWA_NCRENDERING_POLICY,
                            &policy as *const i32 as *const core::ffi::c_void,
                            std::mem::size_of::<i32>() as u32,
                        );
                    }
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        let _ = window;
    }
}
