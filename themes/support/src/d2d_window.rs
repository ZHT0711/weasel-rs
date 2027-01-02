//! 原生 Direct2D 主题共享的窗口宿主、设备丢失恢复与 Win32 消息分发。
//!
//! [`D2dWindow`] 持有稳定的 HWND 分配、DPI、错误状态、设备恢复预算和主题处理程序
//! [`D2dWindowHandler`]，在跨系统回调边界前捕获所有 Rust panic，并保证在调用可能同步
//! 重入的 Win32 API 之前释放所有 `RefCell` 借用。

use crate::d2d::{self, Recovery};
use crate::d2d_bindings::*;
use crate::theme_api::{EventSink, UiAction};
use crate::wheel::{WheelAccumulator, wparam_wheel_delta};
use crate::win32::{self, PaintGuard, PopupWindowConfig};
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use windows_strings::{PCWSTR, w};

/// Direct2D 设备丢失后安排重绘重试的定时器标识。
const RETRY_TIMER: usize = 1;
/// 设备丢失后等待重试的间隔（毫秒）。
const RETRY_DELAY_MS: u32 = 100;

/// 共享 Direct2D 弹出窗口的创建与消息行为配置。
#[derive(Clone, Copy)]
pub struct D2dWindowConfig {
    /// Win32 窗口类名。
    pub class_name: PCWSTR,
    /// 可选的所有者窗口句柄。
    pub owner: Option<HWND>,
    /// 是否处于主题预览模式（决定 `WM_CLOSE`、`WS_SYSMENU` 和任务栏图标）。
    pub preview: bool,
    /// 是否作为可激活的预览主窗展示（决定扩展样式、标题、`WM_MOUSEACTIVATE` 与显示模式）。
    pub activatable_preview: bool,
    /// 左键按下时是否立即请求重绘。
    pub invalidate_on_lbuttondown: bool,
    /// 窗口过程捕获 Rust panic 时写入健康状态的错误消息。
    pub panic_message: &'static str,
}

impl D2dWindowConfig {
    /// 返回创建 HWND 时的扩展窗口样式。
    pub fn ex_style(&self) -> u32 {
        if self.activatable_preview {
            WS_EX_TOPMOST as u32
        } else {
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as u32
        }
    }

    /// 返回创建 HWND 时的窗口样式。
    pub fn style(&self) -> u32 {
        WS_POPUP | if self.preview { WS_SYSMENU as u32 } else { 0 }
    }

    /// 返回创建 HWND 时的窗口标题。
    pub fn title(&self) -> PCWSTR {
        if self.activatable_preview {
            w!("Weasel-RS 皮肤预览")
        } else {
            w!("Weasel candidates")
        }
    }

    /// 返回显示窗口时传给 `ShowWindow` 的命令常量。
    pub fn show_cmd(&self) -> i32 {
        if self.activatable_preview {
            SW_SHOW
        } else {
            SW_SHOWNOACTIVATE
        }
    }
}

/// 由具体 Direct2D 主题实现的窗口渲染与交互回调。
pub trait D2dWindowHandler {
    /// 首次使用或目标已丢弃时创建渲染目标与缓存画刷。
    fn ensure_target(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()>;

    /// 返回当前已创建的渲染目标（若有），供窗口尺寸或 DPI 变化时同步。
    fn target(&self) -> Option<&d2d::Target>;

    /// 丢弃可能失效的渲染目标及缓存画刷。
    fn drop_target(&mut self);

    /// 按指定 DPI 计算窗口屏幕矩形 `(x, y, width, height)`；无可定位内容时返回 `None`。
    fn compute_bounds(&self, dpi: u32) -> Option<(i32, i32, i32, i32)>;

    /// 绘制当前内容；Direct2D/DirectWrite 错误由宿主交给恢复流程处理。
    fn paint(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()>;

    /// 清除按压与悬停手势状态。
    fn cancel_gesture(&mut self);

    /// 清除当前展示内容快照和事件发送端。
    fn clear_content(&mut self);

    /// 处理 DIP 坐标 `(x, y)` 处的左键按下；返回是否进入按压态（需要捕获鼠标）。
    fn press(&mut self, x: f32, y: f32) -> bool;

    /// 处理 DIP 坐标 `(x, y)` 处的左键释放；返回需发出的事件接收端与 UI 操作。
    fn release(&mut self, x: f32, y: f32) -> Option<(EventSink, UiAction)>;

    /// 处理 DIP 坐标 `(x, y)` 处的鼠标移动；返回悬停状态是否发生变化。
    fn motion(&mut self, x: f32, y: f32) -> bool;

    /// 处理滚轮翻页动作；允许翻页时返回需发出的事件接收端与 UI 操作。
    fn wheel(&mut self, _action: UiAction) -> Option<(EventSink, UiAction)> {
        None
    }
}

/// 窗口过程回调可访问的稳定 Direct2D 窗口宿主分配。
///
/// 此分配必须至少存活到 HWND 销毁；任何可能同步派发消息的原生调用之前，
/// 都不会持有内部 `RefCell` 借用，以免重入导致借用冲突。
pub struct D2dWindow<H: D2dWindowHandler> {
    /// 原生 HWND；`WM_NCDESTROY` 到达后清空。
    hwnd: Cell<HWND>,
    /// 当前窗口 DPI，始终至少为 1。
    dpi: Cell<u32>,
    /// 主题独占的图形、内容与手势状态。
    handler: RefCell<H>,
    /// 首个致命错误或最近一次回调 panic 的文本表示。
    error: RefCell<Option<String>>,
    /// Direct2D 设备丢失的有限重试状态。
    recovery: RefCell<Recovery>,
    /// 防止定位期间由同步 DPI 消息引发递归定位。
    positioning: Cell<bool>,
    /// 滚轮增量累加器，用于平滑折叠高精度滚轮事件。
    wheel: Cell<WheelAccumulator>,
    /// 窗口创建与消息行为配置。
    config: D2dWindowConfig,
}

impl<H: D2dWindowHandler> D2dWindow<H> {
    /// 创建弹出窗口及其稳定宿主分配，并立即初始化 Direct2D 渲染目标与健康状态检查。
    pub fn create(config: D2dWindowConfig, handler: H) -> Result<Rc<Self>, String> {
        let window = Rc::new(Self {
            hwnd: Cell::new(HWND::default()),
            dpi: Cell::new(96),
            handler: RefCell::new(handler),
            error: RefCell::new(None),
            recovery: RefCell::new(Recovery::default()),
            positioning: Cell::new(false),
            wheel: Cell::new(WheelAccumulator::default()),
            config,
        });
        let (hwnd, dpi) = unsafe {
            win32::create_popup_window(PopupWindowConfig {
                class_name: config.class_name,
                title: config.title(),
                wnd_proc: Some(wnd_proc::<H>),
                ex_style: config.ex_style(),
                style: config.style(),
                owner: config.owner,
                param: Rc::as_ptr(&window).cast(),
                with_icon: true,
                taskbar_icon: config.preview,
            })?
        };
        window.hwnd.set(hwnd);
        window.dpi.set(dpi);
        // 提前创建渲染目标，确保主题工厂能在首次显示前感知故障并回退。
        window
            .handler
            .borrow_mut()
            .ensure_target(hwnd, window.dpi.get())
            .map_err(|e| e.to_string())?;
        window.health()?;
        Ok(window)
    }

    /// 返回当前关联的 HWND。
    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }

    /// 判断当前 HWND 是否可见。
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd.get()).as_bool() }
    }

    /// 获取主题处理程序的不可变借用。
    pub fn handler(&self) -> Ref<'_, H> {
        self.handler.borrow()
    }

    /// 获取主题处理程序的可变借用。
    pub fn handler_mut(&self) -> RefMut<'_, H> {
        self.handler.borrow_mut()
    }

    /// 记录首个错误，避免后续连锁错误覆盖最初的故障原因。
    pub fn fail(&self, error: impl ToString) {
        let mut slot = self.error.borrow_mut();
        if slot.is_none() {
            *slot = Some(error.to_string());
        }
    }

    /// 请求系统重绘当前 HWND。
    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd.get()), None, false);
        }
    }

    /// 清除手势并在本窗口持有鼠标捕获时释放捕获。
    pub fn cancel(&self) {
        self.handler.borrow_mut().cancel_gesture();
        unsafe {
            if GetCapture() == self.hwnd.get() {
                let _ = ReleaseCapture();
            }
        }
    }

    /// 按当前内容与 DPI 定位顶置窗口，并在跨显示器 DPI 变化时最多重算三次。
    pub fn position(&self) -> windows_core::Result<()> {
        win32::position_topmost(self.hwnd.get(), &self.dpi, &self.positioning, |dpi| {
            self.handler.borrow().compute_bounds(dpi)
        })
    }

    /// 将已创建的渲染目标的 DPI 和像素尺寸同步到当前客户区。
    pub fn resize(&self) -> windows_core::Result<()> {
        let handler = self.handler.borrow();
        if let Some(target) = handler.target() {
            d2d::resize_target(&target.target, self.hwnd.get(), self.dpi.get())?;
        }
        Ok(())
    }

    /// 丢弃失效的渲染目标，并按恢复策略安排定时重试或记录致命错误。
    pub fn graphics_error(&self, error: windows_core::Error) {
        self.handler.borrow_mut().drop_target();
        if !self
            .recovery
            .borrow_mut()
            .failed(error.code() == D2DERR_RECREATE_TARGET)
        {
            self.fail(error);
            return;
        }
        unsafe {
            if SetTimer(Some(self.hwnd.get()), RETRY_TIMER, RETRY_DELAY_MS, None) == 0 {
                self.fail(windows_core::Error::from_thread());
            }
        }
    }

    /// 绘制当前内容；仅在绘制成功后重置设备恢复预算。
    pub fn paint(&self) -> windows_core::Result<()> {
        let hwnd = self.hwnd.get();
        let dpi = self.dpi.get();
        self.handler.borrow_mut().paint(hwnd, dpi)?;
        self.recovery.borrow_mut().succeeded();
        Ok(())
    }

    /// 按窗口配置显示当前 HWND。
    pub fn show(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd.get(), self.config.show_cmd());
        }
    }

    /// 清除内容、停止恢复定时器并隐藏 HWND。
    pub fn hide(&self) {
        self.cancel();
        self.wheel.set(WheelAccumulator::default());
        self.handler.borrow_mut().clear_content();
        self.recovery.borrow_mut().waiting = false;
        unsafe {
            let _ = KillTimer(Some(self.hwnd.get()), RETRY_TIMER);
            let _ = ShowWindow(self.hwnd.get(), SW_HIDE);
        }
    }

    /// 返回创建或回调过程中记录的首个错误。
    pub fn health(&self) -> Result<(), String> {
        self.error
            .borrow()
            .as_ref()
            .map_or(Ok(()), |e| Err(e.clone()))
    }
}

impl<H: D2dWindowHandler> Drop for D2dWindow<H> {
    /// 先清除回调指针，再取消手势、停止定时器并销毁 HWND。
    fn drop(&mut self) {
        unsafe {
            win32::destroy_window(self.hwnd.get(), &[RETRY_TIMER], || self.cancel());
        }
    }
}

/// 将 Win32 鼠标消息 `LPARAM` 中的有符号客户区像素坐标转换为 DIP 坐标。
pub fn lparam_to_dip(param: LPARAM, dpi: u32) -> (f32, f32) {
    let dpi = dpi.max(1) as f32;
    let x = param.0 as u16 as i16 as f32 * 96.0 / dpi;
    let y = (param.0 >> 16) as u16 as i16 as f32 * 96.0 / dpi;
    (x, y)
}

/// Win32 窗口过程入口：在跨越系统回调 ABI 边界前捕获所有 Rust panic。
unsafe extern "system" fn wnd_proc<H: D2dWindowHandler>(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        dispatch::<H>(hwnd, msg, wp, lp)
    })) {
        Ok(result) => result,
        Err(_) => {
            unsafe {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const D2dWindow<H>;
                if let Some(window) = ptr.as_ref()
                    && let Ok(mut error) = window.error.try_borrow_mut()
                {
                    *error = Some(window.config.panic_message.into());
                }
            }
            LRESULT(0)
        }
    }
}

/// 分派单个 Win32 窗口消息并驱动绘制、DPI、恢复和鼠标手势状态机。
unsafe fn dispatch<H: D2dWindowHandler>(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE as u32 {
            return win32::attach_create_param::<D2dWindow<H>>(hwnd, lp, |window, h| {
                window.hwnd.set(h);
            });
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const D2dWindow<H>;
        if let Some(window) = ptr.as_ref() {
            match msg as i32 {
                WM_PAINT => {
                    let _paint = PaintGuard::begin(hwnd);
                    let can_paint =
                        window.error.borrow().is_none() && !window.recovery.borrow().waiting;
                    if can_paint && let Err(e) = window.paint() {
                        window.graphics_error(e);
                    }
                    return LRESULT(0);
                }
                WM_ERASEBKGND => return LRESULT(1),
                WM_CLOSE => {
                    if window.config.preview {
                        PostQuitMessage(0);
                        return LRESULT(0);
                    }
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                WM_MOUSEACTIVATE => {
                    if window.config.activatable_preview {
                        return DefWindowProcW(hwnd, msg, wp, lp);
                    }
                    return LRESULT(MA_NOACTIVATE as isize);
                }
                WM_SIZE => {
                    if let Err(e) = window.resize() {
                        window.graphics_error(e);
                    }
                    return LRESULT(0);
                }
                WM_DPICHANGED => {
                    window.dpi.set((wp.0 as u32 & 0xffff).max(1));
                    window.cancel();
                    if let Err(e) = window.position() {
                        window.fail(e);
                    }
                    if let Err(e) = window.resize() {
                        window.graphics_error(e);
                    }
                    window.invalidate();
                    return LRESULT(0);
                }
                WM_TIMER if wp.0 == RETRY_TIMER => {
                    let _ = KillTimer(Some(hwnd), RETRY_TIMER);
                    window.recovery.borrow_mut().waiting = false;
                    window.invalidate();
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = lparam_to_dip(lp, window.dpi.get());
                    let pressed = window.handler.borrow_mut().press(x, y);
                    if pressed {
                        let _ = SetCapture(hwnd);
                    }
                    if window.config.invalidate_on_lbuttondown {
                        window.invalidate();
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let (x, y) = lparam_to_dip(lp, window.dpi.get());
                    let event = window.handler.borrow_mut().release(x, y);
                    window.cancel();
                    if let Some((sender, event)) = event {
                        sender.send(event);
                    }
                    window.invalidate();
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let (x, y) = lparam_to_dip(lp, window.dpi.get());
                    let changed = window.handler.borrow_mut().motion(x, y);
                    win32::track_mouse_leave(hwnd);
                    if changed {
                        window.invalidate();
                    }
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    let mut wheel = window.wheel.get();
                    let paging = wheel.push(wparam_wheel_delta(wp.0));
                    window.wheel.set(wheel);
                    if let Some((action, steps)) = paging {
                        for _ in 0..steps {
                            let event = window.handler.borrow_mut().wheel(action);
                            if let Some((sender, event)) = event {
                                sender.send(event);
                            } else {
                                break;
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_MOUSELEAVE | WM_CAPTURECHANGED | WM_CANCELMODE => {
                    window.cancel();
                    window.invalidate();
                    return LRESULT(0);
                }
                WM_NCDESTROY => {
                    win32::detach_window(hwnd, &window.hwnd);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_lparam(x: i16, y: i16) -> LPARAM {
        let low = (x as u16) as usize;
        let high = ((y as u16) as usize) << 16;
        LPARAM((low | high) as isize)
    }

    #[test]
    fn lparam_to_dip_decodes_signed_coordinates_across_dpis() {
        let (x, y) = lparam_to_dip(pack_lparam(120, 48), 96);
        assert_eq!((x, y), (120.0, 48.0));

        let (x, y) = lparam_to_dip(pack_lparam(144, 72), 144);
        assert_eq!((x, y), (96.0, 48.0));

        let (x, y) = lparam_to_dip(pack_lparam(-24, -12), 192);
        assert_eq!((x, y), (-12.0, -6.0));
    }

    #[test]
    fn config_distinguishes_live_preview_and_activatable_preview() {
        let live = D2dWindowConfig {
            class_name: w!("Test.Live"),
            owner: None,
            preview: false,
            activatable_preview: false,
            invalidate_on_lbuttondown: false,
            panic_message: "panic",
        };
        assert_eq!(
            live.ex_style(),
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as u32
        );
        assert_eq!(live.style(), WS_POPUP);
        assert_eq!(live.show_cmd(), SW_SHOWNOACTIVATE);

        let non_activatable_preview = D2dWindowConfig {
            preview: true,
            activatable_preview: false,
            ..live
        };
        assert_eq!(
            non_activatable_preview.ex_style(),
            (WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) as u32
        );
        assert_eq!(
            non_activatable_preview.style(),
            WS_POPUP | WS_SYSMENU as u32
        );
        assert_eq!(non_activatable_preview.show_cmd(), SW_SHOWNOACTIVATE);

        let activatable_preview = D2dWindowConfig {
            preview: true,
            activatable_preview: true,
            ..live
        };
        assert_eq!(activatable_preview.ex_style(), WS_EX_TOPMOST as u32);
        assert_eq!(activatable_preview.style(), WS_POPUP | WS_SYSMENU as u32);
        assert_eq!(activatable_preview.show_cmd(), SW_SHOW);
    }
}
