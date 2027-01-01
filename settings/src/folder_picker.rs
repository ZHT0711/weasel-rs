//! 目录对话框只返回草稿值，保存和应用仍由设置窗口处理。
mod runtime;

use crate::{SettingsWindow, bindings::*, form::Field};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Model, winit_030::WinitWindowAccessor};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use weasel_common::{
    comrt::{ComApartment, WinRtApartment},
    settings::parse_user_data_dir,
};
use windows_core::{Error, HSTRING, Result, WIN32_ERROR};

pub fn install(window: &SettingsWindow, default: PathBuf) {
    window.set_default_directory(default.to_string_lossy().as_ref().into());
    let weak = window.as_weak();
    let probe = RefCell::new(None);
    window.on_browse_directory(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let Some(row) = ui.get_fields().row_data(index as usize) else {
            return;
        };
        if ui.get_picking_directory() {
            return;
        }
        let initial = parse_user_data_dir(&row.text)
            .ok()
            .flatten()
            .unwrap_or(&default)
            .to_owned();
        let weak = ui.as_weak();
        ui.set_picking_directory(true);
        let pending = probe_directory(initial, &mut probe.borrow_mut());
        if let Err(error) = slint::spawn_local(async move {
            let initial = match pending {
                Some(rx) => rx.recv().await.ok(),
                None => None,
            };
            let Some(ui) = weak.upgrade() else { return };
            let Some(owner) = ui
                .window()
                .with_winit_window(|window| {
                    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw()
                    else {
                        return None;
                    };
                    Some(HWND(handle.hwnd.get() as *mut _))
                })
                .flatten()
            else {
                ui.set_picking_directory(false);
                ui.set_status("无法获取设置窗口句柄。".into());
                return;
            };
            let result = pick_folder(
                owner,
                "选择用户方案文件夹",
                "使用此文件夹",
                initial.as_deref(),
            )
            .await;
            ui.set_picking_directory(false);
            match result {
                Ok(Some(path)) if !path.is_empty() => {
                    // 选择器可能返回网络路径。通过表单校验后才替换手填的草稿。
                    const EDIT: i32 = 1;
                    match Field::Directory.value(EDIT, &path) {
                        Ok(_) => ui.invoke_changed(index, EDIT, path.into()),
                        Err(error) => {
                            ui.set_status(format!("未更改用户方案文件夹。{error}").into())
                        }
                    }
                }
                Ok(Some(_)) => ui.set_status("未取得本地文件夹路径，已保留原值。".into()),
                Ok(None) => {}
                Err(error) => ui.set_status(format!("无法选择文件夹：{error}").into()),
            }
        }) {
            ui.set_picking_directory(false);
            ui.set_status(format!("无法启动文件夹选择器：{error}").into());
        }
    });
}

/// 离线盘可能长时间不返回。超时后省略初始位置，前一次探测未结束时不再创建线程。
fn probe_directory(
    path: PathBuf,
    worker: &mut Option<thread::JoinHandle<()>>,
) -> Option<async_channel::Receiver<PathBuf>> {
    const PROBE_LIMIT: Duration = Duration::from_millis(300);
    if worker.as_ref().is_some_and(|job| !job.is_finished()) {
        return None;
    }
    let (tx, rx) = async_channel::bounded(1);
    let timeout = rx.clone();
    *worker = Some(
        thread::Builder::new()
            .name("folder-location".into())
            .spawn(move || {
                for parent in path.ancestors() {
                    if tx.is_closed() {
                        break;
                    }
                    if parent.is_dir() {
                        let _ = tx.try_send(parent.to_owned());
                        break;
                    }
                }
            })
            .ok()?,
    );
    slint::Timer::single_shot(PROBE_LIMIT, move || {
        timeout.close();
    });
    Some(rx)
}

/// 从设置窗口中打开文件夹选择对话框（优先 Windows App SDK，回退系统对话框）。
pub async fn pick_folder(
    owner: HWND,
    title: &str,
    commit_text: &str,
    initial: Option<&Path>,
) -> Result<Option<String>> {
    if let Ok(_sta) = WinRtApartment::initialize_sta()
        && let Some(runtime) = runtime::Runtime::attach()
        && let Some(id) = runtime.window_id(owner)
        && let Ok(picker) = configure(id, title, commit_text, initial)
    {
        // 只有尚未启动时才回退。显示后取消不会再弹出第二个窗口。
        match picker.PickSingleFolderAsync() {
            Ok(operation) => {
                return match operation.await {
                    Ok(folder) => Ok(Some(String::from_utf16(&folder.Path()?)?)),
                    Err(e) if e.code() == Error::empty().code() || e.code() == cancelled() => {
                        Ok(None)
                    }
                    Err(e) => Err(e),
                };
            }
            Err(e) if e.code() == cancelled() => return Ok(None),
            Err(_) => {}
        }
    }
    pick_shell(owner, title, commit_text, initial)
}

pub fn window_hwnd(ui: &SettingsWindow) -> Option<HWND> {
    ui.window()
        .with_winit_window(|window| {
            let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
                return None;
            };
            Some(HWND(handle.hwnd.get() as *mut _))
        })
        .flatten()
}

fn configure(
    id: WindowId,
    title: &str,
    commit_text: &str,
    initial: Option<&Path>,
) -> Result<FolderPicker> {
    let picker = FolderPicker::CreateInstance(id)?;
    // 系统单独保留方案选择器的视图和上次位置。有效的草稿路径始终优先。
    let _ = picker.SetSettingsIdentifier(&"WeaselRS.UserDataDir".into());
    picker.SetTitle(&HSTRING::from(title))?;
    picker.SetCommitButtonText(&HSTRING::from(commit_text))?;
    if let Some(path) = initial {
        picker.SetSuggestedFolder(&HSTRING::from(path.as_os_str()))?;
    }
    Ok(picker)
}

fn cancelled() -> windows_core::HRESULT {
    WIN32_ERROR(ERROR_CANCELLED as u32).to_hresult()
}

fn pick_shell(
    owner: HWND,
    title: &str,
    commit_text: &str,
    initial: Option<&Path>,
) -> Result<Option<String>> {
    let _sta = ComApartment::initialize_sta()?;
    unsafe {
        let dialog: IFileDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER as _)?;
        const USER_DIRECTORY_DIALOG: windows_core::GUID =
            windows_core::GUID::from_u128(0xd947afe5_3cda_4a04_a7be_8dfd12a8fb7d);
        let _ = dialog.SetClientGuid(&USER_DIRECTORY_DIALOG);
        dialog
            .SetOptions(
                dialog.GetOptions()?
                    | FOS_PICKFOLDERS
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST
                    | FOS_NOCHANGEDIR,
            )
            .ok()?;
        let title_h = HSTRING::from(title);
        let commit_h = HSTRING::from(commit_text);
        dialog
            .SetTitle(windows_core::PCWSTR(title_h.as_ptr()))
            .ok()?;
        dialog
            .SetOkButtonLabel(windows_core::PCWSTR(commit_h.as_ptr()))
            .ok()?;
        if let Some(path) = initial
            && let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(path.as_os_str()),
                None,
            )
        {
            let _ = dialog.SetFolder(&folder);
        }
        let result = dialog.Show(Some(owner));
        if result == cancelled() {
            return Ok(None);
        }
        result.ok()?;
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(name.as_ptr().cast());
        path.map(Some).map_err(Into::into)
    }
}
