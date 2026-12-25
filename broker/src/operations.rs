//! Broker 后台维护、停止与重启服务的操作。

use std::{
    io::Write,
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    bindings::CREATE_NO_WINDOW,
    lifecycle::{Maintenance, Operation, completion_result, workflow_result},
    service_supervisor::{self, OperationServices},
};
use weasel_common::{
    deploy_protocol::wait_for_completion,
    logging::ComponentLogger,
    process::SingleInstance,
    rpc::{default_pipe_name, default_renderer_pipe_name},
};

/// 是否已有后台操作正在进行或等待 UI 读取结果。
static BUSY: AtomicBool = AtomicBool::new(false);
/// 后台操作尚未被托盘线程读取的结果。
static RESULT: Mutex<Option<OperationOutcome>> = Mutex::new(None);
/// 当前后台工作线程；broker 退出时必须等待其归还服务句柄。
static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

/// 可由任意 UI 展示的后台操作结果。
pub(crate) struct OperationOutcome {
    /// 空字符串表示操作成功且无需提示。
    pub(crate) message: String,
    /// 是否应按错误结果呈现。
    pub(crate) failed: bool,
}

impl OperationOutcome {
    fn success() -> Self {
        Self {
            message: String::new(),
            failed: false,
        }
    }

    /// 操作成功且需要向用户展示结果。
    fn completed(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            failed: false,
        }
    }

    fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            failed: true,
        }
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

/// 启动串行的后台工作线程。
///
/// `notify` 仅表示“结果可读取”，可安全地把通知转发到任意 UI 消息循环。并发请求会被忽略。
pub(crate) fn begin(operation: Operation, notify: impl Fn() + Send + Sync + 'static) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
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
                *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(
                    OperationOutcome::error("Broker service state is unavailable"),
                );
                worker_notify();
                return;
            };
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match operation {
                    Operation::Maintenance(task) => maintain(&mut services, task),
                    Operation::Restart => restart_components(&mut services),
                    Operation::Stop => {
                        match stop_components(&mut services, "user stopped the service") {
                            Ok(()) => OperationOutcome::success(),
                            Err(error) => OperationOutcome::error(error),
                        }
                    }
                    _ => OperationOutcome::error("Unsupported broker operation"),
                }))
                .unwrap_or_else(|_| {
                    OperationOutcome::error("Broker operation panicked; child ownership restored")
                });
            if result.failed {
                service_supervisor::diagnostic(&result.message);
            }
            let failed = result.failed;
            service_supervisor::restore_after_operation(operation, services, failed);
            *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(result);
            worker_notify();
        });
    match started {
        Ok(worker) => *WORKER.lock().unwrap() = Some(worker),
        Err(error) => {
            *RESULT.lock().unwrap_or_else(|error| error.into_inner()) = Some(
                OperationOutcome::error(format!("无法启动后台操作：{error}")),
            );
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

const DEPLOY_TIMEOUT: Duration = Duration::from_secs(300);
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);
const SERVER_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const SYNC_REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// 退出时只停止观察部署，部署 UI 可以继续运行。
async fn bounded_deployment<T>(
    future: impl std::future::Future<Output = std::io::Result<T>>,
    limit: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + limit;
    let mut future = std::pin::pin!(future);
    loop {
        if service_supervisor::is_stopping() {
            return Err("Broker 正在退出，部署进程将继续运行".into());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("等待部署结果超时，部署进程将继续运行".into());
        }
        if let Ok(result) =
            tokio::time::timeout(left.min(STOP_CHECK_INTERVAL), future.as_mut()).await
        {
            return result.map_err(|error| error.to_string());
        }
    }
}

fn maintain(services: &mut OperationServices, task: Maintenance) -> OperationOutcome {
    match run_maintenance(services, task) {
        Ok(()) if task == Maintenance::Sync => OperationOutcome::completed("用户数据已同步。"),
        Ok(()) => OperationOutcome::success(),
        Err(error) => OperationOutcome::error(error),
    }
}

/// 在停服前准备好运行环境。停服后，无论任务成败都要检查是否需要恢复。
fn run_maintenance(services: &mut OperationServices, task: Maintenance) -> Result<(), String> {
    let component = match task {
        Maintenance::Deploy => "broker-deploy",
        Maintenance::Sync => "broker-sync",
    };
    let mut log = ComponentLogger::for_paths(&services.paths, component)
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
    // Windows 上取消部署观察后，stdout 的阻塞读取仍可能在等 UI 写入。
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

/// 部署 UI 按协议报告完成，同步进程则必须退出。
async fn run_worker(
    directory: &std::path::Path,
    task: Maintenance,
    log: &mut ComponentLogger,
) -> Result<(), String> {
    let (argument, stdout) = match task {
        Maintenance::Deploy => ("--deploy-ui", Stdio::piped()),
        Maintenance::Sync => ("--sync", Stdio::null()),
    };
    // 由 Broker 直接重定向标准流，确保同步进程句柄对应实际持锁者。
    let mut child = tokio::process::Command::new(directory.join("weasel-server.exe"))
        .arg(argument)
        .current_dir(directory)
        .creation_flags(CREATE_NO_WINDOW as u32)
        .kill_on_drop(task == Maintenance::Sync)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("无法启动 {argument}：{error}"))?;
    let _ = writeln!(log, "[broker] {task:?} started pid={:?}", child.id());
    match task {
        Maintenance::Deploy => observe_deployment(&mut child, log).await,
        Maintenance::Sync => {
            let status = wait_for_sync(&mut child, SYNC_TIMEOUT).await?;
            let _ = writeln!(log, "[broker] sync exited with {status}");
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "同步进程异常退出（{status}），请查看 sync 和 broker-sync 日志。"
                ))
            }
        }
    }
}

async fn observe_deployment(
    child: &mut tokio::process::Child,
    log: &mut ComponentLogger,
) -> Result<(), String> {
    let mut stdout = child.stdout.take().ok_or("无法读取部署进程输出")?;
    let done =
        bounded_deployment(wait_for_completion(&mut stdout, |_| Ok(())), DEPLOY_TIMEOUT).await?;
    // 部署 UI 可继续显示结果窗口，无需等待窗口关闭。
    let _ = writeln!(
        log,
        "[broker] received Complete success={} exit_code={:?}\n{}",
        done.success, done.exit_code, done.message
    );
    completion_result(done.success, done.exit_code, &done.message)
}

/// librime 复制配置时无法安全取消，正常退出仍使用同步原有的截止时间。
/// 只有到达上限或等待失败才终止进程，限时确认退出后再恢复服务。
async fn wait_for_sync(
    child: &mut tokio::process::Child,
    limit: Duration,
) -> Result<ExitStatus, String> {
    let reason = match tokio::time::timeout(limit, child.wait()).await {
        Ok(Ok(status)) => return Ok(status),
        Ok(Err(error)) => format!("等待同步进程失败：{error}"),
        Err(_) => format!("同步超过 {} 秒", limit.as_secs()),
    };
    // 任务可能恰好在截止时刻完成。
    if let Ok(Some(status)) = child.try_wait() {
        return Ok(status);
    }
    match tokio::time::timeout(SYNC_REAP_TIMEOUT, child.kill()).await {
        Ok(Ok(())) => Err(format!(
            "{reason}，已终止同步进程。备份可能不完整，请重新同步。"
        )),
        Ok(Err(error)) => Err(format!("{reason}，终止同步进程失败：{error}")),
        Err(_) => Err(format!("{reason}，等待同步进程退出超时")),
    }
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

/// 依次请求停止 server 与 renderer。
fn stop_components(services: &mut OperationServices, reason: &str) -> Result<(), String> {
    service_supervisor::shutdown_component(&mut services.server, default_pipe_name(), reason)
        .map_err(|error| format!("无法停止 server：{error}"))?;
    service_supervisor::shutdown_component(
        &mut services.renderer,
        default_renderer_pipe_name(),
        reason,
    )
    .map_err(|error| format!("无法停止 renderer：{error}"))
}

/// 停止并重新启动两项服务，同时刷新设置和通知状态。
fn restart_components(services: &mut OperationServices) -> OperationOutcome {
    let mut errors = Vec::new();
    if let Err(error) = stop_components(services, "broker requested restart") {
        return OperationOutcome::error(format!("已取消重启：{error}"));
    }

    // renderer 启动时会立即查询主题，因此必须先同步发布新设置。
    services.notifications.reset();
    let mut settings_warnings = Vec::new();
    let settings = crate::settings::load(&services.paths, |warning| {
        service_supervisor::diagnostic(&warning);
        settings_warnings.push(warning);
    });
    services.settings.replace(settings);
    services
        .notifications
        .report_settings_errors(&settings_warnings);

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
    if errors.is_empty() {
        return OperationOutcome::success();
    }

    // 重启拥有两个句柄；部分恢复失败时关闭已经启动的另一方，避免留下半初始化体系。
    for (child, pipe) in [
        (&mut services.server, default_pipe_name()),
        (&mut services.renderer, default_renderer_pipe_name()),
    ] {
        if let Err(error) = service_supervisor::shutdown_component(child, pipe, "restart rollback")
        {
            errors.push(error);
        }
    }
    OperationOutcome::error(format!("重启流程异常：\n{}", errors.join("\n")))
}

#[cfg(test)]
#[path = "../tests/unit/operations.rs"]
mod tests;
