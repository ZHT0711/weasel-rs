//! 解析互斥的 Server 启动模式，处理独立数据操作和 CLI 静默包装。
use std::{
    ffi::OsString,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};
use weasel_common::{
    data_lock::DataLock,
    process::{RuntimePaths, SingleInstance},
    rime_task::RimeTask,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Serve,
    TaskUi(RimeTask),
    Task(RimeTask),
    Silent(RimeTask),
}

impl Mode {
    pub(super) fn parse(args: &[OsString]) -> Option<Self> {
        let (mode, silent) = match args {
            [] => return Some(Self::Serve),
            [arg] => {
                if let Some(task) = RimeTask::ALL
                    .into_iter()
                    .find(|task| arg == task.ui_argument())
                {
                    return Some(Self::TaskUi(task));
                }
                (arg, false)
            }
            [arg, flag] | [flag, arg] if flag == "--silent" => (arg, true),
            _ => return None,
        };
        let task = RimeTask::ALL
            .into_iter()
            .find(|task| mode == task.argument())?;
        Some(if silent {
            Self::Silent(task)
        } else {
            Self::Task(task)
        })
    }
}

/// 在 CRT 初始化之前重定向原生库的输出，子进程不再接收 --silent。
pub(super) fn run_silent(task: RimeTask) -> std::io::Result<()> {
    let exit = status(Command::new(std::env::current_exe()?).arg(task.argument()))?;
    if exit.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(exit.to_string()))
    }
}

pub(super) fn run_task(task: RimeTask, paths: RuntimePaths) -> Result<(), String> {
    let component = task.id();
    // 静默子进程没有 stderr，获取锁之前就要准备好诊断日志。
    crate::init_logging(&paths, component)?;
    let result = std::thread::Builder::new()
        .name(format!("rime-{component}"))
        .spawn(move || execute_task(task, &paths))
        .map_err(|error| error.to_string())
        .and_then(|worker| {
            worker
                .join()
                .unwrap_or_else(|_| Err(format!("{} thread panicked", task.id())))
        });
    match &result {
        Ok(()) => tracing::info!(component, "Rime data operation completed"),
        Err(error) => tracing::error!(component, %error, "Rime data operation failed"),
    }
    result
}

fn execute_task(task: RimeTask, paths: &RuntimePaths) -> Result<(), String> {
    use crate::librime::Librime;
    paths.ensure().map_err(|error| error.to_string())?;
    let _instance = SingleInstance::acquire("server").map_err(|error| error.to_string())?;
    let _data_lock = DataLock::acquire(&paths.user_data)?;
    let base = &paths.executable_directory;
    match task {
        RimeTask::Deploy => Librime::deploy(base, &paths.user_data),
        RimeTask::Sync => Librime::sync(base, &paths.user_data),
    }
}

/// 将子进程的标准输入、输出和错误流全部重定向到空设备后等待退出。
///
/// 禁用控制台窗口；返回启动或等待子进程时的 I/O 错误。子进程退出码保持原样供调用方
/// 判定部署是否成功。
fn status(command: &mut Command) -> std::io::Result<std::process::ExitStatus> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(crate::bindings::CREATE_NO_WINDOW as u32)
        .status()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_exclusive_and_only_tasks_can_be_silent() {
        let parse =
            |args: &[&str]| Mode::parse(&args.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(parse(&[]), Some(Mode::Serve));
        for task in RimeTask::ALL {
            assert_eq!(parse(&[task.ui_argument()]), Some(Mode::TaskUi(task)));
            assert_eq!(parse(&[task.argument()]), Some(Mode::Task(task)));
            assert_eq!(
                parse(&[task.argument(), "--silent"]),
                Some(Mode::Silent(task))
            );
            assert_eq!(
                parse(&["--silent", task.argument()]),
                Some(Mode::Silent(task))
            );
            assert_eq!(parse(&[task.argument(), task.argument()]), None);
            assert_eq!(parse(&[task.argument(), task.ui_argument()]), None);
            assert_eq!(parse(&[task.ui_argument(), "--silent"]), None);
        }
        assert_eq!(parse(&["--silent"]), None);
        assert_eq!(parse(&["--deploy", "--sync"]), None);
        assert_eq!(parse(&["--deploy-ui", "--sync-ui"]), None);
        assert_eq!(parse(&["--deploy", "--silent", "--deploy-ui"]), None);
        assert_eq!(parse(&["--sync", "--unknown"]), None);
    }

    #[test]
    fn redirected_child_preserves_failure_status() {
        // 只模拟子进程退出，不加载 Rime 或启动服务。
        let shell = std::env::var_os("COMSPEC").expect("Windows command processor");
        let result = status(Command::new(shell).args([
            "/D",
            "/C",
            "echo stdout & echo stderr 1>&2 & exit /b 7",
        ]))
        .expect("run redirected fixture");
        assert_eq!(result.code(), Some(7));
    }
}
