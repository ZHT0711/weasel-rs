//! 管理设置窗口发起的草稿外观预览进程，并在编辑后防抖刷新草稿文件。
//!
//! 磁盘写入与 `sync_all()` 均在独立后台工作线程中执行，避免阻塞 Slint UI 线程；
//! 需要更新界面状态时通过 `slint::invoke_from_event_loop` 与弱句柄安全派发回 UI 线程。
use crate::{SettingsWindow, bindings::*};
use serde_json::Value;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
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

fn check_child_alive(slot: &Mutex<Option<Child>>) -> bool {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let Some(child) = guard.as_mut() else {
        return false;
    };
    match child.try_wait() {
        Ok(None) => true,
        Ok(Some(_)) | Err(_) => {
            *guard = None;
            false
        }
    }
}

fn execute_launch(
    executable_directory: &Path,
    draft_path: &Path,
    owned_child: &Mutex<Option<Child>>,
    effective: &Value,
) -> Result<String, String> {
    write_draft_atomic(draft_path, effective)?;
    if check_child_alive(owned_child) {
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
    let renderer = executable_directory.join("weasel-renderer.exe");
    if !renderer.is_file() {
        return Err(format!("找不到渲染器程序：{}", renderer.display()));
    }
    let child = Command::new(&renderer)
        .arg("--preview")
        .arg("--preview-config")
        .arg(draft_path)
        .spawn()
        .map_err(|error| format!("无法启动外观预览：{error}"))?;
    *owned_child.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
    Ok("已打开外观预览窗口；后续外观修改将自动实时刷新。".into())
}

/// 后台工作线程的待处理请求，高频编辑自动合并为最新草稿。
#[derive(Default)]
struct WorkerQueue {
    pending_launch: Option<(Value, slint::Weak<SettingsWindow>)>,
    pending_sync: Option<Value>,
    shutdown: bool,
}

/// 在后台线程中串行处理预览草稿写入、刷新与启动，避免阻塞 UI 线程。
struct PreviewWorker {
    queue: Arc<(Mutex<WorkerQueue>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl PreviewWorker {
    fn spawn(
        executable_directory: PathBuf,
        draft_path: PathBuf,
        owned_child: Arc<Mutex<Option<Child>>>,
    ) -> Self {
        let queue = Arc::new((Mutex::new(WorkerQueue::default()), Condvar::new()));
        let worker_queue = Arc::clone(&queue);
        let thread = thread::Builder::new()
            .name("weasel-preview-sync".into())
            .spawn(move || {
                let (lock, cv) = &*worker_queue;
                loop {
                    let (launch, sync) = {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !state.shutdown
                            && state.pending_launch.is_none()
                            && state.pending_sync.is_none()
                        {
                            state = cv.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        if state.shutdown {
                            break;
                        }
                        if let Some(launch) = state.pending_launch.take() {
                            // 启动请求已包含最新草稿，丢弃此前排队的普通刷新。
                            state.pending_sync = None;
                            (Some(launch), None)
                        } else {
                            (None, state.pending_sync.take())
                        }
                    };
                    if let Some((effective, weak)) = launch {
                        let message = match execute_launch(
                            &executable_directory,
                            &draft_path,
                            &owned_child,
                            &effective,
                        ) {
                            Ok(msg) | Err(msg) => msg,
                        };
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_status(message.into());
                            }
                        });
                    } else if let Some(effective) = sync
                        && write_draft_atomic(&draft_path, &effective).is_ok()
                        && let Some(hwnd) = find_preview_window()
                    {
                        let _ = post_refresh(hwnd);
                    }
                }
            })
            .ok();
        Self { queue, thread }
    }

    fn enqueue_launch(&self, effective: Value, ui: slint::Weak<SettingsWindow>) {
        let (lock, cv) = &*self.queue;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return;
        }
        state.pending_launch = Some((effective, ui));
        state.pending_sync = None;
        cv.notify_one();
    }

    fn enqueue_sync_to(queue: &(Mutex<WorkerQueue>, Condvar), effective: Value) {
        let (lock, cv) = queue;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.shutdown {
            return;
        }
        state.pending_sync = Some(effective);
        cv.notify_one();
    }

    fn shutdown(&mut self) {
        {
            let (lock, cv) = &*self.queue;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            state.pending_launch = None;
            state.pending_sync = None;
            cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 由设置窗口持有的实时预览会话，仅在 Slint 事件循环线程访问。
pub(crate) struct PreviewSession {
    draft_path: PathBuf,
    owned_child: Arc<Mutex<Option<Child>>>,
    worker: PreviewWorker,
    timer: slint::Timer,
}

impl PreviewSession {
    pub fn new(executable_directory: PathBuf) -> Self {
        let draft_path =
            std::env::temp_dir().join(format!("weasel-rs-preview-{}.json", std::process::id()));
        let owned_child = Arc::new(Mutex::new(None));
        let worker = PreviewWorker::spawn(
            executable_directory,
            draft_path.clone(),
            Arc::clone(&owned_child),
        );
        Self {
            draft_path,
            owned_child,
            worker,
            timer: slint::Timer::default(),
        }
    }

    /// 在后台线程写入当前有效配置草稿并启动或聚焦预览窗口，完成后通过事件循环更新状态文本。
    pub fn launch(&mut self, effective: Value, ui: slint::Weak<SettingsWindow>) {
        self.timer.stop();
        self.worker.enqueue_launch(effective, ui);
    }

    /// 若当前拥有运行中的草稿预览进程，则在 150 ms 防抖后交由后台线程重写草稿并通知刷新。
    pub fn schedule_sync(&mut self, effective: Value) {
        if !check_child_alive(&self.owned_child) {
            return;
        }
        let queue = Arc::clone(&self.worker.queue);
        self.timer
            .start(slint::TimerMode::SingleShot, DEBOUNCE_DURATION, move || {
                PreviewWorker::enqueue_sync_to(&queue, effective.clone());
            });
    }

    /// 在设置窗口关闭时停止后台写入线程、关闭由其启动的预览窗口并清理临时草稿文件。
    pub fn shutdown(&mut self) {
        self.timer.stop();
        self.worker.shutdown();
        if let Some(mut child) = self
            .owned_child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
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

    #[test]
    fn worker_writes_latest_draft_off_caller_thread_and_shuts_down_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("worker-draft.json");
        let owned_child = Arc::new(Mutex::new(None));
        let mut worker = PreviewWorker::spawn(
            dir.path().to_path_buf(),
            target.clone(),
            Arc::clone(&owned_child),
        );
        PreviewWorker::enqueue_sync_to(&worker.queue, serde_json::json!({"theme": "eleven"}));
        PreviewWorker::enqueue_sync_to(&worker.queue, serde_json::json!({"theme": "abc"}));

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(bytes) = fs::read(&target)
                && let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
                && parsed["theme"] == "abc"
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "background worker did not flush latest draft in time"
            );
            thread::sleep(Duration::from_millis(10));
        }

        worker.shutdown();
    }
}
