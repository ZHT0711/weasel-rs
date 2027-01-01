//! 配置描述仅启动时读取；主题选择只改变单页分区显隐。
#![windows_subsystem = "windows"]
mod app_options;
mod backdrop;
mod bindings;
mod broker;
mod catalog;
mod colors;
mod config;
mod folder_picker;
mod form;
mod frame;
mod importer;
mod metadata;
mod preview;
mod running_apps;
mod save;
mod updater;
mod wasm_modules;
use form::{Entry, Field};
use slint::{CloseRequestResponse, ComponentHandle, Model, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};
use weasel_common::{process::RuntimePaths, user_error::UserError};
slint::include_modules!();

/// 设置窗口的运行时模型；仅在 Slint 事件循环线程内访问。
///
/// `document` 保存基础配置与用户覆盖，`fields`/`owners` 将 UI 行映射回目录分区；
/// `changed` 用于限定保存前的分区校验，`invalid` 和 `module_errors` 阻止保存。
struct State {
    /// 已加载的配置文档，包含基础值及待保存的用户补丁。
    document: config::Document,
    /// 配置项目录及其分区元数据。
    catalog: catalog::Catalog,
    /// 与完整 UI 行模型按索引对应的编辑字段。
    fields: Vec<Entry>,
    /// 每个字段所属的目录分区索引，与 `fields` 同步增长。
    owners: Vec<usize>,
    /// 自上次成功保存以来发生改动的分区索引。
    changed: HashSet<usize>,
    /// 当前无效字段索引到错误消息的映射；非空时禁止保存。
    invalid: HashMap<usize, String>,
    /// 以“模块 ID/键”标识的无效模块编辑。
    module_errors: HashSet<String>,
    /// 最近成功读取的自动更新设置；读取失败时为 `None`，此项不可编辑。
    auto_update_saved: Option<bool>,
    /// 界面当前选择的自动更新值，成功写入后同步到 `auto_update_saved`。
    auto_update_pending: bool,
}
impl SettingField {
    /// 从文档同步控件。仅在初次显示、恢复继承或其他控件修改文档时调用，保留输入中的原文。
    fn sync(&mut self, entry: &Entry, patch: &serde_json::Value) {
        self.error = "".into();
        let current = form::at(patch, &entry.path);
        self.overridden = current.is_some();
        let value = current.unwrap_or(&entry.inherited);
        self.editor = match &entry.field {
            Field::Boolean => {
                self.checked = value == true;
                Editor::Toggle
            }
            Field::Choice(choices)
            | Field::NumberChoice {
                presets: choices, ..
            } => {
                let mut labels: Vec<slint::SharedString> = choices
                    .iter()
                    .map(|choice| choice.label.as_str().into())
                    .collect();
                let selected = choices.iter().position(|choice| &choice.value == value);
                let editor = if let Field::NumberChoice { custom_default, .. } = &entry.field {
                    self.selected = selected.unwrap_or(choices.len()) as i32;
                    labels.push("自定义".into());
                    self.text = if value.is_number() {
                        value.to_string()
                    } else {
                        custom_default.to_string()
                    }
                    .into();
                    Editor::NumberChoice
                } else {
                    self.selected = selected.map_or(-1, |i| i as i32);
                    Editor::Choice
                };
                self.choices = Rc::new(VecModel::from(labels)).into();
                editor
            }
            Field::Directory => {
                self.text = form::display(value).into();
                Editor::Directory
            }
            Field::Text => {
                self.text = form::display(value).into();
                Editor::TextInput
            }
            Field::Json { .. } if entry.path == ["app_options"] => Editor::AppOptions,
            Field::Json { .. } if entry.path == ["themeSettings", "wasm", "modules"] => {
                Editor::WasmModules
            }
            Field::Json { multiline: true } => {
                self.text = serde_json::to_string_pretty(value)
                    .unwrap_or_else(|_| value.to_string())
                    .into();
                Editor::Multiline
            }
            Field::Json { multiline: false } => {
                self.text = value.to_string().into();
                Editor::TextInput
            }
            Field::Color {
                allow_system,
                adaptive,
            } => {
                self.allow_system_color = *allow_system;
                self.adaptive_color = *adaptive;
                self.text = value.to_string().into();
                Editor::ColorInput
            }
        };
    }
}

impl State {
    /// 根据有效配置重建应用选项行，并保留已有行的展开状态。
    ///
    /// 遇到非对象配置、超过 256 项或无效布尔值时返回错误，不提交部分模型。
    fn show_apps(&self, ui: &SettingsWindow) -> Result<(), String> {
        let effective = self.document.effective();
        let snapshot = weasel_common::settings::ConfigSnapshot::new(effective.clone());
        let Some(items) = effective["app_options"].as_object() else {
            if effective["app_options"].is_null() {
                ui.set_apps(Default::default());
                return Ok(());
            }
            return Err("app_options 必须为对象".into());
        };
        if items.len() > 256 {
            return Err("应用项最多 256 个".into());
        }
        let old = ui.get_apps();
        let expanded: HashSet<String> = (0..old.row_count())
            .filter_map(|i| old.row_data(i))
            .filter(|r| r.expanded)
            .map(|r| r.name.to_string())
            .collect();
        let mut rows = Vec::new();
        for (name, config) in items {
            if !config.is_object() {
                return Err(format!("app_options.{name} 必须为对象"));
            }
            let patch = &self.document.patch["app_options"][name];
            let mut options = Vec::new();
            for (key, title) in [
                ("ascii_mode", "默认英文模式"),
                ("inline_preedit", "内联预编辑"),
                ("vim_mode", "Vim 模式"),
            ] {
                let checked = if key == "vim_mode" {
                    snapshot
                        .optional_app_bool(name, key)
                        .map_err(|error| format!("{name}.{key}: {error}"))?
                        .unwrap_or(false)
                } else {
                    snapshot
                        .app_bool(name, key)
                        .map_err(|error| format!("{name}.{key}: {error}"))?
                };
                options.push(AppOption {
                    key: key.into(),
                    title: title.into(),
                    checked,
                    overridden: patch.get(key).is_some(),
                    description: format!(
                        "{}\n{}",
                        if patch.get(key).is_some() {
                            "用户指定；恢复继承会清除此覆盖。"
                        } else if config.get(key).is_some() {
                            "程序配置已指定此应用选项。"
                        } else if key == "vim_mode" {
                            "未指定：默认关闭。"
                        } else {
                            "未指定：继承全局设置，随全局设置变化。"
                        },
                        if key == "ascii_mode" {
                            "首次激活时使用英文模式；启用共享中英文状态时以共享状态为准。"
                        } else if key == "inline_preedit" {
                            "在应用文本框内显示预编辑；关闭时由支持此功能的主题显示。"
                        } else {
                            "未处于组字状态时，按 Escape、Ctrl+[ 或 Ctrl+C 自动切换为英文模式并透传给宿主程序。"
                        }
                    )
                    .into(),
                });
            }
            rows.push(AppEntry {
                name: name.clone().into(),
                expanded: expanded.contains(name),
                overridden: self.document.patch["app_options"].get(name).is_some(),
                options: Rc::new(VecModel::from(options)).into(),
            });
        }
        ui.set_apps(Rc::new(VecModel::from(rows)).into());
        Ok(())
    }
    /// 判断目录分区是否匹配当前主题及可选的 WASM 主题挂载条件。
    fn visible(&self, index: usize, value: &serde_json::Value) -> bool {
        let mount = &self.catalog.sections[index].mount;
        mount.is_empty()
            || (value["theme"].as_str() == mount.get(1).map(String::as_str)
                && (mount.len() < 5
                    || value["themeSettings"]["wasm"]["theme"].as_str()
                        == mount.get(3).map(String::as_str)))
    }
    /// 按目录生成完整字段模型和过滤后的可见模型，并同步应用及 WASM 模块行。
    ///
    /// 字段、所有者映射与 UI 源索引保持同序。此方法会向字段和所有者列表追加内容，
    /// 因此应在新建状态时调用；模型生成失败时返回错误。
    fn show(&mut self, ui: &SettingsWindow) -> Result<(), String> {
        let mut rows = Vec::new();
        let effective = self.document.effective();
        for (index, section) in self.catalog.sections.iter().enumerate() {
            let shown = self.visible(index, &effective);
            for (offset, entry) in form::fields(section, &self.document)?
                .into_iter()
                .enumerate()
            {
                let mut row = SettingField {
                    source_index: self.fields.len() as i32,
                    section: if offset == 0 {
                        section.title.clone().into()
                    } else {
                        "".into()
                    },
                    shown,
                    title: entry.title.as_str().into(),
                    key: entry.key.as_str().into(),
                    description: entry.description.as_str().into(),
                    ..Default::default()
                };
                row.sync(&entry, &self.document.patch);
                rows.push(row);
                self.fields.push(entry);
                self.owners.push(index);
            }
        }
        let model = Rc::new(VecModel::from(rows));
        // 不向布局传递隐藏行，避免空 VerticalBox 的默认 padding/spacing 累积。
        // 保留源索引，过滤后的行号不能用作编辑草稿的索引。
        ui.set_visible_fields(
            Rc::new(slint::FilterModel::new(
                model.clone(),
                |row: &SettingField| row.shown,
            ))
            .into(),
        );
        ui.set_fields(model.into());
        self.show_apps(ui)?;
        wasm_modules::show(self, ui)?;
        Ok(())
    }
    /// 若仍存在无效字段或模块错误，返回包含总数的状态提示。
    fn validation_summary(&self) -> Option<String> {
        let total = self.invalid.len() + self.module_errors.len();
        if total == 0 {
            return None;
        }
        let effective = self.document.effective();
        let hidden = self
            .invalid
            .keys()
            .filter(|&&index| {
                self.owners
                    .get(index)
                    .is_some_and(|&owner| !self.visible(owner, &effective))
            })
            .count();
        format_validation_summary(total, hidden)
    }

    /// 优先显示当前仍存在的校验错误计数，否则显示常规状态消息。
    fn set_status_or_validation(&self, ui: &SettingsWindow, message: &str) {
        if let Some(summary) = self.validation_summary() {
            ui.set_status(summary.into());
        } else {
            ui.set_status(message.into());
        }
    }

    /// 原位更新字段行的可见标志，不重建模型或改变编辑索引。
    fn update_visibility(&self, ui: &SettingsWindow) {
        let model = ui.get_fields();
        let effective = self.document.effective();
        for (index, &owner) in self.owners.iter().enumerate() {
            if let Some(mut row) = model.row_data(index) {
                let shown = self.visible(owner, &effective);
                if row.shown != shown {
                    row.shown = shown;
                    model.set_row_data(index, row);
                }
            }
        }
    }
}

/// 初始化原生窗口后启动 Slint 事件循环；配置目录在后台线程读取。
///
/// 所有 UI 状态和回调均留在事件循环线程，后台任务通过容量为 1 的通道回传结果。
/// 返回窗口初始化、线程创建或事件循环产生的错误。
fn main() -> Result<(), Box<dyn std::error::Error>> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("skia".into())
        .with_winit_window_attributes_hook(|attributes| {
            use slint::winit_030::winit::platform::windows::{
                BackdropType, WindowAttributesExtWindows,
            };
            // 在 Winit 创建 HWND 时设置材质，早于渲染表面初始化。
            attributes
                .with_enabled_buttons(
                    slint::winit_030::winit::window::WindowButtons::MINIMIZE
                        | slint::winit_030::winit::window::WindowButtons::CLOSE,
                )
                .with_transparent(backdrop::supported())
                .with_system_backdrop(if backdrop::supported() {
                    BackdropType::MainWindow
                } else {
                    BackdropType::None
                })
        })
        .select()?;
    let window = SettingsWindow::new()?;
    // 首帧就以透明背景初始化渲染表面；apply 失败时恢复纯色。
    window.set_mica_enabled(backdrop::supported());
    colors::install(&window);
    let paths = RuntimePaths::discover()?;
    window.set_config_path(
        paths
            .user_data
            .join("weasel.custom.json")
            .display()
            .to_string()
            .into(),
    );
    folder_picker::install(&window, paths.user_data.clone());
    let state = Rc::new(RefCell::new(None::<State>));
    let preview_session = Rc::new(RefCell::new(preview::PreviewSession::new(
        paths.executable_directory.clone(),
    )));
    let pending_import = Rc::new(RefCell::new(None::<importer::ImportPreview>));
    {
        let state = state.clone();
        let preview_session = preview_session.clone();
        let weak = window.as_weak();
        window.on_preview(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let guard = state.borrow();
            let Some(state) = guard.as_ref() else {
                return;
            };
            if !state.invalid.is_empty() || !state.module_errors.is_empty() {
                ui.set_status("当前存在无效字段，请修复后再预览外观。".into());
                return;
            }
            let effective = state.document.effective();
            match preview_session.borrow_mut().launch(&effective) {
                Ok(message) => ui.set_status(message.into()),
                Err(error) => ui.set_status(error.into()),
            }
        });
    }
    {
        let state = state.clone();
        let preview_session = preview_session.clone();
        let weak = window.as_weak();
        window.on_changed(move |index, selected, text| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut guard = state.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return;
            };
            let Some(entry) = state.fields.get(index as usize) else {
                return;
            };
            let owner = state.owners[index as usize];
            let directory = entry.path == ["user_data_dir"];
            let result = entry
                .field
                .value(selected, text.as_str())
                .and_then(|value| {
                    if let Some(ref candidate) = value {
                        let section = &state.catalog.sections[owner];
                        let local_path = entry
                            .path
                            .strip_prefix(section.mount.as_slice())
                            .unwrap_or(&entry.path);
                        section.metadata.validate_field(local_path, candidate)?;
                    }
                    form::assign(&mut state.document.patch, &entry.path, value)
                });
            state.changed.insert(owner);
            let error_text = result.as_ref().err().cloned();
            let model = ui.get_fields();
            if let Some(mut row) = model.row_data(index as usize) {
                if selected == 0 {
                    row.sync(entry, &state.document.patch);
                } else {
                    row.selected = selected - 1;
                    row.checked = selected == 2;
                    row.overridden = true;
                    row.text = text;
                }
                row.error = error_text.as_deref().unwrap_or("").into();
                model.set_row_data(index as usize, row);
            }
            ui.set_dirty(true);
            match result {
                Ok(()) => {
                    state.invalid.remove(&(index as usize));
                    state.set_status_or_validation(&ui, "有未保存的修改。");
                    // 方案路径不影响主题挂载和应用选项，逐字输入时只更新这一行。
                    if !directory {
                        state.update_visibility(&ui);
                        if let Some(summary) = state.validation_summary() {
                            ui.set_status(summary.into());
                        }
                        if let Err(error) = state.show_apps(&ui) {
                            ui.set_status(error.into());
                        }
                        if let Err(error) = wasm_modules::show(state, &ui) {
                            ui.set_status(error.into());
                        }
                        if state.invalid.is_empty() && state.module_errors.is_empty() {
                            preview_session
                                .borrow_mut()
                                .schedule_sync(state.document.effective());
                        }
                    }
                }
                Err(error) => {
                    state.invalid.insert(index as usize, error.clone());
                    let summary = state
                        .validation_summary()
                        .unwrap_or_else(|| "配置存在错误，请修正后再保存。".into());
                    ui.set_status(format!("{summary} 当前错误：{error}").into());
                }
            }
            ui.set_invalid(!state.invalid.is_empty() || !state.module_errors.is_empty());
        });
    }
    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_update_changed(move |checked| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let mut guard = state.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if let Some(saved) = state.auto_update_saved {
                state.auto_update_pending = checked;
                let dirty = !state.changed.is_empty() || checked != saved;
                ui.set_dirty(dirty);
                state.set_status_or_validation(
                    &ui,
                    if dirty {
                        "有未保存修改；可仅保存或保存并应用。"
                    } else {
                        "自动检查更新设置未更改。"
                    },
                );
            }
        });
    }
    let (broker_handle, broker_receiver) = broker::channel();
    save::install(
        &window,
        state.clone(),
        paths.executable_directory.clone(),
        broker_handle.clone(),
    );
    window.set_status("正在读取配置描述…".into());
    {
        let state = state.clone();
        let preview_session = preview_session.clone();
        let weak = window.as_weak();
        window.on_module_action(move |kind, id, key, value| {
            let Some(ui) = weak.upgrade() else {
                return "设置窗口不可用".into();
            };
            let mut guard = state.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return "配置尚未加载".into();
            };
            let error_key = format!("{id}/{key}");
            if let Err(error) = wasm_modules::action(state, &kind, &id, &key, &value) {
                if kind == "set" {
                    state.module_errors.insert(error_key);
                    ui.set_invalid(true);
                    if let Some(summary) = state.validation_summary() {
                        ui.set_status(format!("{summary} 当前错误：{error}").into());
                    }
                }
                return error.into();
            }
            if kind == "remove" {
                state
                    .module_errors
                    .retain(|k| !k.starts_with(&format!("{id}/")));
            } else {
                state.module_errors.remove(&error_key);
            }
            ui.set_invalid(!state.invalid.is_empty() || !state.module_errors.is_empty());
            state.changed.insert(0);
            ui.set_dirty(true);
            // 模块操作只同步受影响的控件，保留其他字段的未完成输入。
            let model = ui.get_fields();
            for (i, entry) in state.fields.iter().enumerate() {
                let removed = kind == "remove"
                    && entry.path.len() >= 5
                    && entry.path[..3] == ["themeSettings", "wasm", "modules"]
                    && entry.path[3] == id.as_str();
                let selected = kind == "select" && entry.path == ["themeSettings", "wasm", "theme"];
                if removed || selected {
                    state.invalid.remove(&i);
                    if let Some(mut row) = model.row_data(i) {
                        row.sync(entry, &state.document.patch);
                        model.set_row_data(i, row);
                    }
                }
            }
            state.update_visibility(&ui);
            ui.set_invalid(!state.invalid.is_empty() || !state.module_errors.is_empty());
            if let Err(error) = wasm_modules::show(state, &ui) {
                return error.into();
            }
            if state.invalid.is_empty() && state.module_errors.is_empty() {
                preview_session
                    .borrow_mut()
                    .schedule_sync(state.document.effective());
            }
            state.set_status_or_validation(
                &ui,
                "有未保存修改；新增模块或变更路径后需重新打开设置加载描述。",
            );
            "".into()
        });
    }
    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_refresh_running_apps(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let existing: HashSet<String> = state
                .borrow()
                .as_ref()
                .and_then(|s| s.document.effective()["app_options"].as_object().cloned())
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            let candidates: Vec<slint::SharedString> = running_apps::list_candidates(&existing)
                .into_iter()
                .map(Into::into)
                .collect();
            ui.set_running_apps(Rc::new(VecModel::from(candidates)).into());
        });
    }
    {
        let state = state.clone();
        let pending_import = pending_import.clone();
        let weak = window.as_weak();
        window.on_import_weasel(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            ui.set_import_set_user_data_dir(false);
            let Some(dir) = importer::detect_default_weasel_dir() else {
                *pending_import.borrow_mut() = None;
                clear_import_ui(&ui);
                return;
            };
            let guard = state.borrow();
            let Some(state) = guard.as_ref() else {
                return;
            };
            load_import_preview(&ui, &dir, &state.document, &pending_import);
        });
    }
    {
        let state = state.clone();
        let pending_import = pending_import.clone();
        let weak = window.as_weak();
        window.on_import_browse_folder(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_picking_directory() {
                return;
            }
            let Some(owner) = folder_picker::window_hwnd(&ui) else {
                ui.set_import_error("无法获取设置窗口句柄。".into());
                return;
            };
            let initial = pending_import
                .borrow()
                .as_ref()
                .map(|preview| preview.source_dir.clone())
                .or_else(importer::detect_default_weasel_dir);
            ui.set_picking_directory(true);
            let weak = ui.as_weak();
            let state = state.clone();
            let pending_import = pending_import.clone();
            if let Err(error) = slint::spawn_local(async move {
                let picked = folder_picker::pick_folder(
                    owner,
                    "选择官方小狼毫配置文件夹",
                    "选择此文件夹",
                    initial.as_deref(),
                )
                .await;
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                ui.set_picking_directory(false);
                match picked {
                    Ok(Some(path)) if !path.is_empty() => {
                        let guard = state.borrow();
                        if let Some(state) = guard.as_ref() {
                            load_import_preview(
                                &ui,
                                std::path::Path::new(&path),
                                &state.document,
                                &pending_import,
                            );
                        }
                    }
                    Ok(_) => {}
                    Err(error) => ui.set_import_error(format!("无法选择文件夹：{error}").into()),
                }
            }) {
                ui.set_picking_directory(false);
                ui.set_import_error(format!("无法启动文件夹选择器：{error}").into());
            }
        });
    }
    {
        let pending_import = pending_import.clone();
        let weak = window.as_weak();
        window.on_import_cancel(move || {
            *pending_import.borrow_mut() = None;
            if let Some(ui) = weak.upgrade() {
                clear_import_ui(&ui);
            }
        });
    }
    {
        let state = state.clone();
        let pending_import = pending_import.clone();
        let preview_session = preview_session.clone();
        let weak = window.as_weak();
        window.on_import_confirm(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Some(preview) = pending_import.borrow_mut().take() else {
                return;
            };
            let set_user_data_dir = ui.get_import_set_user_data_dir();
            let mut guard = state.borrow_mut();
            let Some(state) = guard.as_mut() else {
                return;
            };
            if let Err(error) =
                importer::apply_import(&mut state.document, &preview, set_user_data_dir)
            {
                ui.set_status(format!("导入失败：{error}").into());
                return;
            }
            state.changed.insert(0);
            let model = ui.get_fields();
            for (i, entry) in state.fields.iter().enumerate() {
                if let Some(mut row) = model.row_data(i) {
                    row.sync(entry, &state.document.patch);
                    model.set_row_data(i, row);
                }
            }
            state.invalid.clear();
            ui.set_invalid(!state.module_errors.is_empty());
            state.update_visibility(&ui);
            if let Err(error) = state.show_apps(&ui) {
                ui.set_status(error.into());
                return;
            }
            ui.set_dirty(true);
            if state.invalid.is_empty() && state.module_errors.is_empty() {
                preview_session
                    .borrow_mut()
                    .schedule_sync(state.document.effective());
            }
            state.set_status_or_validation(
                &ui,
                "已将官方小狼毫配置导入草稿；请核对后点击“仅保存”或“保存并应用”。",
            );
            clear_import_ui(&ui);
        });
    }
    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_app_add(move |name| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            if let Some(state) = state.borrow_mut().as_mut() {
                let result = app_options::add(&mut state.document, name.as_str());
                if let Err(error) = result {
                    ui.set_app_add_error(error.into());
                    return false;
                }
                ui.set_app_add_error("".into());
                let added = true;
                finish_app_edit(state, &ui, Ok(()));
                if added {
                    let model = ui.get_apps();
                    for i in 0..model.row_count() {
                        if let Some(mut row) = model.row_data(i)
                            && row.name.as_str() == name.trim()
                        {
                            row.expanded = true;
                            model.set_row_data(i, row);
                            break;
                        }
                    }
                }
                return added;
            }
            false
        });
    }
    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_app_remove(move |name| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if let Some(state) = state.borrow_mut().as_mut() {
                let result = app_options::remove(&mut state.document, name.as_str());
                finish_app_edit(state, &ui, result);
            }
        });
    }
    {
        let state = state.clone();
        let weak = window.as_weak();
        window.on_app_edit(move |name, key, value, reset| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if let Some(state) = state.borrow_mut().as_mut() {
                let result = app_options::edit(
                    &mut state.document,
                    name.as_str(),
                    key.as_str(),
                    if reset { None } else { Some(value) },
                );
                finish_app_edit(state, &ui, result);
            }
        });
    }
    let weak = window.as_weak();
    let (tx, rx) = std::sync::mpsc::sync_channel::<
        Result<(config::Document, catalog::Catalog, Result<bool, UserError>), String>,
    >(1);
    window.on_loaded(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let Ok(result) = rx.try_recv() else {
            return;
        };
        match result {
            Ok((document, catalog, auto_update)) => {
                let (auto_update_saved, update_status) = match auto_update {
                    Ok(enabled) => (Some(enabled), String::new()),
                    Err(error) => (None, error.content()),
                };
                let mut next = State {
                    document,
                    catalog,
                    fields: vec![],
                    owners: vec![],
                    changed: HashSet::new(),
                    invalid: HashMap::new(),
                    module_errors: HashSet::new(),
                    auto_update_saved,
                    auto_update_pending: auto_update_saved.unwrap_or(false),
                };
                if let Err(error) = next.show(&ui) {
                    ui.set_status(error.into());
                    return;
                }
                ui.set_status(next.catalog.notices.join("\n").into());
                ui.set_update_available(auto_update_saved.is_some());
                ui.set_update_checked(next.auto_update_pending);
                ui.set_update_status(update_status.into());
                *state.borrow_mut() = Some(next);
                ui.set_editable(true);
            }
            Err(error) => ui.set_status(format!("加载失败：{error}").into()),
        }
    });
    let weak = window.as_weak();
    if let Err(error) = std::thread::Builder::new()
        .name("settings-catalog".into())
        .spawn(move || {
            let result = config::Document::load(&paths).and_then(|document| {
                catalog::load(&paths, &document).map(|catalog| {
                    let auto_update = updater::read(&paths.executable_directory);
                    (document, catalog, auto_update)
                })
            });
            if tx.send(result).is_ok() {
                let _ = weak.upgrade_in_event_loop(|ui| ui.invoke_loaded());
            }
        })
    {
        window.set_status(format!("无法启动读取任务：{error}").into());
    }
    {
        let weak = window.as_weak();
        window.window().on_close_requested(move || {
            let Some(ui) = weak.upgrade() else {
                return CloseRequestResponse::HideWindow;
            };
            request_window_close(&ui)
        });
    }
    {
        let weak = window.as_weak();
        window.on_request_close(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = request_window_close(&ui);
            }
        });
    }
    window.on_confirm_discard_close(|| {
        let _ = slint::quit_event_loop();
    });
    window.show()?;
    broker::install(&window, broker_handle, broker_receiver);
    backdrop::apply(&window);
    slint::run_event_loop()?;
    preview_session.borrow_mut().shutdown();
    Ok(())
}

fn clear_import_ui(ui: &SettingsWindow) {
    ui.set_import_source_dir("".into());
    ui.set_import_source_files("".into());
    ui.set_import_mapped_summary("".into());
    ui.set_import_skipped_summary("".into());
    ui.set_import_error("".into());
    ui.set_import_can_confirm(false);
    ui.set_import_set_user_data_dir(false);
}

fn load_import_preview(
    ui: &SettingsWindow,
    dir: &std::path::Path,
    doc: &config::Document,
    slot: &RefCell<Option<importer::ImportPreview>>,
) {
    ui.set_import_source_dir(dir.display().to_string().into());
    match importer::inspect_folder(dir, doc) {
        Ok(preview) => {
            ui.set_import_source_files(preview.source_files.join(" + ").into());
            ui.set_import_mapped_summary(preview.mapped_items.join("\n").into());
            ui.set_import_skipped_summary(preview.skipped_items.join("\n").into());
            ui.set_import_error("".into());
            ui.set_import_can_confirm(preview.has_changes());
            *slot.borrow_mut() = Some(preview);
        }
        Err(error) => {
            ui.set_import_source_files("".into());
            ui.set_import_mapped_summary("".into());
            ui.set_import_skipped_summary("".into());
            ui.set_import_error(error.into());
            ui.set_import_can_confirm(false);
            *slot.borrow_mut() = None;
        }
    }
}

/// 根据当前无效配置总数及隐藏分区中的错误数生成底部状态提示。
fn format_validation_summary(total: usize, hidden: usize) -> Option<String> {
    if total == 0 {
        return None;
    }
    if hidden > 0 {
        Some(format!(
            "还有 {total} 项配置存在错误（其中 {hidden} 项位于未显示主题分区中），请修正后再保存。"
        ))
    } else {
        Some(format!("还有 {total} 项配置存在错误，请修正后再保存。"))
    }
}

/// 统一处理所有窗口关闭请求：保存进行中提示等待，存在未保存修改时弹出确认框。
fn request_window_close(ui: &SettingsWindow) -> CloseRequestResponse {
    if ui.get_saving() {
        ui.set_status("正在保存设置，请等待保存完成后再关闭。".into());
        return CloseRequestResponse::KeepWindowShown;
    }
    if ui.get_dirty() {
        ui.invoke_show_close_confirm();
        return CloseRequestResponse::KeepWindowShown;
    }
    let _ = slint::quit_event_loop();
    CloseRequestResponse::HideWindow
}
/// 收尾应用选项编辑：成功时标记配置已修改并刷新行，失败时展示原始错误。
fn finish_app_edit(state: &mut State, ui: &SettingsWindow, result: Result<(), String>) {
    match result {
        Ok(()) => {
            state.changed.insert(0);
            ui.set_dirty(true);
            match state.show_apps(ui) {
                Ok(()) => state.set_status_or_validation(
                    ui,
                    "有未保存修改。清除应用覆盖后，安装配置中的应用项仍会保留。",
                ),
                Err(error) => ui.set_status(error.into()),
            }
        }
        Err(error) => ui.set_status(error.into()),
    }
}

#[test]
fn resetting_custom_number_restores_preset_and_default_input() {
    use serde_json::json;
    let entry = Entry {
        path: vec!["size".into()],
        key: "size".into(),
        title: "字号".into(),
        description: String::new(),
        inherited: json!("small"),
        field: Field::NumberChoice {
            presets: vec![form::Choice {
                label: "小".into(),
                value: json!("small"),
            }],
            custom_default: 14.0,
        },
    };
    let mut row = SettingField::default();
    let mut patch = json!({"size": 20});
    row.sync(&entry, &patch);
    assert_eq!(row.editor, Editor::NumberChoice);
    assert!(row.overridden);
    assert_eq!(row.selected, 1);
    assert_eq!(row.text, "20");

    form::assign(&mut patch, &entry.path, entry.field.value(0, "").unwrap()).unwrap();
    row.sync(&entry, &patch);
    assert!(!row.overridden);
    assert_eq!(row.selected, 0);
    assert_eq!(row.text, "14");
}

#[test]
fn sync_clears_inline_error_and_validation_summary_counts_invalid_items() {
    use serde_json::json;
    let entry = Entry {
        path: vec!["size".into()],
        key: "size".into(),
        title: "字号".into(),
        description: String::new(),
        inherited: json!(12),
        field: Field::Text,
    };
    let mut row = SettingField {
        error: "字号：数值不能小于 1".into(),
        ..Default::default()
    };
    row.sync(&entry, &json!({}));
    assert!(row.error.is_empty());

    assert_eq!(format_validation_summary(0, 0), None);
    let visible = format_validation_summary(1, 0).unwrap();
    assert!(visible.contains("1 项配置存在错误"), "got: {visible}");
    assert!(!visible.contains("未显示主题分区"));

    let with_hidden = format_validation_summary(3, 1).unwrap();
    assert!(
        with_hidden.contains("3 项配置存在错误"),
        "got: {with_hidden}"
    );
    assert!(
        with_hidden.contains("1 项位于未显示主题分区"),
        "got: {with_hidden}"
    );
}
