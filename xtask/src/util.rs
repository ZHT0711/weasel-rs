use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};

pub const X64: &str = "x86_64-pc-windows-msvc";
pub const X86: &str = "i686-pc-windows-msvc";
pub const WASM: &str = "wasm32-unknown-unknown";

pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives inside the repository")
}

pub fn release_dir(target: &str) -> PathBuf {
    root().join("target").join(target).join("release")
}

pub fn step(message: &str) {
    println!("==> {message}");
}

pub fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command.current_dir(root());
    command
}

pub fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("无法启动 {command:?}"))?;
    ensure!(status.success(), "命令失败（{status}）: {command:?}");
    Ok(())
}

pub fn capture(command: &mut Command) -> Result<String> {
    command.stderr(std::process::Stdio::inherit());
    let output = command
        .output()
        .with_context(|| format!("无法启动 {command:?}"))?;
    ensure!(
        output.status.success(),
        "命令失败（{}）: {command:?}",
        output.status
    );
    String::from_utf8(output.stdout).context("命令输出不是 UTF-8")
}

pub fn find_program(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
}

pub fn require_programs(names: &[&str]) -> Result<()> {
    let missing: Vec<_> = names
        .iter()
        .filter(|name| find_program(name).is_none())
        .copied()
        .collect();
    ensure!(missing.is_empty(), "缺少工具: {}", missing.join(", "));
    Ok(())
}

pub fn copy_into(file: &Path, directory: &Path) -> Result<()> {
    let name = file.file_name().context("路径缺少文件名")?;
    std::fs::copy(file, directory.join(name))
        .with_context(|| format!("无法复制 {}", file.display()))?;
    Ok(())
}
