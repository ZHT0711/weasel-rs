//! 执行打开设置、帮助和目录等 Shell 菜单操作。
//!
//! 这些动作在独立线程中处理，避免阻塞托盘消息循环；调用边界也确保它们不在文本输入处理器（TIP）中运行。
use crate::bindings::*;
use std::path::PathBuf;
use weasel_common::comrt::ComApartment;
use weasel_common::{
    command_menu::*,
    process::RuntimePaths,
    task_dialog::{TaskDialog, TaskDialogIcon},
    user_error::UserError,
};
use windows_strings::{HSTRING, PCWSTR, w};

/// `ShellExecuteW` 返回值不大于此阈值时表示执行失败。
const SHELL_EXECUTE_ERROR_THRESHOLD: isize = 32;
/// `ERROR_FILE_NOT_FOUND` / `SE_ERR_FNF`：找不到指定的文件或程序。
const SE_ERR_FNF: isize = 2;
/// `ERROR_PATH_NOT_FOUND` / `SE_ERR_PNF`：找不到指定的目录路径。
const SE_ERR_PNF: isize = 3;
/// `SE_ERR_ACCESSDENIED`：拒绝访问。
const SE_ERR_ACCESSDENIED: isize = 5;
/// `SE_ERR_OOM`：内存不足。
const SE_ERR_OOM: isize = 8;
/// `SE_ERR_SHARE`：共享冲突。
const SE_ERR_SHARE: isize = 26;
/// `SE_ERR_ASSOCINCOMPLETE`：文件关联不完整。
const SE_ERR_ASSOCINCOMPLETE: isize = 27;
/// `SE_ERR_NOASSOC`：没有关联的默认程序。
const SE_ERR_NOASSOC: isize = 31;
/// `SE_ERR_DLLNOTFOUND`：缺少动态链接库。
const SE_ERR_DLLNOTFOUND: isize = 32;

/// 将 `ShellExecuteW` 的失败返回码转换为简体中文提示，并将原始错误码放入诊断详情。
fn shell_execute_error(code: isize) -> UserError {
    let (summary, hint) = match code {
        SE_ERR_FNF => (
            "找不到要打开的文件或程序。",
            "请确认目标文件是否存在，或重新安装小狼毫RS。",
        ),
        SE_ERR_PNF => (
            "找不到指定的文件夹路径。",
            "请确认该路径是否存在且当前可访问。",
        ),
        SE_ERR_ACCESSDENIED => (
            "访问目标被拒绝。",
            "请检查文件夹或程序权限，或确认未被安全软件拦截。",
        ),
        SE_ERR_OOM => (
            "系统内存不足，无法打开目标。",
            "请关闭部分占用内存的程序后重试。",
        ),
        SE_ERR_SHARE => (
            "目标文件正被其他程序占用，暂时无法打开。",
            "请关闭占用该文件的程序后重试。",
        ),
        SE_ERR_ASSOCINCOMPLETE | SE_ERR_NOASSOC => (
            "系统未配置打开此类型文件或链接的默认程序。",
            "请在 Windows 默认应用设置中配置对应程序后重试。",
        ),
        SE_ERR_DLLNOTFOUND => (
            "缺少打开目标所需的系统组件。",
            "请检查安装文件夹是否完整，或重新安装小狼毫RS。",
        ),
        _ => (
            "无法打开目标。",
            "请确认目标文件、文件夹或默认浏览器可用后重试。",
        ),
    };
    UserError::new(summary)
        .with_hint(hint)
        .with_detail(format!("ShellExecuteW 返回错误码：{code}"))
}

/// 将菜单命令解析为可交给 Windows Shell 打开的目标。
///
/// 设置程序缺失时打开配置目录。只有用户文件夹命令需要使用已生效的 Rime 路径。
/// 路径发现、目录创建或不支持的命令以错误返回，调用方负责向用户展示。
fn target(command: u32, user_dir: Option<PathBuf>) -> Result<HSTRING, UserError> {
    match command {
        SETTINGS => {
            let paths = RuntimePaths::discover().map_err(|error| {
                UserError::new("无法确定程序目录。")
                    .with_hint("请检查小狼毫RS 安装目录是否正常。")
                    .with_detail(error.to_string())
            })?;
            let executable = paths.executable_directory.join("weasel-settings.exe");
            if !executable.is_file() {
                return target(USER_DIRECTORY, None);
            }
            Ok(HSTRING::from(executable.as_os_str()))
        }
        HELP => Ok(HSTRING::from("https://rime.im/docs/")),
        FORUM => Ok(HSTRING::from("https://rime.im/discuss/")),
        USER_DIRECTORY | PROGRAM_DIRECTORY | LOG_DIRECTORY => {
            let paths = RuntimePaths::discover().map_err(|error| {
                UserError::new("无法确定程序或数据目录。")
                    .with_hint("请检查小狼毫RS 安装目录与用户目录权限。")
                    .with_detail(error.to_string())
            })?;
            let path = match command {
                USER_DIRECTORY => user_dir.unwrap_or(paths.user_data),
                LOG_DIRECTORY => paths.logs,
                _ => paths.executable_directory,
            };
            if command != PROGRAM_DIRECTORY {
                std::fs::create_dir_all(&path).map_err(|error| {
                    UserError::new("无法创建或访问目标文件夹。")
                        .with_hint("请检查磁盘是否可用以及当前用户是否具有写入权限。")
                        .with_detail(format!("{}: {error}", path.display()))
                })?;
            }
            Ok(HSTRING::from(path.as_os_str()))
        }
        _ => Err(UserError::new("不支持的菜单命令。")
            .with_detail(format!("Unsupported command id: {command}"))),
    }
}

/// 在专用线程中打开菜单目标，并将启动线程或 Shell 失败显示为错误对话框。
///
/// 工作线程初始化单线程 COM apartment，完成 Shell 调用后再反初始化；本函数不等待打开操作结束。
pub fn open(command: u32, user_dir: Option<PathBuf>) {
    let result = std::thread::Builder::new()
        .name("weasel-shell".into())
        .spawn(move || {
            let result = (|| -> Result<(), UserError> {
                let target = target(command, user_dir)?;
                let _apartment = ComApartment::initialize_sta().map_err(|error| {
                    UserError::new("无法初始化系统组件以打开目标。")
                        .with_hint("请稍后重试。")
                        .with_detail(error.to_string())
                })?;
                let result = unsafe {
                    ShellExecuteW(
                        None,
                        w!("open"),
                        PCWSTR(target.as_ptr()),
                        None,
                        None,
                        SW_SHOWNORMAL,
                    )
                };
                let code = result.0 as isize;
                if code <= SHELL_EXECUTE_ERROR_THRESHOLD {
                    return Err(shell_execute_error(code));
                }
                Ok(())
            })();
            if let Err(error) = result {
                show_error(&error);
            }
        });
    if let Err(error) = result {
        show_error(
            &UserError::new("无法启动菜单操作。")
                .with_hint("请稍后重试。")
                .with_detail(error.to_string()),
        );
    }
}

/// 使用前台错误对话框呈现菜单操作失败原因，并将技术详情放入展开区。
fn show_error(error: &UserError) {
    let mut dialog = TaskDialog::new("小狼毫RS", "无法打开目标")
        .icon(TaskDialogIcon::Error)
        .content(error.content());
    if let Some(detail) = error.expanded_detail() {
        dialog = dialog.expanded_information(detail);
    }
    if let Err(dialog_error) = dialog.show() {
        eprintln!("weasel-broker: could not show menu error dialog: {dialog_error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_common_shell_execute_codes_and_keeps_code_in_detail() {
        let fnf = shell_execute_error(SE_ERR_FNF);
        assert!(fnf.summary.contains("找不到"));
        assert_eq!(fnf.expanded_detail(), Some("ShellExecuteW 返回错误码：2"));

        let pnf = shell_execute_error(SE_ERR_PNF);
        assert!(pnf.summary.contains("路径"));
        assert_eq!(pnf.expanded_detail(), Some("ShellExecuteW 返回错误码：3"));

        let denied = shell_execute_error(SE_ERR_ACCESSDENIED);
        assert!(denied.summary.contains("拒绝"));
        assert_eq!(
            denied.expanded_detail(),
            Some("ShellExecuteW 返回错误码：5")
        );

        let unknown = shell_execute_error(0);
        assert!(unknown.summary.contains("无法打开目标"));
        assert_eq!(
            unknown.expanded_detail(),
            Some("ShellExecuteW 返回错误码：0")
        );
    }
}
