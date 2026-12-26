//! Broker 后台部署、停止与重启服务的操作。

use std::{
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
    logging::ComponentLogger,
    process::SingleInstance,
    rpc::{default_pipe_name, default_renderer_pipe_name},
};

/// 是否已有部署或重启操作正在进行或等待 UI 读取结果。
static BUSY: AtomicBool = AtomicBool::new(false);
/// 后台操作尚未被托盘线程读取的结果。
static RESULT: Mutex<Option<OperationOutcome>> = Mutex::new(None);
/// 当前后台工作线程；broker 退出时必须等待其归还服务句柄。
static WORKER: Mutex<Option<thread::JoinHandle<()>>> = Mutex::new(None);

/// 可由任意 UI 展示的后台操作结果。
pub(crate) enum OperationOutcome {
    Success,
    /// 切换到尚未编译的目录后，由用户决定是否部署。
    OfferDeploy(PathBuf),
    Error(String),
}

impl OperationOutcome {
    fn error(message: impl Into<String>) -> Self {
        Self::Error(message.into())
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
pub(crate) fn begin(operation: Operation, stamp: isize, notify: impl Fn() + Send + Sync + 'static) {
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
                    Operation::Deploy => deploy(&mut services),
                    Operation::Restart => restart_components(&mut services, stamp),
                    Operation::Stop => {
                        match stop_components(&mut services, "user stopped the service", false) {
                            Ok(()) => OperationOutcome::Success,
                            Err(error) => OperationOutcome::error(error),
                        }
                    }
                    _ => OperationOutcome::error("Unsupported broker operation"),
                }))
                .unwrap_or_else(|_| {
                    OperationOutcome::error("Broker operation panicked; child ownership restored")
                });
            if let OperationOutcome::Error(message) = &result {
                service_supervisor::diagnostic(message);
            }
            let failed = matches!(result, OperationOutcome::Error(_));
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

/// 在截止时间内观察异步操作，并定期检查 broker 是否正在退出。
async fn bounded_operation<T>(
    future: impl std::future::Future<Output = Result<T, String>>,
    limit: Duration,
) -> Result<T, String> {
    let deadline = Instant::now() + limit;
    let mut future = std::pin::pin!(future);
    loop {
        if service_supervisor::is_stopping() {
            return Err("broker shutdown interrupted deployment observation; deployment process left running".into());
        }
        if Instant::now() >= deadline {
            return Err("deployment observation timed out; deployment process left running".into());
        }
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(100), future.as_mut()).await
        {
            return result;
        }
    }
}

/// 执行部署 UI 工作流，并在部署方释放数据后恢复普通 server。
fn deploy(services: &mut OperationServices) -> OperationOutcome {
    let result = (|| -> Result<(), String> {
        service_supervisor::shutdown_server(services)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(async {
            use std::io::Write;
            use weasel_common::deploy_protocol::wait_for_completion;

            let mut log = ComponentLogger::for_paths(&services.paths, "broker-deploy")
                .map_err(|error| error.to_string())?;
            let mut child = tokio::process::Command::new(
                services
                    .paths
                    .executable_directory
                    .join("weasel-server.exe"),
            )
            .arg("--deploy-ui")
            .env(
                weasel_common::deploy_protocol::BROKER_PID_ENV,
                std::process::id().to_string(),
            )
            .current_dir(&services.paths.executable_directory)
            .creation_flags(CREATE_NO_WINDOW as u32)
            .kill_on_drop(false)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("could not start deployment UI: {error}"))?;
            let _ = writeln!(log, "[broker] deployment UI started pid={:?}", child.id());
            let mut stdout = child.stdout.take().unwrap();
            let result = bounded_operation(
                async {
                    let done = wait_for_completion(&mut stdout, |_| Ok(()))
                        .await
                        .map_err(|error| error.to_string())?;
                    let _ = writeln!(
                        log,
                        "\n[broker] received Complete success={} exit_code={:?}; detaching UI",
                        done.success, done.exit_code
                    );
                    log.write_all(format!("\n{}\n", done.message).as_bytes())
                        .map_err(|error| error.to_string())?;
                    completion_result(done.success, done.exit_code, &done.message)
                },
                Duration::from_secs(300),
            )
            .await;
            let _ = log.flush();
            // 完成协议到达后部署 UI 仍可显示结果窗口，不需要等待它退出。
            drop(child);
            result
        })?;
        Ok(())
    })();

    let mut restoration = Ok(());
    if services.server.is_none() && services.keeps_running {
        // 部署 UI 崩溃后，其工作线程仍可能短暂持有 Rime 数据锁。
        if !service_supervisor::is_stopping() {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match SingleInstance::acquire("server") {
                    Ok(guard) => {
                        drop(guard);
                        break;
                    }
                    Err(weasel_common::process::SingleInstanceError::AlreadyRunning) => {
                        if service_supervisor::is_stopping() || Instant::now() >= deadline {
                            let error = workflow_result(
                                result,
                                Err(
                                    "server instance lock remained busy; automatic retry deferred"
                                        .into(),
                                ),
                            )
                            .unwrap_err();
                            service_supervisor::diagnostic(&error);
                            return OperationOutcome::error(error);
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                    Err(lock_error) => {
                        let error = workflow_result(
                            result,
                            Err(format!("无法确认部署进程已释放数据：{lock_error}")),
                        )
                        .unwrap_err();
                        service_supervisor::diagnostic(&error);
                        return OperationOutcome::error(error);
                    }
                }
            }
        }
        if service_supervisor::is_stopping() {
            let error =
                workflow_result(result, Err("restoration skipped: broker is exiting".into()))
                    .unwrap_err();
            service_supervisor::diagnostic(&error);
            return OperationOutcome::error(error);
        }
        match service_supervisor::start_child(
            &services.paths.executable_directory,
            "weasel-server.exe",
            &[],
        ) {
            Ok(mut child) => {
                service_supervisor::diagnostic(&format!(
                    "ordinary server spawned pid={}",
                    child.id()
                ));
                match service_supervisor::wait_for_server(&mut child) {
                    Ok(()) => {
                        service_supervisor::diagnostic("ordinary server answered readiness ping")
                    }
                    Err(error) => {
                        service_supervisor::diagnostic(&error);
                        restoration = Err(error);
                    }
                }
                services.server = Some(child);
            }
            Err(error) => restoration = Err(format!("server restart failed: {error}")),
        }
    }
    match workflow_result(result, restoration) {
        Err(error) => {
            service_supervisor::diagnostic(&format!("deployment workflow failed: {error}"));
            OperationOutcome::error(format!("部署流程异常：\n{error}"))
        }
        Ok(()) => OperationOutcome::Success,
    }
}

/// 先关闭持有 Rime 数据锁的 Server。只切换方案时可保留 Renderer。
fn stop_components(
    services: &mut OperationServices,
    reason: &str,
    keep_renderer: bool,
) -> Result<(), String> {
    service_supervisor::shutdown_component(&mut services.server, default_pipe_name(), reason)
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
        return OperationOutcome::error(format!(
            "未应用设置。配置文件读取失败，请检查后重试。\n{}",
            settings_warnings.join("\n")
        ));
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
        return OperationOutcome::error(format!("已取消重启：{error}"));
    }

    // renderer 启动时会立即查询主题，因此必须先同步发布新设置。
    services.notifications.reset();
    services.settings.replace(settings);

    if let Err(error) = start_components(services) {
        if !switching {
            return OperationOutcome::error(format!("重启流程异常：\n{error}"));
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
        (&mut services.server, default_pipe_name()),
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
