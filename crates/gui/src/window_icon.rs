//! 窗口图标.
//!
//! gpui 的 `WindowOptions.icon` 在 Windows 后端没有落地(源码里根本没有 `WM_SETICON`),
//! 所以这里自己把 PNG 解成 `HICON` 再挂到窗口上, 任务栏和 Alt+Tab 才会显示.
//!
//! 不走 exe 资源(那个要 `rc.exe`, 这台机器没装 Windows SDK, 编不出来),
//! 纯运行时做: 解码 → 32 位 DIB(BGRA, 自下而上) + 全零 AND 掩码 → `CreateIconIndirect`.

#[cfg(windows)]
pub fn apply(window: &gpui_kit::Window, png: &[u8]) {
    use raw_window_handle::HasWindowHandle;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, ICON_BIG, ICON_SMALL, ICONINFO, SendMessageW, WM_SETICON,
    };

    let Some(image) = image::load_from_memory(png).ok().map(|i| i.to_rgba8()) else {
        return;
    };
    let (w, h) = image.dimensions();

    // 颜色位图: BGRA, 行序自下而上; Windows 图标用的是直通 alpha
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let px = image.get_pixel(x, y).0;
            let at = (((h - 1 - y) * w + x) * 4) as usize;
            bgra[at] = px[2];
            bgra[at + 1] = px[1];
            bgra[at + 2] = px[0];
            bgra[at + 3] = px[3];
        }
    }

    // 掩码位图: 每位一个像素, 每行补齐到 WORD, 全 0 表示"保留颜色位图"
    let mask_stride = (w.div_ceil(16) * 2) as usize;
    let mask = vec![0u8; mask_stride * h as usize];

    // SAFETY: 两个缓冲区都活到 CreateBitmap 返回; 句柄用完即删(图标句柄交给窗口).
    let (color, and_mask, icon) = unsafe {
        let color = CreateBitmap(
            w as i32,
            h as i32,
            1,
            32,
            Some(bgra.as_ptr() as *const core::ffi::c_void),
        );
        let and_mask = CreateBitmap(
            w as i32,
            h as i32,
            1,
            1,
            Some(mask.as_ptr() as *const core::ffi::c_void),
        );
        if color.is_invalid() || and_mask.is_invalid() {
            let _ = DeleteObject(color.into());
            let _ = DeleteObject(and_mask.into());
            return;
        }
        let info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: and_mask,
            hbmColor: color,
        };
        let icon = match CreateIconIndirect(&info) {
            Ok(icon) => icon,
            Err(_) => {
                let _ = DeleteObject(color.into());
                let _ = DeleteObject(and_mask.into());
                return;
            }
        };
        (color, and_mask, icon)
    };

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let raw_window_handle::RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(win32.hwnd.get() as *mut core::ffi::c_void);

    // SAFETY: hwnd 来自 gpui 的平台窗口; icon 是刚建出来的合法句柄,
    // 交给窗口后由系统持有, 我们不再自己 Destroy.
    unsafe {
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icon.0 as isize)),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            Some(WPARAM(ICON_SMALL as usize)),
            Some(LPARAM(icon.0 as isize)),
        );
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(and_mask.into());
    }
}

#[cfg(not(windows))]
pub fn apply(window: &gpui_kit::Window, png: &[u8]) {
    let _ = (window, png);
}
