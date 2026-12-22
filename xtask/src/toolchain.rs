use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::Command,
};

use anyhow::{Context, Result, ensure};

use crate::{BuildOptions, util};

const DEFAULT_APPCAST_URL: &str = "https://rimers.sigsegv.top/appcast.xml";
const DEFAULT_PUBLIC_KEY: &str = "GAmmGQQoLRtAPyTj3s2gtK9NfVnlcqPHaGJbDF3Zc9E=";

pub struct Toolchain {
    variables: Vec<(&'static str, String)>,
}

impl Toolchain {
    pub fn new(options: BuildOptions) -> Result<Self> {
        check_prerequisites(options.skip_theme_wasm)?;
        let inherit =
            |name, fallback: &str| (name, env::var(name).unwrap_or_else(|_| fallback.to_owned()));
        let mut variables = vec![
            inherit("WINSPARKLE_APPCAST_URL", DEFAULT_APPCAST_URL),
            inherit("WINSPARKLE_PUBLIC_KEY", DEFAULT_PUBLIC_KEY),
            ("XWIN_ARCH", "x86,x86_64".to_owned()),
            (
                "CARGO_TARGET_DIR",
                util::root().join("target").display().to_string(),
            ),
            ("WEASEL_RENDERER_UIACCESS", "0".to_owned()),
        ];
        if options.dev {
            variables.push(("CARGO_INCREMENTAL", "1".to_owned()));
        }
        // rust-lld 不带 libxml2，嵌入清单需要 mt.exe；系统 lld-link 可自行合并清单。
        if util::find_program("lld-link").is_none() {
            let path = env::var_os("PATH").unwrap_or_default();
            let directories = [link_versioned_lld()?]
                .into_iter()
                .chain(env::split_paths(&path));
            let joined = env::join_paths(directories)?;
            variables.push((
                "PATH",
                joined.into_string().ok().context("PATH 不是 UTF-8")?,
            ));
        }
        Ok(Self { variables })
    }

    pub fn cargo(&self, arguments: &[&str]) -> Command {
        let mut command = util::command("cargo");
        command
            .args(arguments)
            .env_remove("WEASEL_TIP_ENTRY_DLL")
            .envs(self.variables.iter().map(|(k, v)| (k, v)));
        command
    }

    pub fn xwin(&self, subcommand: &str, target: &str) -> Command {
        self.cargo(&["xwin", subcommand, "--locked", "--target", target])
    }

    /// 生成供 cargo 调用的 Windows 程序运行器：lld-link 的产物没有可执行位。
    pub fn windows_runner(&self) -> Result<PathBuf> {
        let runner = tools_dir()?.join("run-windows");
        fs::write(&runner, "#!/bin/sh\nchmod +x \"$1\" && exec \"$@\"\n")?;
        fs::set_permissions(&runner, fs::Permissions::from_mode(0o755))?;
        Ok(runner)
    }
}

fn check_prerequisites(skip_theme_wasm: bool) -> Result<()> {
    util::require_programs(&[
        "cargo-xwin",
        "rustup",
        "clang-cl",
        "llvm-rc",
        "llvm-lib",
        "node",
        "git",
        "curl",
        "sha256sum",
        "7z",
        "unzip",
    ])?;
    let mut targets = vec![util::X64, util::X86];
    if !skip_theme_wasm {
        util::require_programs(&["npm"])?;
        targets.push(util::WASM);
    }
    let installed = util::capture(util::command("rustup").args(["target", "list", "--installed"]))?;
    let missing: Vec<_> = targets
        .into_iter()
        .filter(|target| !installed.lines().any(|line| line == *target))
        .collect();
    ensure!(
        missing.is_empty(),
        "缺少 Rust target: rustup target add {}",
        missing.join(" ")
    );
    Ok(())
}

fn tools_dir() -> Result<PathBuf> {
    let directory = util::root().join("target/wsl-tools");
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// 把版本最高的 `lld-link-N` 链接为 `lld-link`，返回链接所在目录。
fn link_versioned_lld() -> Result<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let (_, linker) = env::split_paths(&path)
        .filter_map(|directory| fs::read_dir(directory).ok())
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let version: u32 = entry
                .file_name()
                .to_str()?
                .strip_prefix("lld-link-")?
                .parse()
                .ok()?;
            Some((version, entry.path()))
        })
        .max()
        .context("缺少 lld-link，请安装 lld")?;
    let directory = tools_dir()?;
    let link = directory.join("lld-link");
    if link.is_symlink() {
        fs::remove_file(&link)?;
    }
    symlink(linker, link)?;
    Ok(directory)
}
