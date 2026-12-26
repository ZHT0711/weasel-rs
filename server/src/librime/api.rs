//! 读取 librime 版本化 API 表的安全前缀快照，并验证当前用途所需的入口。

use super::{ApiPurpose, RimeLibraryApi, raw};
use std::{
    mem::{offset_of, size_of},
    rc::Rc,
};

impl RimeLibraryApi {
    /// 按 `data_size` 安全读取 API 表前缀，并验证指定用途的必需入口。
    ///
    /// 部署与同步都需要部署器初始化；同步还需注册完成通知并等待维护线程。
    /// 运行用途需要会话、按键处理、组合操作和状态读取及其
    /// 配对释放入口。候选选择和翻页入口允许旧引擎缺省。`get_version` 不用于判定
    /// 结构布局，ABI 边界以 `data_size` 为准。
    ///
    /// # Safety
    /// `source` 必须指向 librime 提供的、可读且在调用期间不可变的 API 表。其头部
    /// `data_size` 字段必须可读，且该字段声明的每个已读取字节都必须位于实际分配
    /// 区域内。函数指针必须符合对应 C ABI。
    pub(super) unsafe fn load(
        source: *const raw::RimeApi,
        purpose: ApiPurpose,
    ) -> Result<Self, String> {
        if source.is_null() {
            return Err("librime returned a null API table".into());
        }
        // Read only the mandatory header before considering any function field.
        let data_size = unsafe { source.cast::<i32>().read() };
        let bytes = usize::try_from(data_size)
            .ok()
            .and_then(|size| size.checked_add(size_of::<i32>()))
            .ok_or_else(|| "invalid librime API data_size".to_owned())?;
        let mut snapshot: raw::RimeApi = unsafe { std::mem::zeroed() };
        macro_rules! field {
            ($name:ident) => {{
                // Never form a reference to the entire foreign table: older DLLs
                // may allocate only a prefix of the current header's structure.
                let end = offset_of!(raw::RimeApi, $name) + size_of_val(&snapshot.$name);
                if bytes >= end {
                    snapshot.$name = unsafe { std::ptr::addr_of!((*source).$name).read() };
                }
            }};
        }
        field!(setup);
        field!(initialize);
        field!(finalize);
        field!(deployer_initialize);
        field!(deploy);
        field!(set_notification_handler);
        field!(sync_user_data);
        field!(join_maintenance_thread);
        field!(create_session);
        field!(destroy_session);
        field!(process_key);
        field!(commit_composition);
        field!(clear_composition);
        field!(get_commit);
        field!(free_commit);
        field!(get_context);
        field!(get_input);
        field!(free_context);
        field!(get_status);
        field!(free_status);
        field!(get_option);
        field!(set_option);
        field!(select_candidate_on_current_page);
        field!(change_page);
        macro_rules! required {
            ($($name:ident),+ $(,)?) => { $(
                if snapshot.$name.is_none() {
                    return Err(format!("librime API function is unavailable or outside data_size: {}", stringify!($name)));
                }
            )+ };
        }
        required!(setup, finalize);
        match purpose {
            ApiPurpose::Deploy => {
                required!(deployer_initialize, deploy);
            }
            ApiPurpose::Sync => {
                required!(
                    deployer_initialize,
                    sync_user_data,
                    join_maintenance_thread,
                    set_notification_handler
                );
            }
            ApiPurpose::Run => {
                required!(
                    initialize,
                    create_session,
                    destroy_session,
                    process_key,
                    commit_composition,
                    clear_composition,
                    get_commit,
                    free_commit,
                    get_context,
                    free_context,
                    get_status,
                    free_status,
                    get_option,
                    set_option
                );
            }
        }
        // Candidate selection and change_page remain optional for older engines.
        Ok(Self {
            api: Rc::new(snapshot),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C" fn setup(_: *mut raw::RimeTraits) {}
    unsafe extern "C" fn finalize() {}
    unsafe extern "C" fn deploy() -> i32 {
        1
    }
    unsafe extern "C" fn change_page(_: raw::RimeSessionId, _: i32) -> i32 {
        1
    }
    unsafe extern "C" fn sync_user_data() -> i32 {
        1
    }
    unsafe extern "C" fn join_maintenance_thread() {}
    unsafe extern "C" fn set_notification_handler(
        handler: raw::RimeNotificationHandler,
        context: *mut std::ffi::c_void,
    ) {
        if let Some(notify) = handler {
            // 其他会话和非终态通知不能充当同步的完成结果。
            unsafe {
                notify(context, 1, c"deploy".as_ptr(), c"success".as_ptr());
                notify(context, 0, c"deploy".as_ptr(), c"start".as_ptr());
            }
        }
    }

    fn deploy_table() -> raw::RimeApi {
        let mut table: raw::RimeApi = unsafe { std::mem::zeroed() };
        table.data_size = super::super::struct_data_size::<raw::RimeApi>();
        table.setup = Some(setup);
        table.deployer_initialize = Some(setup);
        table.finalize = Some(finalize);
        table.deploy = Some(deploy);
        table.change_page = Some(change_page);
        table
    }

    #[test]
    fn older_table_does_not_expose_fields_beyond_its_version() {
        let mut table = deploy_table();
        table.data_size = (offset_of!(raw::RimeApi, change_page) - size_of::<i32>()) as i32;
        let api = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Deploy) }.unwrap();
        assert!(api.api.deploy.is_some());
        assert!(api.api.change_page.is_none());
    }

    #[test]
    fn future_table_versions_are_accepted() {
        let mut table = deploy_table();
        table.data_size += 128;
        let api = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Deploy) }.unwrap();
        assert!(api.api.change_page.is_some());
    }

    #[test]
    fn sync_requires_its_own_entries() {
        let mut table = deploy_table();
        table.sync_user_data = Some(sync_user_data);
        table.join_maintenance_thread = Some(join_maintenance_thread);
        // 其他用途不要求同步入口。
        assert!(unsafe { RimeLibraryApi::load(&table, ApiPurpose::Deploy) }.is_ok());
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Sync) }
            .err()
            .unwrap();
        assert!(error.contains("set_notification_handler"));
        table.set_notification_handler = Some(set_notification_handler);
        assert!(unsafe { RimeLibraryApi::load(&table, ApiPurpose::Sync) }.is_ok());
        table.join_maintenance_thread = None;
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Sync) }
            .err()
            .unwrap();
        assert!(error.contains("join_maintenance_thread"));
    }

    #[test]
    fn started_sync_without_a_final_notification_is_not_successful() {
        let mut table = deploy_table();
        table.sync_user_data = Some(sync_user_data);
        table.join_maintenance_thread = Some(join_maintenance_thread);
        table.set_notification_handler = Some(set_notification_handler);
        let api = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Sync) }.unwrap();
        let error = api.sync_user_data().unwrap_err();
        assert!(error.contains("did not report a sync result"));
    }

    #[test]
    fn older_table_without_sync_entries_is_rejected_for_sync() {
        let mut table = deploy_table();
        table.data_size = (offset_of!(raw::RimeApi, sync_user_data) - size_of::<i32>()) as i32;
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Sync) }
            .err()
            .unwrap();
        assert!(error.contains("sync_user_data"));
    }

    #[test]
    fn missing_finalize_or_initialize_is_rejected_upfront() {
        let mut table = deploy_table();
        table.finalize = None;
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Deploy) }
            .err()
            .unwrap();
        assert!(error.contains("finalize"));
        table.finalize = Some(finalize);
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Run) }
            .err()
            .unwrap();
        assert!(error.contains("initialize"));
    }

    #[test]
    fn header_only_and_negative_sizes_are_rejected_without_reading_fields() {
        for size in [-1i32, 0, 1] {
            assert!(
                unsafe { RimeLibraryApi::load((&size as *const i32).cast(), ApiPurpose::Run) }
                    .is_err()
            );
        }
    }

    #[test]
    fn partial_function_pointer_is_not_available() {
        let mut table: raw::RimeApi = unsafe { std::mem::zeroed() };
        table.data_size = (offset_of!(raw::RimeApi, setup) + size_of_val(&table.setup)
            - size_of::<i32>()
            - 1) as i32;
        let error = unsafe { RimeLibraryApi::load(&table, ApiPurpose::Run) }
            .err()
            .unwrap();
        assert!(error.contains("setup"));
    }
}
