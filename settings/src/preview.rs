//! 管理设置窗口发起的草稿外观预览进程，并在编辑后防抖刷新草稿文件。
use crate::bindings::*;
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};
use windows_strings::HSTRING;

/// 预览控制窗口类名，与 `renderer/src/preview_window.rs` 保持一致。
const PREVIEW_WINDOW_CLASS: &str = "Weasel.Preview.Controller";
/// 预览控制窗口的刷新命令 ID，与 `renderer/src/preview_window.rs` 中 `REFRESH` 一致。
const PREVIEW_REFRESH_COMMAND: usize = 1;
/// 编辑后触发草稿写入和刷新的防抖时间。
const DEBOUNCE_DURATION: Duration = Duration::from_millis(150);

/// 将合并后的草稿配置原子写入目标路径，避免渲染器读到半截 JSON。
pub(crate) fn write_draft_atomic(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("预览草稿路径缺少父目录：{}", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("无法创建预览草稿目录：{error}"))?;
    let mut bytes =
        serde_json::to_vec(value).map_err(|error| format!("序列化草稿失败：{error}"))?;
    bytes.push(b'\n');
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("无法创建预览草稿临时文件：{error}"))?;
    temp.write_all(&bytes)
        .map_err(|error| format!("写入预览草稿失败：{error}"))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| format!("刷新预览草稿到磁盘失败：{error}"))?;
    temp.persist(path)
        .map_err(|error| format!("替换预览草稿失败：{}", error.error))?;
    Ok(())
}

fn find_preview_window() -> Option<HWND> {
    let class = HSTRING::from(PREVIEW_WINDOW_CLASS);
    let hwnd = unsafe { FindWindowW(windows_core::PCWSTR(class.as_ptr()), None) };
    (!hwnd.0.is_null()).then_some(hwnd)
}

fn focus_and_refresh(hwnd: HWND) -> bool {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        PostMessageW(
            Some(hwnd),
            WM_COMMAND as u32,
            WPARAM(PREVIEW_REFRESH_COMMAND),
            LPARAM(0),
        )
        .as_bool()
    }
}

fn post_refresh(hwnd: HWND) -> bool {
    unsafe {
        PostMessageW(
            Some(hwnd),
            WM_COMMAND as u32,
            WPARAM(PREVIEW_REFRESH_COMMAND),
            LPARAM(0),
        )
        .as_bool()
    }
}

/// 由设置窗口持有的实时预览会话，仅在 Slint 事件循环线程访问。
pub(crate) struct PreviewSession {
    executable_directory: PathBuf,
    draft_path: PathBuf,
    owned_child: Option<Child>,
    timer: slint::Timer,
}

impl PreviewSession {
    pub fn new(executable_directory: PathBuf) -> Self {
        let draft_path =
            std::env::temp_dir().join(format!("weasel-rs-preview-{}.json", std::process::id()));
        Self {
            executable_directory,
            draft_path,
            owned_child: None,
            timer: slint::Timer::default(),
        }
    }

    fn owned_process_alive(&mut self) -> bool {
        let Some(child) = self.owned_child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) | Err(_) => {
                self.owned_child = None;
                false
            }
        }
    }

    /// 启动或聚焦草稿预览窗口，并写入当前有效配置草稿。
    pub fn launch(&mut self, effective: &Value) -> Result<String, String> {
        write_draft_atomic(&self.draft_path, effective)?;
        if self.owned_process_alive() {
            if let Some(hwnd) = find_preview_window() {
                let _ = focus_and_refresh(hwnd);
                return Ok("已刷新外观预览窗口。".into());
            }
            return Ok("外观预览窗口正在启动，已更新草稿配置。".into());
        }
        if let Some(hwnd) = find_preview_window() {
            let _ = focus_and_refresh(hwnd);
            return Ok("检测到已有外观预览窗口，已切换到该窗口并请求刷新。".into());
        }
        let renderer = self.executable_directory.join("weasel-renderer.exe");
        if !renderer.is_file() {
            return Err(format!("找不到渲染器程序：{}", renderer.display()));
        }
        let child = Command::new(&renderer)
            .arg("--preview")
            .arg("--preview-config")
            .arg(&self.draft_path)
            .spawn()
            .map_err(|error| format!("无法启动外观预览：{error}"))?;
        self.owned_child = Some(child);
        Ok("已打开外观预览窗口；后续外观修改将自动实时刷新。".into())
    }

    /// 若当前拥有运行中的草稿预览进程，则在 150 ms 防抖后重写草稿并通知刷新。
    pub fn schedule_sync(&mut self, effective: Value) {
        if !self.owned_process_alive() {
            return;
        }
        let draft_path = self.draft_path.clone();
        self.timer
            .start(slint::TimerMode::SingleShot, DEBOUNCE_DURATION, move || {
                if write_draft_atomic(&draft_path, &effective).is_ok()
                    && let Some(hwnd) = find_preview_window()
                {
                    let _ = post_refresh(hwnd);
                }
            });
    }

    /// 在设置窗口关闭时关闭由其启动的预览窗口并清理临时草稿文件。
    pub fn shutdown(&mut self) {
        self.timer.stop();
        if let Some(mut child) = self.owned_child.take() {
            let pid = child.id();
            if child.try_wait().is_ok_and(|status| status.is_none())
                && let Some(hwnd) = find_preview_window()
            {
                let mut window_pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, Some(&mut window_pid));
                    if window_pid == pid {
                        let _ = PostMessageW(Some(hwnd), WM_CLOSE as u32, WPARAM(0), LPARAM(0));
                    }
                }
            }
        }
        let _ = fs::remove_file(&self.draft_path);
    }
}

impl Drop for PreviewSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_draft_atomic_replaces_existing_file_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("draft.json");
        write_draft_atomic(&target, &serde_json::json!({"theme": "eleven"})).unwrap();
        let first: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert_eq!(first["theme"], "eleven");

        write_draft_atomic(
            &target,
            &serde_json::json!({"theme": "ten", "themeSettings": {"ten": {"size": 18}}}),
        )
        .unwrap();
        let second: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
        assert_eq!(second["theme"], "ten");
        assert_eq!(second["themeSettings"]["ten"]["size"], 18);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
