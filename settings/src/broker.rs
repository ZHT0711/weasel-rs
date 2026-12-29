//! 操作沿用菜单入口。运行目录和应用状态通过只读 RPC 查询，不从设置草稿推断。
use crate::{SettingsWindow, bindings::*};
use slint::{
    ComponentHandle,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use std::time::Duration;
use weasel_common::{
    command_menu,
    message::{
        ApplyStatus, PeerRole, QueryApplyStatus, QueryUserDirectory, UserDirectory,
        apply_status::State as ApplyState, envelope::Payload, user_directory::State,
    },
    rpc::{RpcClient, try_default_broker_pipe_name},
    settings::parse_user_data_dir,
};

enum PollCommand {
    RefreshDirectory,
    TrackApply { stamp: i64, suffix: Option<String> },
}

/// 向后台轮询线程发送目录刷新或应用状态跟踪请求的轻量句柄。
#[derive(Clone)]
pub struct Handle {
    tx: async_channel::Sender<PollCommand>,
}

/// 仅供 [`install`] 消费的轮询命令接收端。
pub struct Receiver(async_channel::Receiver<PollCommand>);

/// 创建一对用于连接保存逻辑与后台轮询线程的通道端点。
pub fn channel() -> (Handle, Receiver) {
    let (tx, rx) = async_channel::bounded(8);
    (Handle { tx }, Receiver(rx))
}

impl Handle {
    pub fn refresh_directory(&self) {
        let _ = self.tx.try_send(PollCommand::RefreshDirectory);
    }

    pub fn track_apply(&self, stamp: isize, suffix: Option<String>) -> bool {
        self.tx
            .try_send(PollCommand::TrackApply {
                stamp: stamp as i64,
                suffix,
            })
            .is_ok()
    }
}

struct ApplyTracker {
    stamp: i64,
    deadline: tokio::time::Instant,
    suffix: Option<String>,
}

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

async fn query_broker(query_apply: bool) -> (Option<UserDirectory>, Option<ApplyStatus>) {
    const LIMIT: Duration = Duration::from_secs(1);
    let Some(hwnd) = window() else {
        return (None, None);
    };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let Ok(pipe) = try_default_broker_pipe_name() else {
        return (None, None);
    };
    tokio::time::timeout(LIMIT, async {
        let Ok(client) = RpcClient::connect_as_with_timeout(pipe, PeerRole::Settings, LIMIT).await
        else {
            return (None, None);
        };
        if pid == 0 || pid != client.server_pid() {
            return (None, None);
        }
        let apply = if query_apply {
            match client
                .request(Payload::QueryApplyStatus(QueryApplyStatus {}))
                .await
                .ok()
                .and_then(|reply| reply.payload)
            {
                Some(Payload::ApplyStatus(status)) => Some(status),
                _ => None,
            }
        } else {
            None
        };
        let directory = match client
            .request(Payload::QueryUserDirectory(QueryUserDirectory {}))
            .await
            .ok()
            .and_then(|reply| reply.payload)
        {
            Some(Payload::UserDirectory(status)) => Some(status),
            _ => None,
        };
        (directory, apply)
    })
    .await
    .unwrap_or((None, None))
}

fn with_suffix(message: &str, suffix: Option<&str>) -> String {
    match suffix {
        Some(extra) if !extra.is_empty() => format!("{message}\n{extra}"),
        _ => message.to_owned(),
    }
}

fn evaluate_apply_status(
    stamp: i64,
    status: Option<&ApplyStatus>,
    timed_out: bool,
    suffix: Option<&str>,
) -> Option<String> {
    if let Some(status) = status
        && status.stamp == stamp
    {
        match status.state() {
            ApplyState::Succeeded => return Some(with_suffix("设置已应用。", suffix)),
            ApplyState::OfferDeploy => {
                return Some(with_suffix(
                    "已切换用户方案文件夹，请在托盘提示中确认是否部署 Rime。",
                    suffix,
                ));
            }
            ApplyState::Failed => {
                let base = if status.message.is_empty() {
                    "应用设置失败。".to_owned()
                } else {
                    format!("应用设置失败：{}", status.message)
                };
                return Some(with_suffix(&base, suffix));
            }
            ApplyState::RejectedBusy => {
                let base = if status.message.is_empty() {
                    "服务正在执行其他操作，请稍后再试。".to_owned()
                } else {
                    status.message.clone()
                };
                return Some(with_suffix(&base, suffix));
            }
            ApplyState::Idle | ApplyState::InProgress => {}
        }
    }
    if timed_out {
        return Some(with_suffix(
            "等待应用结果超时，服务可能已停止或无响应。请检查状态后重试。",
            suffix,
        ));
    }
    None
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
pub fn install(ui: &SettingsWindow, handle: Handle, receiver: Receiver) {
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
    let rx = receiver.0;
    let weak = ui.as_weak();
    let worker = std::thread::Builder::new()
        .name("settings-directory".into())
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    ui.set_applying(false);
                    display(&ui, UserDirectory::default());
                });
                return;
            };
            runtime.block_on(async {
                const FIRST_APPLY_CHECK: Duration = Duration::from_millis(100);
                const RETRY: Duration = Duration::from_millis(250);
                const MAX_WAIT: Duration = Duration::from_secs(45);
                let mut active_apply: Option<ApplyTracker> = None;
                while let Ok(command) = rx.recv().await {
                    let mut directory_deadline = tokio::time::Instant::now() + MAX_WAIT;
                    if let PollCommand::TrackApply { stamp, suffix } = command {
                        active_apply = Some(ApplyTracker {
                            stamp,
                            deadline: tokio::time::Instant::now() + MAX_WAIT,
                            suffix,
                        });
                        tokio::time::sleep(FIRST_APPLY_CHECK).await;
                    }
                    loop {
                        while let Ok(pending) = rx.try_recv() {
                            match pending {
                                PollCommand::TrackApply { stamp, suffix } => {
                                    active_apply = Some(ApplyTracker {
                                        stamp,
                                        deadline: tokio::time::Instant::now() + MAX_WAIT,
                                        suffix,
                                    });
                                    directory_deadline = tokio::time::Instant::now() + MAX_WAIT;
                                }
                                PollCommand::RefreshDirectory => {
                                    directory_deadline = tokio::time::Instant::now() + MAX_WAIT;
                                }
                            }
                        }
                        let (directory, apply_status) = query_broker(active_apply.is_some()).await;
                        let now = tokio::time::Instant::now();
                        let mut directory = directory.unwrap_or_default();
                        if now >= directory_deadline && directory.state() == State::Busy {
                            directory = UserDirectory::default();
                        }
                        let busy = directory.state() == State::Busy;
                        let finished_apply = active_apply.as_ref().and_then(|tracker| {
                            evaluate_apply_status(
                                tracker.stamp,
                                apply_status.as_ref(),
                                now >= tracker.deadline,
                                tracker.suffix.as_deref(),
                            )
                        });
                        if finished_apply.is_some() {
                            active_apply = None;
                        }
                        if weak
                            .upgrade_in_event_loop(move |ui| {
                                display(&ui, directory);
                                if let Some(message) = finished_apply {
                                    ui.set_applying(false);
                                    ui.set_status(message.into());
                                }
                            })
                            .is_err()
                        {
                            return;
                        }
                        if active_apply.is_none() && (!busy || !rx.is_empty() || rx.is_closed()) {
                            break;
                        }
                        tokio::select! {
                            _ = tokio::time::sleep(RETRY) => {}
                            next = rx.recv() => {
                                match next {
                                    Ok(PollCommand::TrackApply { stamp, suffix }) => {
                                        active_apply = Some(ApplyTracker {
                                            stamp,
                                            deadline: tokio::time::Instant::now() + MAX_WAIT,
                                            suffix,
                                        });
                                        directory_deadline = tokio::time::Instant::now() + MAX_WAIT;
                                        tokio::time::sleep(FIRST_APPLY_CHECK).await;
                                    }
                                    Ok(PollCommand::RefreshDirectory) => {
                                        directory_deadline = tokio::time::Instant::now() + MAX_WAIT;
                                    }
                                    Err(_) => return,
                                }
                            }
                        }
                    }
                }
            });
        });
    if worker.is_err() {
        ui.set_applying(false);
        display(ui, UserDirectory::default());
        return;
    }
    ui.on_refresh_directory(move || {
        handle.refresh_directory();
    });
    ui.invoke_refresh_directory();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_status_evaluation_correlates_stamp_and_formats_outcomes() {
        let stale = ApplyStatus {
            stamp: 10,
            state: ApplyState::Succeeded as i32,
            message: String::new(),
        };
        assert_eq!(evaluate_apply_status(20, Some(&stale), false, None), None);

        let running = ApplyStatus {
            stamp: 20,
            state: ApplyState::InProgress as i32,
            message: String::new(),
        };
        assert_eq!(evaluate_apply_status(20, Some(&running), false, None), None);

        let succeeded = ApplyStatus {
            stamp: 20,
            state: ApplyState::Succeeded as i32,
            message: String::new(),
        };
        assert_eq!(
            evaluate_apply_status(20, Some(&succeeded), false, Some("更新提示")).as_deref(),
            Some("设置已应用。\n更新提示")
        );

        let offer_deploy = ApplyStatus {
            stamp: 20,
            state: ApplyState::OfferDeploy as i32,
            message: String::new(),
        };
        assert!(
            evaluate_apply_status(20, Some(&offer_deploy), false, None)
                .unwrap()
                .contains("部署 Rime")
        );

        let failed = ApplyStatus {
            stamp: 20,
            state: ApplyState::Failed as i32,
            message: "目录被占用".into(),
        };
        assert_eq!(
            evaluate_apply_status(20, Some(&failed), false, None).as_deref(),
            Some("应用设置失败：目录被占用")
        );

        let busy = ApplyStatus {
            stamp: 20,
            state: ApplyState::RejectedBusy as i32,
            message: "正在部署".into(),
        };
        assert_eq!(
            evaluate_apply_status(20, Some(&busy), false, None).as_deref(),
            Some("正在部署")
        );

        assert!(
            evaluate_apply_status(20, None, true, None)
                .unwrap()
                .contains("超时")
        );
    }
}
