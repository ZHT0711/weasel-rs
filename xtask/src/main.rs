//! WSL 下的开发任务：用 cargo-xwin 交叉构建 x64 版本。
//!
//! 产物布局与 build-release.ps1、build-installer.ps1 一致；ARM64 仍由 GitHub Actions 构建。
//! cargo-xwin 会下载 Microsoft SDK/CRT，设置 `XWIN_ACCEPT_LICENSE=1` 表示接受其许可。

mod build;
mod deps;
mod installer;
mod test;
mod toolchain;
mod util;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

use crate::toolchain::Toolchain;

#[derive(Parser)]
#[command(name = "cargo xtask", about = "在 WSL 下构建和测试 Weasel-RS (x64)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 构建 x64 组件、x86 TIP、主题和 WASM 模块，并下载运行时依赖
    Build(BuildOptions),
    /// 构建后用 makensis 生成安装程序
    Installer {
        #[command(flatten)]
        build: BuildOptions,
        /// 生成 Mini 安装包
        #[arg(long)]
        mini: bool,
    },
    /// 经 WSL interop 运行 x64 workspace 测试
    Test,
}

#[derive(Args, Clone, Copy)]
struct BuildOptions {
    /// 启用增量编译；安装包不压缩
    #[arg(long)]
    dev: bool,
    /// 跳过 WASM 主题宿主与 guest 模块
    #[arg(long)]
    skip_theme_wasm: bool,
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Build(options) => {
            build::all(&Toolchain::new(options)?, options)?;
        }
        Command::Installer { build, mini } => {
            installer::check_tools()?;
            build::all(&Toolchain::new(build)?, build)?;
            installer::create(build, mini)?;
        }
        Command::Test => test::workspace(&Toolchain::new(BuildOptions {
            dev: false,
            skip_theme_wasm: true,
        })?)?,
    }
    Ok(())
}
