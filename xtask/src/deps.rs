//! 运行时依赖。版本与校验值直接读取对应的 .ps1，避免两处维护。

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::util::{self, capture, run};

const VERIFY_RUNTIME: &str = r"
$ErrorActionPreference = 'Stop'
$signature = Get-AuthenticodeSignature -LiteralPath $env:WEASEL_RUNTIME
if ($signature.Status -ne 'Valid' -or !$signature.SignerCertificate -or
    $signature.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation(?:,|$)') {
    throw 'Invalid Microsoft signature.'
}
$info = [Diagnostics.FileVersionInfo]::GetVersionInfo($env:WEASEL_RUNTIME)
'{0}.{1}.{2}.{3}' -f $info.FileMajorPart, $info.FileMinorPart,
    $info.FileBuildPart, $info.FilePrivatePart
";

fn pinned(script: &str, name: &str) -> Result<String> {
    let text = fs::read_to_string(util::root().join("scripts").join(script))?;
    let prefix = format!("${name} = '");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix)?.strip_suffix('\''))
        .map(str::to_owned)
        .with_context(|| format!("无法从 scripts/{script} 读取 ${name}"))
}

fn sha256(file: &Path) -> Result<String> {
    let output = capture(util::command("sha256sum").arg(file))?;
    let digest = output.split_whitespace().next();
    digest.map(str::to_owned).context("sha256sum 没有输出")
}

fn download(url: &str, destination: &Path, expected: Option<&str>) -> Result<()> {
    let partial = destination.with_extension("download");
    run(util::command("curl")
        .args(["--fail", "--location", "--proto", "=https", "--retry", "2"])
        .args(["--max-time", "300", "--output"])
        .arg(&partial)
        .arg(url))?;
    if let Some(expected) = expected {
        ensure!(sha256(&partial)? == expected, "SHA-256 不匹配: {url}");
    }
    fs::rename(partial, destination)?;
    Ok(())
}

fn cached(url: &str, archive: &Path, expected: &str) -> Result<()> {
    if archive.is_file() && sha256(archive)? == expected {
        return Ok(());
    }
    download(url, archive, Some(expected))
}

fn artifact_dir(name: &str) -> Result<PathBuf> {
    let directory = util::root().join("artifacts").join(name);
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

pub fn librime() -> Result<()> {
    const SCRIPT: &str = "download_librime.ps1";
    let url = pinned(SCRIPT, "downloadUrl")?;
    let expected = pinned(SCRIPT, "expectedSha256")?;
    let destination = artifact_dir("librime")?;
    let archive = destination.join("librime.7z");
    cached(&url, &archive, &expected)?;
    let mut output = std::ffi::OsString::from("-o");
    output.push(&destination);
    capture(
        util::command("7z")
            .arg("x")
            .arg(archive)
            .arg(output)
            .args(["-y", "-aoa"]),
    )?;
    Ok(())
}

pub fn winsparkle() -> Result<()> {
    const SCRIPT: &str = "download_winsparkle.ps1";
    let version = pinned(SCRIPT, "version")?;
    let expected = pinned(SCRIPT, "expected")?;
    let destination = artifact_dir("winsparkle")?;
    let name = format!("WinSparkle-{version}");
    let archive = destination.join(format!("{name}.zip"));
    let url =
        format!("https://github.com/vslavik/winsparkle/releases/download/v{version}/{name}.zip");
    cached(&url, &archive, &expected)?;
    for (entry, output) in [
        ("x64/Release/WinSparkle.dll", "x64/WinSparkle.dll"),
        ("ARM64/Release/WinSparkle.dll", "arm64/WinSparkle.dll"),
        ("bin/winsparkle-tool.exe", "winsparkle-tool.exe"),
        ("COPYING", "WinSparkle-LICENSE.txt"),
        ("COPYING.expat", "WinSparkle-Expat-LICENSE.txt"),
    ] {
        let output = destination.join(output);
        fs::create_dir_all(output.parent().context("输出路径缺少父目录")?)?;
        run(util::command("unzip")
            .arg("-p")
            .arg(&archive)
            .arg(format!("{name}/{entry}"))
            .stdout(fs::File::create(output)?))?;
    }
    Ok(())
}

/// 下载并校验 VC++ 运行库，返回版本号。签名经 WSL interop 在 Windows 侧校验。
pub fn vc_runtime(architecture: &str) -> Result<String> {
    let name = format!("vc_redist.{architecture}.exe");
    let file = artifact_dir("vcredist")?.join(&name);
    if !file.is_file() {
        download(&format!("https://aka.ms/vc14/{name}"), &file, None)?;
    }
    let windows_path = capture(util::command("wslpath").arg("-w").arg(&file))?;
    let mut shared = std::env::var("WSLENV").unwrap_or_default();
    shared.push_str(":WEASEL_RUNTIME");
    let version = capture(
        util::command("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", VERIFY_RUNTIME])
            .env("WEASEL_RUNTIME", windows_path.trim())
            .env("WSLENV", shared),
    )?;
    let version = version.trim().to_owned();
    ensure!(
        version.starts_with("14."),
        "需要 VC14 运行库: {}",
        file.display()
    );
    Ok(version)
}
