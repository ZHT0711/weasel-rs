//! Broker 后台部署、同步、停止与重启服务的操作。

use std::{
    io::Write,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    bindings::CREATE_NO_WINDOW,
    lifecycle::{Operation, completion_result, workflow_result},
    service_supervisor::{self, OperationServices},
};
use weasel_common::{
    data_lock::DataLock,
    deploy_protocol::wait_for_completion,
    logging::ComponentLogger,
    message::{ApplyStatus, apply_status::State as ApplyState},
    process::SingleInstance,
    rime_task::RimeTask,
    rpc::{default_renderer_pipe_name, default_server_control_pipe_name},
    user_error::UserError,
};

/// 是否已有部署、同步或重启操作正在进行或等待 UI 读取结果。
static BUSY: AtomicBool = AtomicBool::new(false);
/// 后台操作尚未被托盘线程读取的结果。
static RESULT: Mutex<Option<OperationOutcome>> = Mutex::new(None);
/// 最近一次设置应用请求的状态，供设置程序轮询关联结果。
static APPLY_STATUS: Mutex<ApplyStatus> = Mutex::new(ApplyStatus {
    stamp: 0,
    state: ApplyState::Idle as i32,
    message: String::new(),
});
/// 当前后台工作线程；broker 退出时必须等待其归还服务句柄。
static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

/// 可由任意 UI 展示的后台操作结果。
pub(crate) enum OperationOutcome {
    Success,
    /// 切换到尚未编译的目录后，由用户决定是否部署。
    OfferDeploy(PathBuf),
    Error(UserError),
}

impl OperationOutcome {
    fn error(message: impl Into<String>) -> Self {
        Self::Error(UserError::new(message))
    }

    fn user_error(error: UserError) -> Self {
        Self::Error(error)
    }
}

/// 返回当前是否有操作占用服务所有权或等待结果显示。
pub(crate) fn is_busy() -> bool {
    BUSY.load(Ordering::Acquire)
}

/// 返回是否有尚未被 UI 读取的操作结果。
pub(crate) fn has_result() -> bool {
    RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .is_some()
}

/// 取走操作结果并释放忙碌状态。
pub(crate) fn take_result() -> Option<OperationOutcome> {
    let result = RESULT
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if result.is_some() {
        BUSY.store(false, Ordering::Release);
    }
    result
}

/// 返回最近一次设置应用请求的状态快照。
pub(crate) fn apply_status() -> ApplyStatus {
    APPLY_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// 记录因已有其他操作占用锁而被拒绝的设置应用请求。
pub(crate) fn record_rejected_busy(stamp: isize) {
    if stamp != 0 {
        set_apply_status(
            stamp,
            ApplyState::RejectedBusy,
            "服务正在执行其他操作，请稍后再试。",
        );
    }
}

fn set_apply_status(stamp: isize, state: ApplyState, message: impl Into<String>) {
    *APPLY_STATUS
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = ApplyStatus {
        stamp: stamp as i64,
        state: state as i32,
        message: message.into(),
    };
}

fn record_apply_outcome(stamp: isize, outcome: &OperationOutcome) {
    match outcome {
        OperationOutcome::Success => set_apply_status(stamp, ApplyState::Succeeded, ""),
        OperationOutcome::OfferDeploy(_) => set_apply_status(stamp, ApplyState::OfferDeploy, ""),
        OperationOutcome::Error(error) => {
            set_apply_status(stamp, ApplyState::Failed, error.content())
        }
    }
}

/// 启动串行的后台工作线程。
///
/// `notify` 仅表示“结果可读取”，可安全地把通知转发到任意 UI 消息循环。并发请求会被忽略。
pub(crate) fn begin(operation: Operation, stamp: isize, notify: impl Fn() + Send + Sync + 'static) {
    let tracked_apply = operation == Operation::Restart && stamp != 0;
    if BUSY.swap(true, Ordering::AcqRel) {
        if tracked_apply {
            record_rejected_busy(stamp);
        }
        return;
    }
    if tracked_apply {
        set_apply_status(stamp, ApplyState::InProgress, "");
    }
    if let Some(previous) = WORKER.lock().unwrap().take()
        && previous.join().is_err()
    {
        service_supervisor::diagnostic("Previous broker operation worker panicked");
    }
    let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(notify);
    let worker_notify = Arc::clone(&notify);
    let started = thread::Builder::new()
        .name("weasel-operation".to_owned())
        .spawn(move || {
            let Some(mut services) = service_supervisor::acquire_for_operation(operation) else {
                let outcome = OperationOutcome::user_error(
                    UserError::new("后台服务状态不可用，无法执行当前操作。")
                        .with_hint("请稍后重试，或从托盘菜单退出并重新启动小狼毫RS。")
                        .with_detail("Broker service state is unavailable"),
                );
                if tracked_apply {
                    record_apply_outcome(stamp, &outcome);
                }
                *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(outcome);
                worker_notify();
                return;
            };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match operation {
                    Operation::RimeTask(task) => run_rime_task(&mut services, task),
                    Operation::Restart => restart_components(&mut services, stamp),
                    Operation::Stop => {
                        match stop_components(&mut services, "user stopped the service", false) {
                            Ok(()) => OperationOutcome::Success,
                            Err(error) => OperationOutcome::user_error(
                                UserError::new("无法停止算法服务。")
                                    .with_hint("请稍后重试，或从托盘菜单退出小狼毫RS。")
                                    .with_detail(error),
                            ),
                        }
                    }
                    _ => OperationOutcome::user_error(
                        UserError::new("不支持当前后台操作。")
                            .with_detail(format!("Unsupported broker operation: {operation:?}")),
                    ),
                }))
                .unwrap_or_else(|_| {
                    OperationOutcome::user_error(
                        UserError::new("后台操作发生异常，已恢复服务状态。")
                            .with_hint("请重试刚才的操作；如问题反复出现，请查看日志文件夹。")
                            .with_detail("Broker operation panicked; child ownership restored"),
                    )
                });
            if let OperationOutcome::Error(error) = &result {
                service_supervisor::diagnostic(&error.log_text());
            }
            let failed = matches!(result, OperationOutcome::Error(_));
            service_supervisor::restore_after_operation(operation, services, failed);
            if tracked_apply {
                record_apply_outcome(stamp, &result);
            }
            *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
            worker_notify();
        });
    match started {
        Ok(worker) => *WORKER.lock().unwrap() = Some(worker),
        Err(error) => {
            let outcome = OperationOutcome::user_error(
                UserError::new("无法启动后台操作。")
                    .with_hint("请稍后重试。")
                    .with_detail(error.to_string()),
            );
            if tracked_apply {
                record_apply_outcome(stamp, &outcome);
            }
            *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(outcome);
            notify();
        }
    }
}

/// 等待当前后台操作结束；用于 broker 退出收尾。
pub(crate) fn join() {
    if let Some(worker) = WORKER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        && worker.join().is_err()
    {
        service_supervisor::diagnostic("Operation worker panicked during shutdown");
    }
}

const TASK_TIMEOUT: Duration = Duration::from_secs(300);
const SERVER_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// 退出时只停止观察任务，进度 UI 可以继续运行。
async fn bounded_deployment<T>(
    future: impl std::future::Future<Output = std::io::Result<T>>,
    limit: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + limit;
    let mut future = std::pin::pin!(future);
    loop {
        if service_supervisor::is_stopping() {
            return Err("Broker 正在退出，任务进程将继续运行".into());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("等待任务结果超时，任务进程将继续运行".into());
        }
        if let Ok(result) =
            tokio::time::timeout(left.min(STOP_CHECK_INTERVAL), future.as_mut()).await
        {
            return result.map_err(|error| error.to_string());
        }
    }
}

fn run_rime_task(services: &mut OperationServices, task: RimeTask) -> OperationOutcome {
    match execute_rime_task(services, task) {
        Ok(()) => OperationOutcome::Success,
        Err(error) => OperationOutcome::user_error(
            UserError::new(format!("{}未能完成。", task.label()))
                .with_hint("请展开详细信息查看具体原因，或打开日志文件夹排查后重试。")
                .with_detail(error),
        ),
    }
}

/// 在停服前准备好运行环境。停服后，无论任务成败都要检查是否需要恢复。
fn execute_rime_task(services: &mut OperationServices, task: RimeTask) -> Result<(), String> {
    let component = format!("broker-{}", task.id());
    let mut log = ComponentLogger::for_paths(&services.paths, &component)
        .map_err(|error| format!("无法创建 {component} 日志：{error}"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("无法初始化 {component}：{error}"))?;
    if service_supervisor::is_stopping() {
        return Err("Broker 正在退出，已取消操作".into());
    }

    let start = Instant::now();
    let stopped = service_supervisor::shutdown_server(services);
    let stopped_at = Instant::now();
    let result = stopped.and_then(|()| {
        if service_supervisor::is_stopping() {
            return Err("Broker 正在退出，已取消操作".into());
        }
        runtime.block_on(run_worker(
            &services.paths.executable_directory,
            task,
            &mut log,
        ))
    });
    // Windows 上取消观察后，stdout 的阻塞读取仍可能在等 UI 写入。
    // 让它随管道关闭自行结束，避免销毁 runtime 时再次无限等待。
    runtime.shutdown_background();
    let finished_at = Instant::now();
    let restoration = restore_server(services);
    let _ = writeln!(
        log,
        "[broker] {task:?} stop_ms={} worker_ms={} restore_ms={} server_present={}",
        (stopped_at - start).as_millis(),
        (finished_at - stopped_at).as_millis(),
        finished_at.elapsed().as_millis(),
        services.server.is_some()
    );
    let outcome = workflow_result(task, result, restoration);
    if let Err(error) = &outcome {
        let _ = writeln!(log, "[broker] {task:?} failed: {error}");
    }
    let _ = log.flush();
    outcome
}

/// 启动带进度窗口的部署或同步进程，并按完成协议等待结果。
async fn run_worker(
    directory: &std::path::Path,
    task: RimeTask,
    log: &mut ComponentLogger,
) -> Result<(), String> {
    let argument = task.ui_argument();
    let mut child = tokio::process::Command::new(directory.join("weasel-server.exe"))
        .arg(argument)
        .env(
            weasel_common::service_owner::MAINTENANCE_BROKER_PID_ENV,
            std::process::id().to_string(),
        )
        .current_dir(directory)
        .creation_flags(CREATE_NO_WINDOW as u32)
        .kill_on_drop(false)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("无法启动 {argument}：{error}"))?;
    let _ = writeln!(log, "[broker] {task:?} started pid={:?}", child.id());
    observe_deployment(&mut child, log).await
}

async fn observe_deployment(
    child: &mut tokio::process::Child,
    log: &mut ComponentLogger,
) -> Result<(), String> {
    let mut stdout = child.stdout.take().ok_or("无法读取任务进程输出")?;
    let done =
        bounded_deployment(wait_for_completion(&mut stdout, |_| Ok(())), TASK_TIMEOUT).await?;
    // 进度窗口可继续显示结果，无需等待窗口关闭。
    let _ = writeln!(
        log,
        "[broker] received Complete success={} exit_code={:?}\n{}",
        done.success, done.exit_code, done.message
    );
    completion_result(done.success, done.exit_code, &done.message)
}

/// 部署或同步结束后等待数据操作进程释放 server 实例锁，并在需要时恢复普通 server。
///
/// 数据操作进程可能仍短暂持有 Rime 数据锁；锁未释放或重启失败时返回错误，由调用方
/// 决定如何向用户报告，监控器随后会按退避策略继续尝试拉起 server。
fn restore_server(services: &mut OperationServices) -> Result<(), String> {
    if services.server.is_some() || !services.keeps_running {
        return Ok(());
    }
    let deadline = Instant::now() + SERVER_LOCK_TIMEOUT;
    loop {
        if service_supervisor::is_stopping() {
            return Ok(());
        }
        match SingleInstance::acquire("server") {
            Ok(guard) => {
                drop(guard);
                break;
            }
            Err(weasel_common::process::SingleInstanceError::AlreadyRunning) => {
                if Instant::now() >= deadline {
                    return Err("等待 Server 实例锁释放超时，稍后将自动重试".into());
                }
                thread::sleep(
                    STOP_CHECK_INTERVAL.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
            Err(lock_error) => {
                return Err(format!("无法确认数据操作进程已释放数据：{lock_error}"));
            }
        }
    }
    // 等锁期间可能收到退出请求，即使锁刚刚释放也不应再次启动服务。
    if service_supervisor::is_stopping() {
        return Ok(());
    }
    match service_supervisor::start_child(
        &services.paths.executable_directory,
        "weasel-server.exe",
        &[],
    ) {
        Ok(mut child) => {
            service_supervisor::diagnostic(&format!("ordinary server spawned pid={}", child.id()));
            let ready = service_supervisor::wait_for_server(&mut child);
            match &ready {
                Ok(()) => service_supervisor::diagnostic("ordinary server answered readiness ping"),
                Err(error) => service_supervisor::diagnostic(error),
            }
            services.server = Some(child);
            ready
        }
        Err(error) => Err(format!("无法重新启动 Server：{error}")),
    }
}

/// 先关闭持有 Rime 数据锁的 Server。只切换方案时可保留 Renderer。
fn stop_components(
    services: &mut OperationServices,
    reason: &str,
    keep_renderer: bool,
) -> Result<(), String> {
    service_supervisor::shutdown_component(
        &mut services.server,
        default_server_control_pipe_name(),
        reason,
    )
    .map_err(|error| format!("无法停止 server：{error}"))?;
    if keep_renderer {
        return Ok(());
    }
    service_supervisor::shutdown_component(
        &mut services.renderer,
        default_renderer_pipe_name(),
        reason,
    )
    .map_err(|error| format!("无法停止 renderer：{error}"))
}

/// 应用配置。仅方案目录改变时，Renderer 通过原有的断线清理机制接纳新 Server。
fn restart_components(services: &mut OperationServices, stamp: isize) -> OperationOutcome {
    let mut settings_warnings = Vec::new();
    let settings = crate::settings::load(&services.paths, |warning| {
        service_supervisor::diagnostic(&warning);
        settings_warnings.push(warning);
    });
    if !settings_warnings.is_empty() {
        return OperationOutcome::user_error(
            UserError::new("未应用设置，配置文件存在错误。")
                .with_hint("请检查 weasel.custom.json 后重试。")
                .with_detail(settings_warnings.join("\n")),
        );
    }
    if stamp != 0 && settings.apply_stamp() != stamp {
        return OperationOutcome::error(
            "配置已发生变化，未应用本次修改。请重新打开设置并确认目录。",
        );
    }
    // 在原服务仍可用时检查目标。只发布这次检查过的快照，不再二次读盘。
    let previous = services.settings.snapshot();
    let default = &services.paths.user_data;
    let current = previous.user_data_dir().unwrap_or(default);
    let target = match settings.checked_user_data_dir() {
        Ok(dir) => dir.unwrap_or(default),
        Err(error) => return OperationOutcome::error(format!("未切换用户方案文件夹。{error}")),
    };
    let switching = match DataLock::check_switch(current, target) {
        Ok(changed) => changed,
        Err(error) => {
            return OperationOutcome::error(format!(
                "未切换用户方案文件夹。{error}\n新路径已保存。请检查路径或关闭占用它的实例，再点击“保存并应用”。"
            ));
        }
    };
    let new_directory =
        (switching || services.resume == Some(Operation::Failed)).then(|| target.to_owned());
    let previous_state = services.resume.take();
    let keep_renderer = switching
        && previous_state == Some(Operation::Idle)
        && previous.matches_except_user_data_dir(&settings)
        && services
            .renderer
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
    if let Err(error) = stop_components(services, "broker requested restart", keep_renderer) {
        if switching {
            // 快照尚未变更，原来运行中的组件仍由监控器接管。
            services.resume = previous_state;
        }
        return OperationOutcome::user_error(
            UserError::new("已取消重启，无法停止正在运行的服务组件。")
                .with_hint("请稍后重试。")
                .with_detail(error),
        );
    }

    // renderer 启动时会立即查询主题，因此必须先同步发布新设置。
    services.notifications.reset();
    services.settings.replace(settings);

    if let Err(error) = start_components(services) {
        if !switching {
            return OperationOutcome::user_error(
                UserError::new("重启服务时出现异常。")
                    .with_hint("请展开详细信息查看具体原因，或检查日志后重试。")
                    .with_detail(error),
            );
        }
        // 预检查到 Server 真正取得锁之间，目标可能离线或被另一个进程占用。
        services.settings.replace(previous);
        let mut message = format!("未能启用新的用户方案文件夹。\n{error}");
        services.resume = previous_state;
        if previous_state == Some(Operation::Idle) && !service_supervisor::is_stopping() {
            if services.server.is_none() && services.renderer.is_none() {
                match start_components(services) {
                    Ok(()) => {
                        message.push_str("\n已恢复原目录和服务。");
                    }
                    Err(reason) => {
                        message.push_str(&format!("\n原服务尚未恢复，将自动重试。{reason}"))
                    }
                }
            } else {
                // 仍在退出的组件交还监控器，按原运行状态恢复缺失的组件。
                message.push_str("\n已恢复原目录，正在等待服务恢复。");
            }
        }
        message.push_str("\n新路径已保存。请检查目录后重试，或改选原目录并保存。");
        return OperationOutcome::error(message);
    }
    if let Some(path) = new_directory
        && !path.join("build/default.yaml").is_file()
    {
        return OperationOutcome::OfferDeploy(path);
    }
    OperationOutcome::Success
}

/// 优先复用仍在运行的 Renderer。任一组件未就绪时，先释放已启动的组件再返回。
fn start_components(services: &mut OperationServices) -> Result<(), String> {
    let mut errors = Vec::new();
    if services
        .renderer
        .as_mut()
        .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
    {
        services.renderer = None;
    }
    if services.renderer.is_none() && !service_supervisor::is_stopping() {
        match service_supervisor::start_child(
            &services.paths.executable_directory,
            "weasel-renderer.exe",
            &[],
        ) {
            Ok(child) => services.renderer = Some(child),
            Err(error) => errors.push(format!("无法启动 renderer：{error}")),
        }
    }
    if errors.is_empty() && services.server.is_none() && !service_supervisor::is_stopping() {
        match service_supervisor::start_child(
            &services.paths.executable_directory,
            "weasel-server.exe",
            &[],
        ) {
            Ok(mut child) => {
                if let Err(error) = service_supervisor::wait_for_server(&mut child) {
                    errors.push(error);
                }
                services.server = Some(child);
            }
            Err(error) => errors.push(format!("无法启动 server：{error}")),
        }
    }
    if errors.is_empty() && services.renderer.is_some() && services.server.is_some() {
        return Ok(());
    }
    if errors.is_empty() {
        errors.push("服务启动已取消。".into());
    }

    // 重启拥有两个句柄；部分恢复失败时关闭已经启动的另一方，避免留下半初始化体系。
    for (child, pipe) in [
        (&mut services.server, default_server_control_pipe_name()),
        (&mut services.renderer, default_renderer_pipe_name()),
    ] {
        if let Err(error) = service_supervisor::shutdown_component(child, pipe, "restart rollback")
        {
            errors.push(error);
        }
    }
    Err(errors.join("\n"))
}

#[cfg(test)]
#[path = "../tests/unit/operations.rs"]
mod tests;
