//! 读取 librime 用户数据同步的最终结果。

use super::{ApiPurpose, Engine, Librime, RIME_TRUE, RimeLibraryApi, raw};
use std::{
    ffi::{CStr, c_char, c_void},
    path::Path,
    sync::atomic::{AtomicU8, Ordering},
};

const PENDING: u8 = 0;
const SUCCESS: u8 = 1;
const FAILURE: u8 = 2;

/// 仅记录维护线程的完成通知。多批任务中有一次失败就不能报告成功。
///
/// # Safety
/// context 指向注册期间存活的 AtomicU8，非空字符串由 librime 保证以 NUL 结尾。
unsafe extern "C" fn on_notification(
    context: *mut c_void,
    session: raw::RimeSessionId,
    kind: *const c_char,
    value: *const c_char,
) {
    if session != 0 || context.is_null() || kind.is_null() || value.is_null() {
        return;
    }
    if unsafe { CStr::from_ptr(kind) } != c"deploy" {
        return;
    }
    let status = match unsafe { CStr::from_ptr(value) }.to_bytes() {
        b"success" => SUCCESS,
        b"failure" => FAILURE,
        _ => return,
    };
    unsafe { &*context.cast::<AtomicU8>() }.fetch_max(status, Ordering::Release);
}

impl Librime {
    /// 同步结果由维护线程通知。sync_user_data 只表示任务是否成功启动。
    /// 同步时用空日志路径，让进度 UI 从 stderr 收集 librime 的输出。
    pub fn sync(base_dir: &Path, user_data_dir: &Path) -> Result<(), String> {
        let engine = Engine::open(
            base_dir,
            user_data_dir,
            ApiPurpose::Sync,
            Some(Path::new("")),
        )?;
        engine.api.sync_user_data()
    }
}

impl RimeLibraryApi {
    pub(super) fn sync_user_data(&self) -> Result<(), String> {
        let mut completion = AtomicU8::new(PENDING);
        let started = unsafe {
            let register = self.required(
                "set_notification_handler",
                self.api.set_notification_handler,
            )?;
            let start = self.required("sync_user_data", self.api.sync_user_data)?;
            let join =
                self.required("join_maintenance_thread", self.api.join_maintenance_thread)?;
            // 在注册前取得全部入口，等待回调线程退出并注销后才能释放上下文。
            register(
                Some(on_notification),
                std::ptr::from_mut(&mut completion).cast(),
            );
            let started = start() == RIME_TRUE;
            join();
            register(None, std::ptr::null_mut());
            started
        };
        match (started, completion.load(Ordering::Acquire)) {
            (false, _) => Err("librime sync_user_data failed to start".into()),
            (true, SUCCESS) => Ok(()),
            (true, FAILURE) => Err("librime user data sync failed".into()),
            _ => Err("librime did not report a sync result".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_later_success_cannot_hide_a_failed_batch() {
        let mut result = AtomicU8::new(PENDING);
        let context = std::ptr::from_mut(&mut result).cast();
        for value in [c"success", c"failure", c"success"] {
            unsafe { on_notification(context, 0, c"deploy".as_ptr(), value.as_ptr()) };
        }
        assert_eq!(result.load(Ordering::Acquire), FAILURE);
    }

    #[test]
    #[ignore = "需要下载 librime"]
    fn sync_reports_backup_failure_after_maintenance_started() {
        let _librime = crate::librime::lock_for_test();
        let base = std::env::temp_dir().join(format!(
            "weasel-sync-test-{}",
            weasel_common::service_owner::new_token().unwrap()
        ));
        fs::create_dir(&base).unwrap();
        let user = base.join("user");
        fs::create_dir(&user).unwrap();
        fs::create_dir(base.join("rime-data")).unwrap();
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        fs::copy(
            project.join("artifacts/librime/dist/lib/rime.dll"),
            base.join("rime.dll"),
        )
        .unwrap();
        fs::write(
            user.join("installation.yaml"),
            "installation_id: sync-test\n",
        )
        .unwrap();
        fs::write(user.join("default.custom.yaml"), "patch: {}\n").unwrap();

        // 普通文件占据同步目录，维护线程可以启动，但备份必然失败。
        let sync_dir = user.join("sync");
        fs::write(&sync_dir, b"").unwrap();
        let failed = Librime::sync(&base, &user);
        fs::remove_file(&sync_dir).unwrap();
        let retried = Librime::sync(&base, &user);
        let backup = fs::read(sync_dir.join("sync-test/default.custom.yaml"));
        fs::remove_dir_all(&base).unwrap();
        assert_eq!(failed.unwrap_err(), "librime user data sync failed");
        retried.unwrap();
        assert_eq!(backup.unwrap(), b"patch: {}\n");
    }
}
