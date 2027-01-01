//! Windows 渲染器程序入口：区分主题预览与实时呈现并启动相应服务。
//!
//! 进程实例按运行模式分别互斥。
#![windows_subsystem = "windows"]

use weasel_theme_api as theme_api;
use weasel_theme_support::{appearance, bindings, d2d_bindings, presentation};

mod diagnostics;
mod notifications;
mod preview;
mod preview_window;
mod rpc;
mod state;
mod theme_adapter;
mod theme_dll;
mod ui_runtime;
mod watchdog;

const EXIT_FAILURE: u32 = 1;

/// 解析启动参数、取得模式专属进程实例并运行预览或实时渲染服务。
fn main() {
    let launch = match weasel_common::service_owner::take_launch_args(std::env::args_os().skip(1))
        .map_err(|error| error.to_string())
        .and_then(preview::parse_args)
    {
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("weasel-renderer: {error}");
            std::process::exit(1);
        }
    };
    let component = match &launch {
        preview::LaunchMode::Live => "renderer",
        preview::LaunchMode::Preview { .. } => "renderer-preview",
    };
    let _instance = match weasel_common::process::SingleInstance::acquire(component) {
        Ok(instance) => instance,
        Err(error) => {
            eprintln!("weasel-renderer: {error}");
            return;
        }
    };
    diagnostics::initialize();
    diagnostics::record(format_args!("starting (mode={launch:?})"));
    let result = match launch {
        preview::LaunchMode::Live => rpc::run(),
        preview::LaunchMode::Preview { config_path } => preview::run(config_path),
    };
    if let Err(error) = result {
        diagnostics::record(format_args!("{error}"));
        // 跳过 DLL 清理直接退出，避免被卡住的 UI 线程阻塞
        watchdog::terminate(EXIT_FAILURE);
    }
    diagnostics::record(format_args!("stopped"));
}
