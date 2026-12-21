//! 去掉无边框窗口的系统描边(浅色下是一圈 1px 蓝线 / Win10 淡蓝粗边)并接管拖边缩放.
//!
//! 处理方式移植自 `omniadata_gui/ui/src/main.rs` 的 `win_frame`: 
//! - 不额外引入 `windows` crate: HWND 来自 CPUI 重导出的
//!   `cpui::raw_window_handle::HasWindowHandle`(`ui.window_handle()`), 
//!   Win32 调用用少量 `extern "system"` 声明(user32 / dwmapi / comctl32).
//! - Win11: `DWMWA_BORDER_COLOR = DWMWA_COLOR_NONE`, 只改描边颜色, 保留投影: 
//! - Win10: 不支持该属性(调用失败).不能回退 `DWMWA_NCRENDERING_POLICY=DWMNCRP_DISABLED`: 
//!   CPUI 的窗口样式带 `WS_CAPTION`, 关掉 DWM 非客户区渲染后经典主题会在底部/左右画出
//!   8px 淡蓝渐变: 这里改为清掉 CPUI 保留的 `WS_THICKFRAME`(系统 8px 缩放框连同描边一起
//!   消失), 并监控前 2 秒防 winit 初始化补回.
//! - 系统缩放框移除后, 拖边缩放由 `SetWindowSubclass` 接管: `WM_NCHITTEST` 四边 6px 返回
//!   HTLEFT/HTRIGHT/HTTOP/HTBOTTOM 及角: `WM_SETCURSOR` 换成对应缩放光标: 按下捕获鼠标后
//!   `WM_MOUSEMOVE` 用 `SetWindowPos` 按初始矩形改四边(最小 880×560).

#[cfg(windows)]
mod imp {
  use std::ffi::c_void;
  use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
  use std::sync::Mutex;
  use std::time::Duration;

  use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};

  #[link(name = "user32")]
  unsafe extern "system" {
    fn GetWindowLongW(hwnd: *mut c_void, index: i32) -> i32;
    fn SetWindowLongW(hwnd: *mut c_void, index: i32, value: i32) -> i32;
    fn SetWindowPos(
      hwnd: *mut c_void,
      after: *mut c_void,
      x: i32,
      y: i32,
      width: i32,
      height: i32,
      flags: u32,
    ) -> i32;
    fn GetWindowRect(hwnd: *mut c_void, rect: *mut Rect) -> i32;
    fn IsZoomed(hwnd: *mut c_void) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn SetCapture(hwnd: *mut c_void) -> *mut c_void;
    fn ReleaseCapture() -> i32;
    fn LoadCursorW(instance: *mut c_void, name: *const u16) -> *mut c_void;
    fn SetCursor(cursor: *mut c_void) -> *mut c_void;
    fn ScreenToClient(hwnd: *mut c_void, point: *mut Point) -> i32;
    fn PostMessageW(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> i32;
    fn GetKeyState(virtual_key: i32) -> i16;
  }
  #[link(name = "dwmapi")]
  unsafe extern "system" {
    fn DwmSetWindowAttribute(
      hwnd: *mut c_void,
      attribute: u32,
      value: *const c_void,
      size: u32,
    ) -> i32;
  }
  #[link(name = "comctl32")]
  unsafe extern "system" {
    fn SetWindowSubclass(
      hwnd: *mut c_void,
      proc: Option<extern "system" fn(*mut c_void, u32, usize, isize, usize, usize) -> isize>,
      id: usize,
      data: usize,
    ) -> i32;
    fn DefSubclassProc(hwnd: *mut c_void, msg: u32, wp: usize, lp: isize) -> isize;
  }

  #[repr(C)]
  #[derive(Clone, Copy)]
  struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
  }

  #[repr(C)]
  struct Point {
    x: i32,
    y: i32,
  }

  #[derive(Clone, Copy)]
  struct ResizeState {
    hit: i32,
    start_x: i32,
    start_y: i32,
    rect: Rect,
  }

  const GWL_STYLE: i32 = -16;
  const WS_THICKFRAME: i32 = 0x0004_0000;
  const SWP_FRAMECHANGED: u32 = 0x0020;
  const SWP_NOMOVE: u32 = 0x0002;
  const SWP_NOSIZE: u32 = 0x0001;
  const SWP_NOZORDER: u32 = 0x0004;
  const SWP_NOACTIVATE: u32 = 0x0010;
  const DWMWA_BORDER_COLOR: u32 = 34;
  const DWMWA_COLOR_NONE: u32 = 0xFFFF_FFFE;
  const WM_SETCURSOR: u32 = 0x0020;
  const WM_SIZE: u32 = 0x0005;
  const WM_NCHITTEST: u32 = 0x0084;
  const WM_NCLBUTTONDOWN: u32 = 0x00A1;
  const WM_MOUSEMOVE: u32 = 0x0200;
  const WM_LBUTTONUP: u32 = 0x0202;
  const WM_CAPTURECHANGED: u32 = 0x0215;
  const IDC_SIZEWE: usize = 32644;
  const IDC_SIZENS: usize = 32645;
  const IDC_SIZENWSE: usize = 32642;
  const IDC_SIZENESW: usize = 32643;
  const HTCAPTION: i32 = 2;
  const VK_LBUTTON: i32 = 1;
  const RESIZE_EDGE: i32 = 6;
  /// 与 `Options::min_size(880, 560)` 对应(物理像素, 100% 缩放下一致).
  const MIN_WIDTH: i32 = 880;
  const MIN_HEIGHT: i32 = 560;
  const SUBCLASS_ID: usize = 0x6D32_6373;

  static DWM_DONE: AtomicBool = AtomicBool::new(false);
  static SUBCLASS_INSTALLED: AtomicBool = AtomicBool::new(false);
  static FRAMES: AtomicU32 = AtomicU32::new(0);
  static RESIZE_STATE: Mutex<Option<ResizeState>> = Mutex::new(None);
  /// 上一次 WM_SIZE 时窗口是否处于最大化(用于发现「从最大化还原」的瞬间).
  static WAS_ZOOMED: AtomicBool = AtomicBool::new(false);

  extern "system" fn resize_hit_test(
    hwnd: *mut c_void,
    msg: u32,
    wp: usize,
    lp: isize,
    _id: usize,
    _data: usize,
  ) -> isize {
    if msg == WM_SIZE {
      let zoomed = unsafe { IsZoomed(hwnd) } != 0;
      let was_zoomed = WAS_ZOOMED.swap(zoomed, Ordering::SeqCst);
      let left_down = unsafe { GetKeyState(VK_LBUTTON) } < 0;
      if !zoomed && was_zoomed && !left_down {
        // 从最大化还原(双击顶栏 / 还原按钮)后, winit 可能按缓存的 last_position 去重
        // WM_MOUSEMOVE, 导致后续拖顶栏失效: 按光标真实位置补发一次 WM_MOUSEMOVE.
        let mut point = Point { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } != 0 {
          unsafe {
            ScreenToClient(hwnd, &mut point);
          }
          let packed = ((point.y as isize & 0xFFFF) << 16) | (point.x as isize & 0xFFFF);
          unsafe {
            PostMessageW(hwnd, WM_MOUSEMOVE, 0, packed);
          }
        }
      }
    }
    if msg == WM_NCLBUTTONDOWN {
      let hit = wp as i32;
      if hit == HTCAPTION {
        // 最大化时保留 WS_THICKFRAME(见 ensure), 系统自己处理「拖顶栏还原并跟随鼠标」: 
        // 只把 winit drag_window 传的假 lParam 换成当前光标的真实屏幕坐标, 避免拖动起点偏移.
        let mut point = Point { x: 0, y: 0 };
        let fixed_lp = if unsafe { GetCursorPos(&mut point) } != 0 {
          ((point.y as isize & 0xFFFF) << 16) | (point.x as isize & 0xFFFF)
        } else {
          lp
        };
        return unsafe { DefSubclassProc(hwnd, msg, wp, fixed_lp) };
      }
      // 10..=17 是 HTLEFT..HTBOTTOMRIGHT: 9(HTMAXBUTTON)是 CPUI 给最大化按钮的命中码, 
      // 不能当缩放处理.
      if matches!(hit, 10..=17) && unsafe { IsZoomed(hwnd) } == 0 {
        let mut point = Point { x: 0, y: 0 };
        let mut rect = Rect {
          left: 0,
          top: 0,
          right: 0,
          bottom: 0,
        };
        if unsafe { GetCursorPos(&mut point) } != 0
          && unsafe { GetWindowRect(hwnd, &mut rect) } != 0
        {
          if let Ok(mut state) = RESIZE_STATE.lock() {
            *state = Some(ResizeState {
              hit,
              start_x: point.x,
              start_y: point.y,
              rect,
            });
          }
          unsafe {
            SetCapture(hwnd);
          }
          return 0;
        }
      }
    }
    if msg == WM_MOUSEMOVE || msg == WM_LBUTTONUP {
      let mut point = Point { x: 0, y: 0 };
      if unsafe { GetCursorPos(&mut point) } != 0 {
        let mut moved = None;
        if let Ok(mut state) = RESIZE_STATE.lock() {
          if let Some(info) = *state {
            if msg == WM_MOUSEMOVE {
              let dx = point.x - info.start_x;
              let dy = point.y - info.start_y;
              let mut rect = info.rect;
              let left_edge = matches!(info.hit, 10 | 13 | 16);
              let right_edge = matches!(info.hit, 11 | 14 | 17);
              let top_edge = matches!(info.hit, 12 | 13 | 14);
              let bottom_edge = matches!(info.hit, 15 | 16 | 17);
              if left_edge {
                rect.left = (rect.left + dx).min(rect.right - MIN_WIDTH);
              }
              if right_edge {
                rect.right = (rect.right + dx).max(rect.left + MIN_WIDTH);
              }
              if top_edge {
                rect.top = (rect.top + dy).min(rect.bottom - MIN_HEIGHT);
              }
              if bottom_edge {
                rect.bottom = (rect.bottom + dy).max(rect.top + MIN_HEIGHT);
              }
              moved = Some(rect);
            } else {
              *state = None;
            }
          }
        }
        if let Some(rect) = moved {
          unsafe {
            SetWindowPos(
              hwnd,
              std::ptr::null_mut(),
              rect.left,
              rect.top,
              rect.right - rect.left,
              rect.bottom - rect.top,
              SWP_NOZORDER | SWP_NOACTIVATE,
            );
          }
        }
        if msg == WM_LBUTTONUP {
          let mut released = false;
          if let Ok(mut state) = RESIZE_STATE.lock() {
            if state.is_some() {
              *state = None;
              released = true;
            }
          }
          if released {
            unsafe {
              ReleaseCapture();
            }
            return 0;
          }
        }
        if moved.is_some() {
          return 0;
        }
      }
    }
    if msg == WM_CAPTURECHANGED {
      if let Ok(mut state) = RESIZE_STATE.lock() {
        *state = None;
      }
    }
    if msg == WM_NCHITTEST && unsafe { IsZoomed(hwnd) } == 0 {
      let x = (lp & 0xFFFF) as i16 as i32;
      let y = ((lp >> 16) & 0xFFFF) as i16 as i32;
      let mut rect = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
      };
      if unsafe { GetWindowRect(hwnd, &mut rect) } != 0
        && x >= rect.left
        && x < rect.right
        && y >= rect.top
        && y < rect.bottom
      {
        let left = x < rect.left + RESIZE_EDGE;
        let right = x >= rect.right - RESIZE_EDGE;
        let top = y < rect.top + RESIZE_EDGE;
        let bottom = y >= rect.bottom - RESIZE_EDGE;
        if left || right || top || bottom {
          return match (left, right, top, bottom) {
            (true, _, true, _) => 13,
            (_, true, true, _) => 14,
            (true, _, _, true) => 16,
            (_, true, _, true) => 17,
            (true, _, _, _) => 10,
            (_, true, _, _) => 11,
            (_, _, true, _) => 12,
            _ => 15,
          };
        }
      }
    }
    if msg == WM_SETCURSOR {
      // winit 会把光标设回箭头: 命中边缘时改成对应的缩放光标
      let hit = (lp & 0xFFFF) as usize;
      let cursor_id = match hit {
        10 | 11 => Some(IDC_SIZEWE),
        12 | 15 => Some(IDC_SIZENS),
        13 | 17 => Some(IDC_SIZENWSE),
        14 | 16 => Some(IDC_SIZENESW),
        _ => None,
      };
      if let Some(id) = cursor_id {
        unsafe {
          let cursor = LoadCursorW(std::ptr::null_mut(), id as *const u16);
          if !cursor.is_null() {
            SetCursor(cursor);
            return 1;
          }
        }
      }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
  }

  /// 每帧在 UI 线程调用(拿到 HWND 后: 去描边 / 清 WS_THICKFRAME / 安装缩放子类).
  pub(super) fn ensure(ui: &mut cpui::Ui<'_>) {
    let Ok(handle) = ui.window_handle() else {
      return;
    };
    let raw = handle.as_raw();
    let RawWindowHandle::Win32(win32) = raw else {
      return;
    };
    let hwnd = win32.hwnd.get() as *mut c_void;
    unsafe {
      if !DWM_DONE.swap(true, Ordering::Relaxed) {
        let color = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
          hwnd,
          DWMWA_BORDER_COLOR,
          &color as *const u32 as *const c_void,
          std::mem::size_of::<u32>() as u32,
        );
      }
      // 最大化时保留 WS_THICKFRAME: 系统才认得原生「拖顶栏还原」的手感(最大化帧在屏幕外, 
      // 看不到描边): 还原后(!IsZoomed)或普通拖拽时再清掉: 鼠标按着的时候不动样式, 
      // 免得打断系统拖动循环.
      let zoomed = IsZoomed(hwnd) != 0;
      let left_down = GetKeyState(VK_LBUTTON) < 0;
      let style = GetWindowLongW(hwnd, GWL_STYLE);
      if !zoomed && !left_down && style & WS_THICKFRAME != 0 {
        SetWindowLongW(hwnd, GWL_STYLE, style & !WS_THICKFRAME);
        SetWindowPos(
          hwnd,
          std::ptr::null_mut(),
          0,
          0,
          0,
          0,
          SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
      }
      if !SUBCLASS_INSTALLED.load(Ordering::Relaxed) {
        if SetWindowSubclass(hwnd, Some(resize_hit_test), SUBCLASS_ID, 0) != 0 {
          SUBCLASS_INSTALLED.store(true, Ordering::Relaxed);
        }
      }
    }
    // 前 40 帧持续要重绘: winit 初始化可能把 WS_THICKFRAME 补回来, 盯一会儿.
    if FRAMES.fetch_add(1, Ordering::Relaxed) < 40 {
      ui.request_repaint_after(Duration::from_millis(50));
    }
  }
}

#[cfg(windows)]
pub fn ensure(ui: &mut cpui::Ui<'_>) {
  imp::ensure(ui);
}

#[cfg(not(windows))]
pub fn ensure(_ui: &mut cpui::Ui<'_>) {}