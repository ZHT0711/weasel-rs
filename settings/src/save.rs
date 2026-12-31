//! 保存时冻结表单，后台准备成功后才在窗口线程提交，并按需请求应用。
use crate::{SettingsWindow, State, broker, form, updater};
use slint::ComponentHandle;
use std::{cell::RefCell, path::Path, rc::Rc, thread, time::Duration};

/// 状态区最多展开的配置警告条数，其余仅显示计数。
const MAX_WARNING_DETAILS: usize = 5;

impl State {
    fn validate_for_save(&self) -> Result<Vec<String>, String> {
        let mut warnings = Vec::new();
        // 所有分区都报告未知字段，已知值错误仍只阻止本次修改的分区保存。
        for (index, section) in self.catalog.sections.iter().enumerate() {
            match section
                .metadata
                .validate(&form::effective(section, &self.document))
            {
                Ok(notices) => warnings.extend(
                    notices
                        .into_iter()
                        .map(|notice| format!("{}：{notice}", section.title)),
                ),
                Err(error) if self.changed.contains(&index) => {
                    return Err(format!("{}：{error}", section.title));
                }
                Err(_) => {}
            }
        }
        Ok(warnings)
    }

    /// 提交后的收尾处理；返回 `true` 表示所有待保存项均已成功写入。
    fn finish_save(
        &mut self,
        ui: &SettingsWindow,
        update_directory: &Path,
        broker: &broker::Handle,
        apply: bool,
        mut warnings: Vec<String>,
    ) -> bool {
        let config_changed = !self.changed.is_empty();
        let update_changed = self
            .auto_update_saved
            .is_some_and(|saved| saved != self.auto_update_pending);
        self.changed.clear();
        if update_changed {
            if let Err(error) = updater::write(update_directory, self.auto_update_pending) {
                ui.set_dirty(true);
                let prefix = if config_changed {
                    "普通配置已保存，但"
                } else {
                    ""
                };
                ui.set_status(
                    format!("{prefix}自动检查更新设置保存失败：{}", error.content()).into(),
                );
                return false;
            }
            self.auto_update_saved = Some(self.auto_update_pending);
        }
        ui.set_dirty(false);
        let mut messages = Vec::new();
        // 现有重启命令只重启子组件，不重新初始化 broker 中的 WinSparkle。
        // 仅保存路径后再修改自动更新选项，也应能一并应用待切换的目录。
        let pending_directory = || {
            let active = ui.get_active_directory();
            let default = ui.get_default_directory();
            !active.is_empty()
                && self.document.user_data_dir().is_ok_and(|dir| {
                    dir.unwrap_or(Path::new(default.as_str())) != Path::new(active.as_str())
                })
        };
        const UPDATE_RESTART_NOTICE: &str =
            "自动检查更新设置已保存，从菜单中退出小狼毫并重新启动后生效。";
        if apply && (config_changed || !update_changed || pending_directory()) {
            let snapshot = weasel_common::settings::ConfigSnapshot::new(self.document.effective());
            let stamp = snapshot.apply_stamp();
            let suffix = update_changed.then(|| UPDATE_RESTART_NOTICE.to_owned());
            messages.push(match broker::request_restart(stamp) {
                Ok(()) => {
                    ui.set_active_directory(Default::default());
                    ui.set_directory_status("正在确认应用结果…".into());
                    if broker.track_apply(stamp, suffix) {
                        ui.set_applying(true);
                        "正在应用设置…".to_owned()
                    } else {
                        ui.set_applying(false);
                        "已发送应用请求，但无法跟踪应用状态。请检查服务状态。".to_owned()
                    }
                }
                Err(error) => format!("未能请求应用普通配置：{error}"),
            });
        } else if config_changed {
            ui.invoke_refresh_directory();
            messages.push("已保存。点击“保存并应用”或重新启动小狼毫后生效。".to_owned());
        }
        if update_changed {
            messages.push(UPDATE_RESTART_NOTICE.to_owned());
        }
        if messages.is_empty() {
            messages.push("没有需要保存的修改。".to_owned());
        }
        if !warnings.is_empty() {
            warnings.sort();
            warnings.dedup();
            let count = warnings.len();
            messages.push(format!("警告：{count} 个未声明字段已保留，不影响保存。"));
            messages.extend(warnings.into_iter().take(MAX_WARNING_DETAILS));
            if count > MAX_WARNING_DETAILS {
                messages.push(format!("另有 {} 项未列出。", count - MAX_WARNING_DETAILS));
            }
        }
        ui.set_status(messages.join("\n").into());
        true
    }
}

pub fn install(
    window: &SettingsWindow,
    state: Rc<RefCell<Option<State>>>,
    update_directory: std::path::PathBuf,
    broker: broker::Handle,
) {
    let worker = Rc::new(RefCell::new(None::<thread::JoinHandle<()>>));
    {
        let weak = window.as_weak();
        let state = state.clone();
        let update_directory = update_directory.clone();
        let broker = broker.clone();
        let worker = worker.clone();
        window.on_save(move |apply| {
            let Some(ui) = weak.upgrade() else { return };
            start_save(
                &ui,
                &state,
                &update_directory,
                &broker,
                &worker,
                apply,
                false,
            );
        });
    }
    {
        let weak = window.as_weak();
        window.on_confirm_save_close(move || {
            let Some(ui) = weak.upgrade() else { return };
            start_save(
                &ui,
                &state,
                &update_directory,
                &broker,
                &worker,
                false,
                true,
            );
        });
    }
}

fn start_save(
    ui: &SettingsWindow,
    state: &Rc<RefCell<Option<State>>>,
    update_directory: &Path,
    broker: &broker::Handle,
    worker: &Rc<RefCell<Option<thread::JoinHandle<()>>>>,
    apply: bool,
    close_after_save: bool,
) {
    const SAVE_LIMIT: Duration = Duration::from_secs(8);
    let mut guard = state.borrow_mut();
    let Some(current) = guard.as_mut() else {
        return;
    };
    if !ui.get_editable()
        || ui.get_picking_directory()
        || (apply && ui.get_applying())
        || !current.invalid.is_empty()
        || !current.module_errors.is_empty()
    {
        return;
    }
    let warnings = match current.validate_for_save() {
        Ok(warnings) => warnings,
        Err(error) => {
            ui.set_status(error.into());
            return;
        }
    };
    if current.changed.is_empty() {
        if current.finish_save(ui, update_directory, broker, apply, warnings) && close_after_save {
            let _ = slint::quit_event_loop();
        }
        return;
    }
    // 离线设备的系统调用可能超过超时上限，同一时间只保留一个探测任务。
    if worker
        .borrow()
        .as_ref()
        .is_some_and(|job| !job.is_finished())
    {
        ui.set_status("上一次磁盘操作尚未结束，请稍后重试。".into());
        return;
    }
    let draft = current.document.clone();
    let (tx, rx) = async_channel::bounded(1);
    match thread::Builder::new()
        .name("settings-save".into())
        .spawn(move || {
            let _ = tx.try_send(draft.prepare_save());
        }) {
        Ok(job) => *worker.borrow_mut() = Some(job),
        Err(error) => {
            ui.set_status(format!("无法启动保存任务：{error}").into());
            return;
        }
    }
    ui.set_saving(true);
    ui.set_editable(false);
    ui.set_status("正在检查文件夹并保存设置…".into());
    let timeout = rx.clone();
    slint::Timer::single_shot(SAVE_LIMIT, move || {
        timeout.close();
    });
    let weak = ui.as_weak();
    let state = state.clone();
    let update_directory = update_directory.to_path_buf();
    let broker = broker.clone();
    if let Err(error) = slint::spawn_local(async move {
        let prepared = rx
            .recv()
            .await
            .unwrap_or_else(|_| Err("磁盘操作超时或中断，未替换配置。请检查目录后重试。".into()));
        let Some(ui) = weak.upgrade() else { return };
        ui.set_saving(false);
        ui.set_editable(true);
        let mut guard = state.borrow_mut();
        let Some(current) = guard.as_mut() else {
            return;
        };
        match prepared.and_then(|save| current.document.commit(save)) {
            Ok(()) => {
                if current.finish_save(&ui, &update_directory, &broker, apply, warnings)
                    && close_after_save
                {
                    let _ = slint::quit_event_loop();
                }
            }
            Err(error) => ui.set_status(format!("保存失败：{error}").into()),
        }
    }) {
        ui.set_saving(false);
        ui.set_editable(true);
        ui.set_status(format!("无法等待保存任务：{error}").into());
    }
}
