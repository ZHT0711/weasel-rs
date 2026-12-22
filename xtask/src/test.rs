//! 交叉编译 x64 测试，经 WSL interop 作为 Windows 程序运行。

use anyhow::{Context, Result};
use serde_json::Value;

use crate::{
    build::SETTINGS_LINK_ARGS,
    toolchain::Toolchain,
    util::{self, X64, run, step},
};

const RUNNER_VARIABLE: &str = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER";

pub fn workspace(toolchain: &Toolchain) -> Result<()> {
    let runner = toolchain.windows_runner()?;

    step("测试 workspace");
    let others = run(toolchain
        .xwin("test", X64)
        .args([
            "--workspace",
            "--exclude",
            "weasel-settings",
            "--no-fail-fast",
        ])
        .env(RUNNER_VARIABLE, &runner));

    // cargo rustc 只能编译测试程序，需要从 JSON 消息中找到它再运行。
    step("测试 weasel-settings");
    let messages = util::capture(
        toolchain
            .xwin("rustc", X64)
            .args(["-p", "weasel-settings", "--bin", "weasel-settings"])
            .args(["--profile", "test"])
            .arg("--message-format=json-render-diagnostics")
            .args(SETTINGS_LINK_ARGS),
    )?;
    let binary = messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| message["target"]["name"] == "weasel-settings")
        .find_map(|message| message["executable"].as_str().map(str::to_owned))
        .context("未找到 weasel-settings 的测试程序")?;
    let settings = run(util::command(&runner)
        .arg(binary)
        .current_dir(util::root().join("settings")));

    others.and(settings)
}
