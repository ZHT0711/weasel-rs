//! 无需提权枚举当前正在运行的有窗口进程，供应用专属设置弹窗快速选择。
use crate::bindings::*;
use std::collections::HashSet;

/// 枚举当前用户可访问的可见顶层窗口所属 `.exe` 文件名，去重排序并排除已有配置项。
pub(crate) fn list_candidates(existing: &HashSet<String>) -> Vec<String> {
    let mut raw = Vec::new();
    let current_pid = unsafe { GetCurrentProcessId() };
    let mut context = EnumContext {
        current_pid,
        names: &mut raw,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_window_proc),
            LPARAM((&mut context as *mut EnumContext) as isize),
        );
    }
    filter_running_apps(raw, existing)
}

struct EnumContext<'a> {
    current_pid: u32,
    names: &'a mut Vec<String>,
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> windows_core::BOOL {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return;
        }
        if !GetWindow(hwnd, GW_OWNER as u32).0.is_null() {
            return;
        }
        if GetWindowTextLengthW(hwnd) <= 0 {
            return;
        }
        let context = &mut *(lparam.0 as *mut EnumContext);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == context.current_pid {
            return;
        }
        if let Some(name) = query_process_basename(pid) {
            context.names.push(name);
        }
    }));
    windows_core::BOOL(1)
}

/// `QueryFullProcessImageNameW` 的 Win32 路径格式标志（`PROCESS_NAME_WIN32`）。
const PROCESS_NAME_WIN32: u32 = 0;

unsafe fn query_process_basename(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION as u32, false, pid);
        if handle.0.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 1024];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows_core::PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .as_bool();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buffer[..len as usize]);
        let basename = full.rsplit(['\\', '/']).next()?.trim();
        if basename.is_empty() || !basename.to_ascii_lowercase().ends_with(".exe") {
            return None;
        }
        Some(basename.to_owned())
    }
}

/// 按 ASCII 大小写不敏感去重并过滤掉已存在于 `app_options` 中的程序名。
pub(crate) fn filter_running_apps(
    candidates: Vec<String>,
    existing: &HashSet<String>,
) -> Vec<String> {
    let existing_lower: HashSet<String> = existing
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for candidate in candidates {
        let name = candidate.trim();
        if name.is_empty()
            || name.len() > 255
            || !name.to_ascii_lowercase().ends_with(".exe")
            || name
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        if existing_lower.contains(&lower) || !seen.insert(lower) {
            continue;
        }
        result.push(name.to_owned());
    }
    result.sort_by_key(|name| name.to_ascii_lowercase());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_deduplicates_excludes_existing_and_sorts_case_insensitively() {
        let existing: HashSet<String> = ["Code.exe".into(), "cmd.exe".into()].into_iter().collect();
        let filtered = filter_running_apps(
            vec![
                "nvim-qt.exe".into(),
                "code.exe".into(),
                "WezTerm.exe".into(),
                "wezterm.exe".into(),
                "not-an-exe.dll".into(),
                r"C:\bad\path.exe".into(),
                "Alacritty.exe".into(),
            ],
            &existing,
        );
        assert_eq!(
            filtered,
            vec!["Alacritty.exe", "nvim-qt.exe", "WezTerm.exe"]
        );
    }
}
