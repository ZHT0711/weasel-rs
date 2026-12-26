//! 仅在选择目录时把系统已安装的 Windows App Runtime 2.x 加入进程包图。
//! 动态解析 Windows 11 的 API，避免 Windows 10 加载设置程序时缺少入口。
use crate::bindings::*;
use libloading::os::windows::{LOAD_LIBRARY_SEARCH_SYSTEM32, Library};
use std::ptr::{null, null_mut};
use windows_core::{HRESULT, PCWSTR, PWSTR, w};

type Create = unsafe extern "system" fn(
    *const core::ffi::c_void,
    PCWSTR,
    PACKAGE_VERSION,
    PackageDependencyProcessorArchitectures,
    PackageDependencyLifetimeKind,
    PCWSTR,
    CreatePackageDependencyOptions,
    *mut PWSTR,
) -> HRESULT;
type Add = unsafe extern "system" fn(
    PCWSTR,
    i32,
    AddPackageDependencyOptions,
    *mut PACKAGEDEPENDENCY_CONTEXT,
    *mut PWSTR,
) -> HRESULT;
type Remove = unsafe extern "system" fn(PACKAGEDEPENDENCY_CONTEXT) -> HRESULT;
type Delete = unsafe extern "system" fn(PCWSTR) -> HRESULT;

pub(super) struct Runtime {
    _kernel: Library,
    id: PWSTR,
    context: PACKAGEDEPENDENCY_CONTEXT,
    remove: Remove,
    delete: Delete,
}

impl Runtime {
    pub(super) fn attach() -> Option<Self> {
        let kernel = Library::open_already_loaded("kernelbase.dll").ok()?;
        unsafe {
            // 在创建引用前取得全部清理函数，调用期间保留库句柄。
            let create = *kernel.get::<Create>(b"TryCreatePackageDependency").ok()?;
            let add = *kernel.get::<Add>(b"AddPackageDependency").ok()?;
            let remove = *kernel.get::<Remove>(b"RemovePackageDependency").ok()?;
            let delete = *kernel.get::<Delete>(b"DeletePackageDependency").ok()?;
            let mut id = PWSTR::null();
            if create(
                null(),
                w!("Microsoft.WindowsAppRuntime.2_8wekyb3d8bbwe"),
                PACKAGE_VERSION::default(),
                PackageDependencyProcessorArchitectures_None,
                PackageDependencyLifetimeKind_Process,
                PCWSTR::null(),
                CreatePackageDependencyOptions_None,
                &mut id,
            )
            .is_err()
            {
                return None;
            }
            let mut runtime = Self {
                _kernel: kernel,
                id,
                context: Default::default(),
                remove,
                delete,
            };
            add(
                PCWSTR(id.0),
                PACKAGE_DEPENDENCY_RANK_DEFAULT,
                AddPackageDependencyOptions_None,
                &mut runtime.context,
                null_mut(),
            )
            .is_ok()
            .then_some(runtime)
        }
    }

    /// 按 Microsoft.UI.Interop.h 将原生窗口映射为 WindowId。
    pub(super) fn window_id(&self, owner: HWND) -> Option<WindowId> {
        type GetWindowId = unsafe extern "system" fn(HWND, *mut WindowId) -> HRESULT;
        unsafe {
            let library = Library::load_with_flags(
                "Microsoft.Internal.FrameworkUdk.dll",
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
            .ok()?;
            let get_id = library
                .get::<GetWindowId>(b"Windowing_GetWindowIdFromWindow")
                .ok()?;
            let mut id = WindowId::default();
            get_id(owner, &mut id).is_ok().then_some(id)
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            if !self.context.0.is_null() {
                let _ = (self.remove)(self.context);
            }
            let _ = (self.delete)(PCWSTR(self.id.0));
            let _ = HeapFree(GetProcessHeap(), 0, self.id.0.cast());
        }
    }
}
