//! 原生主题共享的 Win32 弹出窗口创建、绘制守卫、DPI 定位循环与消息生命周期工具。
//!
//! 各主题仍保留显式的 `wnd_proc` 和 `dispatch` 消息分发块，使主题特有的输入与激活规则
//! 保持清晰；本模块只抽取无分支耦合的 Win32 样板。

use crate::d2d_bindings::*;
use std::cell::Cell;
use windows_strings::{PCWSTR, w};

/// 跨显示器移动导致同步 DPI 变化时的最大定位重算次数。
const MAX_POSITION_PASSES: usize = 3;

/// Win32 绘制周期的 RAII 守卫，确保每次 `BeginPaint` 都配对调用 `EndPaint`。
pub struct PaintGuard {
    /// 本次绘制所属窗口句柄。
    hwnd: HWND,
    /// `BeginPaint` 填充并由 `EndPaint` 消费的绘制上下文。
    ps: PAINTSTRUCT,
}

impl PaintGuard {
    /// 开始一次 `WM_PAINT` 绘制周期；析构时配对调用 `EndPaint`。
    ///
    /// # Safety
    ///
    /// 必须在处理 `hwnd` 的 `WM_PAINT` 消息的 UI 线程上调用。
    pub unsafe fn begin(hwnd: HWND) -> Self {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let _ = BeginPaint(hwnd, &mut ps);
        }
        Self { hwnd, ps }
    }
}

impl Drop for PaintGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = EndPaint(self.hwnd, &self.ps);
        }
    }
}

/// 同时设置窗口的小图标和大图标，使预览窗口的任务栏按钮显示 Weasel 图标。
///
/// 空图标不执行任何操作；`WM_SETICON` 的发送结果不作为错误返回。
///
/// # Safety
///
/// `hwnd` 必须是当前线程有效的窗口句柄。
pub unsafe fn apply_taskbar_icon(hwnd: HWND, icon: HICON) {
    if icon.0.is_null() {
        return;
    }
    unsafe {
        let _ = SendMessageW(
            hwnd,
            WM_SETICON as u32,
            WPARAM(ICON_SMALL as usize),
            LPARAM(icon.0 as isize),
        );
        let _ = SendMessageW(
            hwnd,
            WM_SETICON as u32,
            WPARAM(ICON_BIG as usize),
            LPARAM(icon.0 as isize),
        );
    }
}

/// 弹出窗口创建参数，供 [`create_popup_window`] 注册窗口类并创建 1×1 初始 HWND。
pub struct PopupWindowConfig {
    /// 窗口类名。
    pub class_name: PCWSTR,
    /// 窗口标题。
    pub title: PCWSTR,
    /// 窗口过程回调。
    pub wnd_proc: WNDPROC,
    /// 扩展窗口样式（`WS_EX_*`）。
    pub ex_style: u32,
    /// 窗口样式（`WS_*`）。
    pub style: u32,
    /// 可选的所有者窗口句柄。
    pub owner: Option<HWND>,
    /// 传给 `CreateWindowExW` 的 `lpParam`（在 `WM_NCCREATE` 中取出）。
    pub param: *const core::ffi::c_void,
    /// 是否加载内嵌的 `WEASEL_ICON` 作为窗口类图标。
    pub with_icon: bool,
    /// 创建完成后是否通过 `WM_SETICON` 显式设置任务栏图标。
    pub taskbar_icon: bool,
}

/// 按需注册窗口类并创建 1×1 弹出窗口，返回 `(hwnd, dpi)`。
///
/// `dpi` 保证至少为 1。窗口类或窗口创建失败时返回系统错误描述。
///
/// # Safety
///
/// 必须在拥有消息循环的 UI 线程上调用，且 `config.param` 在 `CreateWindowExW` 同步派发
/// `WM_NCCREATE` 期间必须有效。
pub unsafe fn create_popup_window(config: PopupWindowConfig) -> Result<(HWND, u32), String> {
    unsafe {
        let instance = GetModuleHandleW(None);
        if instance.0.is_null() {
            return Err(windows_core::Error::from_thread().to_string());
        }
        let icon = if config.with_icon {
            LoadIconW(Some(instance), w!("WEASEL_ICON"))
        } else {
            HICON::default()
        };
        let mut existing = WNDCLASSW::default();
        if !GetClassInfoW(Some(instance), config.class_name, &mut existing).as_bool() {
            let wc = WNDCLASSW {
                hInstance: instance,
                lpszClassName: config.class_name,
                lpfnWndProc: config.wnd_proc,
                hCursor: LoadCursorW(None, IDC_ARROW),
                hIcon: icon,
                ..Default::default()
            };
            if wc.hCursor.0.is_null() || RegisterClassW(&wc).0 == 0 {
                return Err(windows_core::Error::from_thread().to_string());
            }
        }
        let hwnd = CreateWindowExW(
            config.ex_style,
            config.class_name,
            config.title,
            config.style,
            0,
            0,
            1,
            1,
            config.owner,
            None,
            Some(instance),
            Some(config.param),
        );
        if hwnd.0.is_null() {
            return Err(windows_core::Error::from_thread().to_string());
        }
        let dpi = GetDpiForWindow(hwnd).max(1);
        if config.taskbar_icon {
            apply_taskbar_icon(hwnd, icon);
        }
        Ok((hwnd, dpi))
    }
}

/// 以重入守卫和最多三轮 DPI 收敛循环定位顶置非激活窗口。
///
/// `compute_bounds` 在每次 `SetWindowPos` 之前执行完毕，调用方在闭包内借用 `RefCell`
/// 后立即释放，确保同步派发窗口消息时不会产生重入借用冲突。
pub fn position_topmost(
    hwnd: HWND,
    dpi_cell: &Cell<u32>,
    positioning: &Cell<bool>,
    mut compute_bounds: impl FnMut(u32) -> Option<(i32, i32, i32, i32)>,
) -> windows_core::Result<()> {
    if positioning.replace(true) {
        return Ok(());
    }
    struct Reset<'a>(&'a Cell<bool>);
    impl Drop for Reset<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let _reset = Reset(positioning);
    for _ in 0..MAX_POSITION_PASSES {
        let dpi = dpi_cell.get();
        let Some((x, y, width, height)) = compute_bounds(dpi) else {
            return Ok(());
        };
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE as u32,
            )
            .ok()?;
        }
        if dpi == dpi_cell.get() {
            break;
        }
    }
    Ok(())
}

/// 处理 `WM_NCCREATE`：取出 `lpCreateParams` 中的状态指针并写入 `GWLP_USERDATA`。
///
/// 指针为空时返回 `LRESULT(0)` 以中止窗口创建；否则调用 `set_hwnd` 记录句柄并返回 `LRESULT(1)`。
///
/// # Safety
///
/// 仅能在 `WM_NCCREATE` 回调中调用，且 `lp` 必须指向有效的 `CREATESTRUCTW`，
/// 其 `lpCreateParams` 为空或指向有效的 `T`。
pub unsafe fn attach_create_param<T>(
    hwnd: HWND,
    lp: LPARAM,
    set_hwnd: impl FnOnce(&T, HWND),
) -> LRESULT {
    unsafe {
        let create = &*(lp.0 as *const CREATESTRUCTW);
        let ptr = create.lpCreateParams as *const T;
        if ptr.is_null() {
            return LRESULT(0);
        }
        set_hwnd(&*ptr, hwnd);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
        LRESULT(1)
    }
}

/// 处理 `WM_NCDESTROY`：清除 `GWLP_USERDATA` 并将保存的 HWND 置空。
///
/// # Safety
///
/// 必须在 `hwnd` 所属 UI 线程上调用。
pub unsafe fn detach_window(hwnd: HWND, hwnd_cell: &Cell<HWND>) {
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }
    hwnd_cell.set(HWND::default());
}

/// 注册 `TME_LEAVE` 鼠标离开通知。
///
/// # Safety
///
/// 必须在 `hwnd` 所属 UI 线程上调用。
pub unsafe fn track_mouse_leave(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE as u32,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut track);
    }
}

/// 在析构路径中先摘除窗口过程指针，再取消手势、停止定时器并销毁 HWND。
///
/// # Safety
///
/// 必须在创建 `hwnd` 的 UI 线程上调用，且调用时不得持有可能被销毁消息重入的 `RefCell` 借用。
pub unsafe fn destroy_window(hwnd: HWND, timers: &[usize], cancel: impl FnOnce()) {
    if !hwnd.0.is_null() {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            cancel();
            for &timer in timers {
                let _ = KillTimer(Some(hwnd), timer);
            }
            let _ = DestroyWindow(hwnd);
        }
    }
}
