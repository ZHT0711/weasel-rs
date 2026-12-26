//! 操作沿用菜单入口。运行目录通过只读 RPC 查询，不从设置草稿推断。
use crate::{SettingsWindow, bindings::*};
use slint::{
    ComponentHandle,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use std::time::Duration;
use weasel_common::{
    command_menu,
    message::{
        PeerRole, QueryUserDirectory, UserDirectory, envelope::Payload, user_directory::State,
    },
    rpc::{RpcClient, try_default_broker_pipe_name},
    settings::parse_user_data_dir,
};

fn window() -> Option<HWND> {
    let class = windows_strings::HSTRING::from(command_menu::BROKER_WINDOW_CLASS);
    let broker = unsafe { FindWindowW(windows_core::PCWSTR(class.as_ptr()), None) };
    (!broker.0.is_null()).then_some(broker)
}

/// 向已运行的 broker 投递重启服务命令，不等待重启完成。
///
/// 找不到 broker 窗口或 Windows 拒绝投递时返回错误；成功仅表示消息已入队，
/// 不代表配置已应用或服务已重启。
pub fn request_restart(stamp: isize) -> Result<(), String> {
    post(command_menu::RESTART, stamp)
}

fn post(command: u32, stamp: isize) -> Result<(), String> {
    let broker = window().ok_or("算法服务管理程序未运行，请先启动算法服务。")?;
    unsafe {
        if !PostMessageW(
            Some(broker),
            WM_COMMAND as u32,
            WPARAM(command as usize),
            LPARAM(stamp),
        )
        .as_bool()
        {
            return Err(windows_core::Error::from_thread().to_string());
        }
    }
    Ok(())
}

async fn query_directory() -> Option<UserDirectory> {
    const LIMIT: Duration = Duration::from_secs(1);
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window()?, Some(&mut pid)) };
    let pipe = try_default_broker_pipe_name().ok()?;
    tokio::time::timeout(LIMIT, async {
        let client = RpcClient::connect_as_with_timeout(pipe, PeerRole::Settings, LIMIT)
            .await
            .ok()?;
        if pid == 0 || pid != client.server_pid() {
            return None;
        }
        let reply = client
            .request(Payload::QueryUserDirectory(QueryUserDirectory {}))
            .await
            .ok()?;
        match reply.payload {
            Some(Payload::UserDirectory(status)) => Some(status),
            _ => None,
        }
    })
    .await
    .ok()
    .flatten()
}

fn display(ui: &SettingsWindow, directory: UserDirectory) {
    let text = match directory.state() {
        State::Running if matches!(parse_user_data_dir(&directory.path), Ok(Some(_))) => {
            ui.set_active_directory(directory.path.as_str().into());
            return;
        }
        State::Busy => "服务切换中，正在确认使用的文件夹…",
        State::Stopped => "算法服务已停止。",
        State::Failed => "算法服务启动失败，请检查文件夹后重新应用。",
        _ => "暂时无法确认当前文件夹，仍可编辑并保存路径。",
    };
    ui.set_active_directory(Default::default());
    ui.set_directory_status(text.into());
}

/// 打开窗口、重新获得焦点和保存时才查询。合并重复请求，空闲时不轮询。
pub fn install(ui: &SettingsWindow) {
    let weak = ui.as_weak();
    ui.on_open_directory(move || {
        if let Some(ui) = weak.upgrade() {
            if let Err(error) = post(command_menu::USER_DIRECTORY, 0) {
                ui.set_status(error.into());
            }
            ui.invoke_refresh_directory();
        }
    });
    let weak = ui.as_weak();
    ui.window().on_winit_window_event(move |_, event| {
        if matches!(event, WindowEvent::Focused(true))
            && let Some(ui) = weak.upgrade()
        {
            ui.invoke_refresh_directory();
        }
        EventResult::Propagate
    });
    let (tx, rx) = async_channel::bounded(1);
    let weak = ui.as_weak();
    let worker = std::thread::Builder::new()
        .name("settings-directory".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = weak.upgrade_in_event_loop(|ui| display(&ui, UserDirectory::default()));
                return;
            };
            runtime.block_on(async {
                const RETRY: Duration = Duration::from_millis(250);
                const MAX_WAIT: Duration = Duration::from_secs(45);
                while rx.recv().await.is_ok() {
                    let until = tokio::time::Instant::now() + MAX_WAIT;
                    loop {
                        let mut status = query_directory().await.unwrap_or_default();
                        if tokio::time::Instant::now() >= until && status.state() == State::Busy {
                            status = UserDirectory::default();
                        }
                        let busy = status.state() == State::Busy;
                        if weak
                            .upgrade_in_event_loop(move |ui| display(&ui, status))
                            .is_err()
                        {
                            return;
                        }
                        if !busy || !rx.is_empty() || rx.is_closed() {
                            break;
                        }
                        tokio::time::sleep(RETRY).await;
                    }
                }
            });
        });
    if worker.is_err() {
        display(ui, UserDirectory::default());
        return;
    }
    ui.on_refresh_directory(move || {
        let _ = tx.try_send(());
    });
    ui.invoke_refresh_directory();
}
