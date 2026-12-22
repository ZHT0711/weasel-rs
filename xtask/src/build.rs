//! 与 build-release.ps1 对应的 x64 构建。

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

use crate::{
    BuildOptions, deps,
    toolchain::Toolchain,
    util::{self, WASM, X64, X86, copy_into, run, step},
};

const NATIVE_THEMES: [&str; 4] = ["ten", "eleven", "abc", "void"];
/// skia 的 skunicode_icu.lib 与 windows-sys 重复导入系统 ICU，lld-link 默认视为错误。
pub const SETTINGS_LINK_ARGS: [&str; 3] = ["--", "-C", "link-arg=/FORCE:MULTIPLE"];
/// guest 的 package-lock.json 固定了该镜像；npm 12 默认拒绝异源 tarball。
const LOCKFILE_REGISTRY: &str = "registry.npmmirror.com";

pub fn all(toolchain: &Toolchain, options: BuildOptions) -> Result<()> {
    binaries(toolchain, options.skip_theme_wasm)?;
    uiaccess_renderer(toolchain)?;
    themes(options.skip_theme_wasm)?;
    if !options.skip_theme_wasm {
        wasm_guests(toolchain)?;
    }
    step("获取运行时依赖");
    deps::librime()?;
    deps::winsparkle()?;
    println!(
        "构建完成:\n  x64 组件: {}\n  x86 TIP:  {}",
        util::release_dir(X64).display(),
        util::release_dir(X86).join("weasel_tip.dll").display()
    );
    Ok(())
}

fn binaries(toolchain: &Toolchain, skip_theme_wasm: bool) -> Result<()> {
    step("构建 x86 TIP");
    run(toolchain
        .xwin("build", X86)
        .args(["--release", "-p", "weasel-tip"]))?;

    step("构建 x64 workspace");
    let mut workspace = toolchain.xwin("build", X64);
    workspace.args(["--release", "--workspace", "--exclude", "weasel-settings"]);
    if skip_theme_wasm {
        workspace.args(["--exclude", "weasel-theme-wasm"]);
    }
    run(&mut workspace)?;
    run(toolchain
        .xwin("rustc", X64)
        .args([
            "--release",
            "-p",
            "weasel-settings",
            "--bin",
            "weasel-settings",
        ])
        .args(SETTINGS_LINK_ARGS))?;
    copy_into(&util::root().join("weasel.json"), &util::release_dir(X64))
}

fn uiaccess_renderer(toolchain: &Toolchain) -> Result<()> {
    step("构建 UIAccess renderer");
    let release = util::release_dir(X64);
    let destination = release.join("uiaccess");
    fs::create_dir_all(&destination)?;
    let build = |uiaccess: &str| {
        run(toolchain
            .xwin("build", X64)
            .args(["--release", "-p", "weasel-renderer"])
            .env("WEASEL_RENDERER_UIACCESS", uiaccess))
    };
    let variant = build("1").and_then(|()| {
        ["weasel-renderer.exe", "weasel_renderer.pdb"]
            .iter()
            .try_for_each(|name| copy_into(&release.join(name), &destination))
    });
    // 无论成败都重新构建普通版本，避免把 UIAccess 版本当作主产物打包。
    let ordinary = build("0");
    variant.and(ordinary)
}

fn package_metadata(arguments: [&std::ffi::OsStr; 3]) -> Result<()> {
    run(util::command("node")
        .arg("scripts/package-theme-metadata.mjs")
        .args(arguments))
}

fn themes(skip_theme_wasm: bool) -> Result<()> {
    step("整理主题");
    let release = util::release_dir(X64);
    let destination = release.join("themes");
    fs::create_dir_all(&destination)?;
    for theme in ["abc", "eleven"] {
        package_metadata([
            "--native".as_ref(),
            format!("themes/{theme}/src/config.json").as_ref(),
            destination
                .join(format!("weasel_theme_{theme}.settings.json"))
                .as_ref(),
        ])?;
    }
    let wasm = (!skip_theme_wasm).then_some("wasm");
    for theme in NATIVE_THEMES.into_iter().chain(wasm) {
        for extension in ["dll", "pdb"] {
            let file = release.join(format!("weasel_theme_{theme}.{extension}"));
            copy_into(&file, &destination)?;
        }
    }
    Ok(())
}

fn wasm_guests(toolchain: &Toolchain) -> Result<()> {
    let destination = util::root().join("artifacts/theme-wasm");
    fs::create_dir_all(&destination)?;
    let mut guests = Vec::new();
    for entry in fs::read_dir(util::root().join("themes/wasm"))? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("theme-") {
            guests.push(entry.path());
        }
    }
    guests.sort();

    for guest in guests {
        let name = guest.file_name().context("guest 缺少目录名")?;
        step(&format!("构建 WASM 主题: {}", name.to_string_lossy()));
        let module = if guest.join("Cargo.toml").is_file() {
            rust_guest(toolchain, &guest)?
        } else {
            assemblyscript_guest(&guest)?
        };
        ensure!(module.is_file(), "缺少 WASM 产物: {}", module.display());
        if guest.join("config.richschema.json").is_file() {
            package_metadata([
                "--wasm".as_ref(),
                module.as_ref(),
                guest.join("config.json").as_ref(),
            ])?;
        }
        copy_into(&module, &destination)?;
        let assets = guest.join("assets");
        if assets.is_dir() {
            let name = module.file_stem().context("WASM 产物缺少文件名")?;
            let target = destination.join(name).with_extension("assets");
            fs::create_dir_all(&target)?;
            run(util::command("cp")
                .arg("-r")
                .arg(assets.join("."))
                .arg(target))?;
        }
    }
    Ok(())
}

fn rust_guest(toolchain: &Toolchain, guest: &Path) -> Result<PathBuf> {
    let metadata = util::capture(
        toolchain
            .cargo(&["metadata", "--no-deps", "--format-version", "1", "--locked"])
            .current_dir(guest),
    )?;
    let metadata: Value = serde_json::from_str(&metadata)?;
    let manifest = guest.join("Cargo.toml");
    let libraries: Vec<&str> = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|package| package["manifest_path"].as_str() == manifest.to_str())
        .flat_map(|package| package["targets"].as_array().into_iter().flatten())
        .filter(|target| {
            target["crate_types"]
                .as_array()
                .is_some_and(|types| types.iter().any(|kind| kind == "cdylib"))
        })
        .filter_map(|target| target["name"].as_str())
        .collect();
    let [library] = libraries[..] else {
        bail!("Rust guest 必须声明唯一的 cdylib: {}", guest.display());
    };
    let target_dir = util::root().join("target/theme-wasm-rust");
    run(toolchain
        .cargo(&["build", "--release", "--locked", "--lib", "--target", WASM])
        .arg("--target-dir")
        .arg(&target_dir)
        .current_dir(guest))?;
    let module = format!("{}.wasm", library.replace('-', "_"));
    Ok(target_dir.join(WASM).join("release").join(module))
}

fn assemblyscript_guest(guest: &Path) -> Result<PathBuf> {
    let registry = format!("--replace-registry-host={LOCKFILE_REGISTRY}");
    run(util::command("npm")
        .args(["ci", "--no-audit", "--no-fund", &registry])
        .current_dir(guest))?;
    run(util::command("npm")
        .args(["run", "build"])
        .current_dir(guest))?;
    let config = fs::read_to_string(guest.join("asconfig.json"))?;
    let config: Value = serde_json::from_str(&config)?;
    let output = config["targets"]["release"]["outFile"]
        .as_str()
        .context("asconfig.json 缺少 release outFile")?;
    Ok(guest.join(output))
}
