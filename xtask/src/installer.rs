//! 与 build-installer.ps1 对应的 x64 安装程序打包。

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    BuildOptions, deps,
    util::{self, X64, run, step},
};

pub fn check_tools() -> Result<()> {
    util::require_programs(&["makensis", "powershell.exe", "wslpath"])
        .context("打包需要 NSIS（Debian: apt install nsis）和 WSL interop")
}

pub fn create(options: BuildOptions, mini: bool) -> Result<()> {
    step("校验 VC++ 运行库");
    let mut definitions: Vec<(String, OsString)> = Vec::new();
    for architecture in ["x86", "x64"] {
        let version = deps::vc_runtime(architecture)?;
        let name = format!("VC_{}_VERSION", architecture.to_uppercase());
        definitions.push((name, version.into()));
    }

    step("生成安装程序");
    let root = util::root();
    let version = product_version()?;
    let output_dir = root.join("artifacts/installer");
    fs::create_dir_all(&output_dir)?;
    let payload = output_dir.join("payload-files.nsh");
    let mut macros = String::new();
    payload_macros(
        &mut macros,
        "Rime",
        &root.join("assets/rime-data"),
        "rime-data",
    )?;
    payload_macros(
        &mut macros,
        "Wasm",
        &root.join("artifacts/theme-wasm"),
        "theme-wasm",
    )?;
    fs::write(&payload, macros)?;

    let dev = if options.dev { "-dev" } else { "" };
    let suffix = if mini { "-mini" } else { "" };
    let output = output_dir.join(format!("Weasel-RS-{version}-x64{dev}{suffix}-setup.exe"));
    let release = util::release_dir(X64);
    for (name, value) in [
        ("PROJECT_ROOT", root.into()),
        ("PRODUCT_VERSION", OsString::from(version)),
        ("PRODUCT_ARCH", "x64".into()),
        ("OUTPUT_FILE", output.clone().into()),
        ("PAYLOAD_INCLUDE", payload.into()),
        ("NATIVE_RELEASE", release.clone().into()),
        ("SERVER_RELEASE", release.clone().into()),
        ("TIP64_RELEASE", release.clone().into()),
        ("TIP64_DIR", "x64".into()),
        (
            "WINSPARKLE_DLL",
            root.join("artifacts/winsparkle/x64/WinSparkle.dll").into(),
        ),
    ] {
        definitions.push((name.to_owned(), value));
    }
    for (name, enabled) in [
        ("DEV_INSTALLER", options.dev),
        ("MINI_INSTALLER", mini),
        // 跳过构建时，产物目录中可能还有以前的版本
        ("HAVE_WASM_THEME", !options.skip_theme_wasm),
    ] {
        if enabled {
            definitions.push((name.to_owned(), "1".into()));
        }
    }

    let mut makensis = util::command("makensis");
    makensis.args(["-V3", "-INPUTCHARSET", "UTF8"]);
    for (name, value) in definitions {
        let mut flag = OsString::from(format!("-D{name}="));
        flag.push(value);
        makensis.arg(flag);
    }
    if output.exists() {
        fs::remove_file(&output)?;
    }
    run(makensis.arg("installer/weasel-rs.nsi"))?;
    ensure!(output.is_file(), "NSIS 未生成预期的安装程序");
    println!("安装程序: {}", output.display());
    Ok(())
}

fn product_version() -> Result<String> {
    let manifest = fs::read_to_string(util::root().join("tip/Cargo.toml"))?;
    manifest
        .lines()
        .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .context("无法读取 tip/Cargo.toml 的版本号")
}

/// 递归列出普通文件；payload 中不允许符号链接。
fn collect_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            bail!("Payload 包含符号链接: {}", entry.path().display());
        } else if kind.is_dir() {
            collect_files(&entry.path(), files)?;
        } else {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn installed_path(relative: &Path) -> String {
    format!("$INSTDIR\\{}", relative.display()).replace('/', "\\")
}

fn payload_macros(out: &mut String, name: &str, source: &Path, target: &str) -> Result<()> {
    let mut files = Vec::new();
    if source.is_dir() {
        collect_files(source, &mut files)?;
    }
    files.sort();

    let (mut install, mut remove) = (String::new(), String::new());
    // BTreeSet 按路径分量排序，父目录总在子目录之前。
    let mut directories = BTreeSet::from([PathBuf::from(target)]);
    for file in &files {
        let text = file.to_str().context("payload 文件名不是 UTF-8")?;
        ensure!(
            !text.contains(['$', '"', '\r', '\n', '\\']),
            "不支持的 payload 文件名: {text}"
        );
        let relative = Path::new(target).join(file.strip_prefix(source)?);
        let parent = relative.parent().context("payload 路径缺少父目录")?;
        let file_name = file.file_name().and_then(|name| name.to_str());
        let file_name = file_name.context("payload 路径缺少文件名")?;
        writeln!(install, "SetOutPath \"{}\"", installed_path(parent))?;
        writeln!(
            install,
            "!insertmacro ManagedFile \"{text}\" \"{file_name}\""
        )?;
        writeln!(remove, "Delete /REBOOTOK \"{}\"", installed_path(&relative))?;
        directories.extend(
            parent
                .ancestors()
                .filter(|path| !path.as_os_str().is_empty())
                .map(Path::to_owned),
        );
    }
    for directory in directories.iter().rev() {
        writeln!(remove, "RMDir /REBOOTOK \"{}\"", installed_path(directory))?;
    }

    write!(out, "!macro {name}Payload\n{install}!macroend\n")?;
    write!(out, "!macro Remove{name}Payload\n{remove}!macroend\n")?;
    writeln!(out, "!macro Validate{name}PayloadRemoval")?;
    for directory in &directories {
        writeln!(
            out,
            "!insertmacro AssertSafeUninstallDirectory \"{}\"",
            installed_path(directory)
        )?;
    }
    writeln!(out, "!macroend")?;
    Ok(())
}
