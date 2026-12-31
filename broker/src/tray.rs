//! Windows 通知区域图标、隐藏窗口和菜单消息循环。

use std::{
    cell::{Cell, RefCell},
    path::Path,
    sync::atomic::{AtomicU32, Ordering},
};

use crate::{
    bindings::*, lifecycle::Operation, operations, service_supervisor, settings_rpc::SettingsStore,
};
use weasel_common::{
    command_menu,
    logging::ComponentLogger,
    rime_task::RimeTask,
    task_dialog::{BUTTON_OK, TaskDialog, TaskDialogButtons, TaskDialogIcon},
    user_error::UserError,
};
use windows_strings::{HSTRING, PCWSTR, w};

const ICON_ID: u32 = 1;
/// 托盘图标向隐藏窗口发送回调的私有消息号。
const TRAY_CALLBACK_MESSAGE: u32 = WM_APP as u32 + 1;
/// 后台操作向消息线程报告“结果可读取”的私有消息号。
const OPERATION_COMPLETE: u32 = WM_APP as u32 + 2;
/// Explorer 重建任务栏后广播的注册消息号。
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// 更新器由创建托盘窗口的线程持有。
    static UPDATER: RefCell<Option<crate::updater::Updater>> = const { RefCell::new(None) };
    /// 更新器启动失败时的技术诊断信息，供错误对话框展开查看。
    static UPDATER_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    static SETTINGS: RefCell<Option<SettingsStore>> = const { RefCell::new(None) };
    static ICON_SHOWN: Cell<bool> = const { Cell::new(false) };
}

/// 隐藏的消息窗口及其可选的通知区域图标。
pub(crate) struct TrayIcon {
    window: HWND,
}

impl TrayIcon {
    /// 返回托盘消息窗口，供更新器注册回调。
    pub(crate) fn window(&self) -> HWND {
        self.window
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        remove_icon(self.window);
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

/// 创建接收菜单命令的隐藏窗口，并按配置向通知区域添加 broker 图标。
pub(crate) fn create(settings: SettingsStore) -> Result<TrayIcon, Box<dyn std::error::Error>> {
    let taskbar = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    if taskbar == 0 {
        return Err("RegisterWindowMessageW(TaskbarCreated) failed".into());
    }
    TASKBAR_CREATED.store(taskbar, Ordering::Release);
    let class_name = HSTRING::from(command_menu::BROKER_WINDOW_CLASS);
    let title = w!("weasel-rs");
    let hinstance = unsafe { GetModuleHandleW(None) };
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: hinstance,
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&window_class);
    }
    let window = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            title,
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
    };
    if window.0.is_null() {
        return Err("CreateWindowExW failed".into());
    }
    let tray = TrayIcon { window };
    SETTINGS.with(|cell| *cell.borrow_mut() = Some(settings));
    if let Err(error) = sync_icon(window) {
        if !service_supervisor::needs_recovery() {
            return Err(error);
        }
        // Explorer 尚未就绪时仍可从启动错误对话框打开设置。
        service_supervisor::diagnostic(&format!("Recovery tray icon unavailable: {error}"));
    }
    Ok(tray)
}

/// 配置无效时按默认值隐藏图标。
fn icon_enabled() -> bool {
    let Some(settings) = SETTINGS.with(|cell| cell.borrow().as_ref().map(SettingsStore::snapshot))
    else {
        return false;
    };
    settings
        .required::<bool>(".show_tray_icon")
        .unwrap_or_else(|error| {
            service_supervisor::diagnostic(&format!(
                "invalid show_tray_icon: {error}; hiding tray icon"
            ));
            false
        })
}

fn sync_icon(window: HWND) -> Result<(), Box<dyn std::error::Error>> {
    match (
        icon_enabled() || service_supervisor::needs_recovery(),
        ICON_SHOWN.get(),
    ) {
        (true, false) => add_icon(window),
        (false, true) => {
            remove_icon(window);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// 在托盘线程中启动更新器。不可用时只记录警告，不影响 broker 运行。
pub(crate) fn start_updater(directory: &Path, tray: &TrayIcon, logger: &ComponentLogger) {
    match crate::updater::Updater::start(directory, tray.window()) {
        Ok(updater) => {
            UPDATER_ERROR.with(|cell| *cell.borrow_mut() = None);
            UPDATER.with(|cell| *cell.borrow_mut() = Some(updater));
        }
        Err(error) => {
            UPDATER_ERROR.with(|cell| *cell.borrow_mut() = Some(error.clone()));
            logger.record(
                weasel_common::logging::Level::WARN,
                "weasel-broker",
                format_args!("update checks unavailable: {error}"),
            );
        }
    }
}

/// 在退出消息循环后释放更新器。
pub(crate) fn stop_updater() {
    UPDATER.with(|cell| *cell.borrow_mut() = None);
}

/// 在当前线程分派窗口消息，直到收到退出消息或发生错误。
pub(crate) fn message_loop() {
    let mut message = MSG::default();
    unsafe {
        loop {
            let result = GetMessageW(&mut message, None, 0, 0).0;
            if result <= 0 {
                if result < 0 {
                    eprintln!(
                        "weasel-broker: GetMessageW failed: {}",
                        std::io::Error::last_os_error()
                    );
                }
                break;
            }
            let _ = TranslateMessage(&message);
            let _ = DispatchMessageW(&message);
        }
    }
}

/// 向 Windows 通知区域注册图标及回调消息。
fn add_icon(window: HWND) -> Result<(), Box<dyn std::error::Error>> {
    let hinstance = unsafe { GetModuleHandleW(None) };
    let icon = unsafe { LoadIconW(Some(hinstance), w!("WEASEL_ICON")) };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        uFlags: (NIF_MESSAGE | NIF_ICON | NIF_TIP) as u32,
        uCallbackMessage: TRAY_CALLBACK_MESSAGE,
        hIcon: icon,
        ..Default::default()
    };
    let tip = HSTRING::from("Weasel-RS 服务器");
    let length = tip.len().min(data.szTip.len() - 1);
    data.szTip[..length].copy_from_slice(&tip[..length]);
    if !unsafe { Shell_NotifyIconW(NIM_ADD as u32, &data).as_bool() } {
        return Err("Shell_NotifyIconW(NIM_ADD) failed".into());
    }
    ICON_SHOWN.set(true);
    Ok(())
}

fn remove_icon(window: HWND) {
    if !ICON_SHOWN.replace(false) {
        return;
    }
    let data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE as u32, &data);
    }
}

/// 隐藏窗口的系统回调。
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != 0 && message == TASKBAR_CREATED.load(Ordering::Acquire) {
        ICON_SHOWN.set(false);
        if let Err(error) = sync_icon(window) {
            eprintln!("weasel-broker: could not restore tray after Explorer restart: {error}");
        }
        return LRESULT(0);
    }
    match message {
        OPERATION_COMPLETE => {
            // 重启服务会重新加载配置。
            if let Err(error) = sync_icon(window) {
                service_supervisor::diagnostic(&format!("could not update tray icon: {error}"));
            }
            show_operation_result(window);
        }
        TRAY_CALLBACK_MESSAGE if lparam.0 as u32 == WM_RBUTTONUP as u32 => show_menu(window),
        message if message == WM_COMMAND as u32 => {
            handle_command(window, (wparam.0 & 0xffff) as u32, lparam.0)
        }
        message if message == WM_DESTROY as u32 => unsafe { PostQuitMessage(0) },
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// 在光标处显示托盘菜单，并把选择结果投递为窗口消息。
fn show_menu(window: HWND) {
    if operations::has_result() {
        show_operation_result(window);
        return;
    }
    let menu = unsafe { CreatePopupMenu() };
    let busy = operations::is_busy();
    let running = service_supervisor::is_running();
    unsafe {
        for (id, label) in command_menu::items(weasel_common::about::shift_pressed()) {
            let disabled = busy
                && matches!(
                    id,
                    command_menu::DEPLOY
                        | command_menu::SYNC
                        | command_menu::RESTART
                        | command_menu::SERVICE
                );
            let checked = running && id == command_menu::SERVICE;
            let flags = if id == 0 {
                MF_SEPARATOR as u32
            } else {
                MF_STRING as u32
            } | if disabled { MF_GRAYED as u32 } else { 0 }
                | if checked { MF_CHECKED as u32 } else { 0 };
            let label = HSTRING::from(label);
            let _ = AppendMenuW(menu, flags, id as usize, PCWSTR(label.as_ptr()));
        }
        let _ = SetForegroundWindow(window);
        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let command = TrackPopupMenu(
            menu,
            (TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY) as u32,
            point.x,
            point.y,
            Some(0),
            window,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(window), WM_NULL as u32, WPARAM(0), LPARAM(0));
        if command.0 != 0 {
            let _ = PostMessageW(
                Some(window),
                WM_COMMAND as u32,
                WPARAM(command.0 as usize),
                LPARAM(0),
            );
        }
    }
}

/// 分派托盘菜单命令。
fn handle_command(window: HWND, command: u32, stamp: isize) {
    match command {
        command_menu::ABOUT => {
            show_about(window, &weasel_common::about::information("broker"));
        }
        command_menu::DIAGNOSTICS => show_diagnostics(window),
        command_menu::DEPLOY => begin_operation(window, Operation::RimeTask(RimeTask::Deploy)),
        command_menu::SYNC => begin_operation(window, Operation::RimeTask(RimeTask::Sync)),
        command_menu::RESTART => {
            if operations::is_busy() {
                if stamp != 0 {
                    operations::record_rejected_busy(stamp);
                } else {
                    show_dialog(
                        window,
                        "暂时无法应用设置",
                        "服务正在执行其他操作。请稍后再点“保存并应用”。",
                        TaskDialogIcon::Warning,
                    );
                }
            } else {
                begin_operation_for(window, Operation::Restart, stamp);
            }
        }
        command_menu::SERVICE => {
            let operation = if service_supervisor::is_running() {
                Operation::Stop
            } else {
                Operation::Restart
            };
            begin_operation(window, operation);
        }
        command_menu::CHECK_UPDATES => UPDATER.with(|cell| {
            if let Some(updater) = cell.borrow().as_ref() {
                updater.check_with_ui();
            } else {
                let mut error = UserError::new("更新组件缺失或当前版本未启用在线更新。")
                    .with_hint("请检查安装文件夹是否完整，或重新安装小狼毫RS。");
                if let Some(detail) = UPDATER_ERROR.with(|reason| reason.borrow().clone()) {
                    error = error.with_detail(detail);
                }
                show_user_error(window, "更新功能不可用", &error, TaskDialogIcon::Error);
            }
        }),
        command_menu::EXIT => {
            service_supervisor::request_stop();
            unsafe { PostQuitMessage(0) };
        }
        command_menu::USER_DIRECTORY => {
            // “仅保存”不会替换运行快照，菜单应与当前服务使用同一目录。
            crate::menu_actions::open(command, service_supervisor::active_directory());
        }
        id if command_menu::is_command(id) => crate::menu_actions::open(id, None),
        _ => {}
    }
}

/// 启动后台操作，并把完成通知转换为窗口消息。
fn begin_operation(window: HWND, operation: Operation) {
    begin_operation_for(window, operation, 0);
}

fn begin_operation_for(window: HWND, operation: Operation, stamp: isize) {
    let raw_window = window.0 as usize;
    operations::begin(operation, stamp, move || {
        post_operation_complete(HWND(raw_window as *mut _));
    });
}

/// 将后台操作完成通知投递到托盘消息线程。
fn post_operation_complete(window: HWND) {
    if !unsafe { PostMessageW(Some(window), OPERATION_COMPLETE, WPARAM(0), LPARAM(0)) }.as_bool() {
        eprintln!(
            "weasel-broker: could not post operation completion: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// 取出并显示后台操作结果。仅在用户确认后部署新目录。
fn show_operation_result(window: HWND) {
    use operations::OperationOutcome;
    match operations::take_result() {
        Some(OperationOutcome::Error(error)) => {
            show_user_error(window, "操作失败", &error, TaskDialogIcon::Error)
        }
        Some(OperationOutcome::OfferDeploy(path)) => offer_deploy(window, &path),
        _ => {}
    }
}

/// 启动失败时可以直接改选目录，也可以释放占用后从托盘重试。
pub(crate) fn show_startup_problem(window: HWND, problem: &str) {
    let answer = TaskDialog::new(
        "小狼毫RS",
        "未能启动算法服务，打开设置检查用户方案文件夹吗？",
    )
    .owner(window.0 as usize)
    .icon(TaskDialogIcon::Warning)
    .buttons(TaskDialogButtons::OkCancel)
    .content(format!(
        "{problem}\n\n请选择可写的本地文件夹并保存应用，或解除占用后从托盘启动服务。"
    ))
    .show();
    if answer.is_ok_and(|r| r.button == BUTTON_OK) && !service_supervisor::is_stopping() {
        crate::menu_actions::open(command_menu::SETTINGS, None);
    }
}

pub(crate) fn offer_deploy(window: HWND, path: &Path) {
    let answer = TaskDialog::new("小狼毫RS", "用户方案尚未编译，现在部署 Rime 吗？")
                .owner(window.0 as usize)
                .icon(TaskDialogIcon::Information)
                .buttons(TaskDialogButtons::OkCancel)
                .content(format!(
                    "在 {} 中未找到编译结果。\n\n选择“确定”编译方案。选择“取消”保留当前目录，稍后可从菜单重新部署。",
                    path.display()
                ))
                .show();
    if answer.is_ok_and(|r| r.button == BUTTON_OK)
        && !service_supervisor::is_stopping()
        && service_supervisor::is_running()
        && service_supervisor::active_directory().as_deref() == Some(path)
    {
        begin_operation(window, Operation::RimeTask(RimeTask::Deploy));
    }
}

/// 显示 broker 和受管服务的诊断摘要。
fn show_diagnostics(window: HWND) {
    let mut info = weasel_common::about::information("broker");
    info.push_str(&format!(
        "\n\n正在部署/同步/重启：{}\n正在退出：{}\n{}",
        operations::is_busy(),
        service_supervisor::is_stopping(),
        service_supervisor::diagnostic_summary()
    ));
    info.push_str(
        "\n\nTIP 故障请在对应宿主的语言栏使用 Shift＋右键 → 诊断信息。\nCtrl+C 可复制此对话框。",
    );
    show_about(window, &info);
}

/// 显示属于托盘消息窗口的模态 Task Dialog。
fn show_dialog(window: HWND, instruction: &str, content: &str, icon: TaskDialogIcon) {
    if let Err(error) = TaskDialog::new("小狼毫RS", instruction)
        .owner(window.0 as usize)
        .icon(icon)
        .content(content)
        .show()
    {
        eprintln!("weasel-broker: could not show Task Dialog: {error}");
    }
}

/// 显示包含可展开技术诊断详情的结构化错误对话框。
fn show_user_error(window: HWND, instruction: &str, error: &UserError, icon: TaskDialogIcon) {
    let mut dialog = TaskDialog::new("小狼毫RS", instruction)
        .owner(window.0 as usize)
        .icon(icon)
        .content(error.content());
    if let Some(detail) = error.expanded_detail() {
        dialog = dialog.expanded_information(detail);
    }
    if let Err(dialog_error) = dialog.show() {
        eprintln!("weasel-broker: could not show Task Dialog: {dialog_error}");
    }
}

/// 使用公共“关于”Task Dialog，同时保留 TIP 的 MessageBox 实现。
fn show_about(window: HWND, text: &str) {
    if let Err(error) = weasel_common::about::show_task_dialog(window.0 as usize, text) {
        eprintln!("weasel-broker: could not show about dialog: {error}");
    }
}
