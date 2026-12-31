//! 独立的外观预览入口与示例渲染数据。
//!
//! 使用 `weasel-renderer.exe --preview` 时，程序从合成的候选快照渲染当前配置的主题，
//! 并在任务栏显示可手动关闭的预览窗口。主题设置仍从 broker 读取，但此模式不连接
//! server，也不监听实时 renderer 管道；候选项仅用于展示，不会触发真实输入交互。
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use weasel_common::{
    message::{RenderItem, RenderRect, RenderSnapshot},
    settings::ConfigSnapshot,
};

/// 合成预览条带使用的连接所有者编号。
///
/// 该固定编号用于构造有效的演示快照，不对应真实输入会话。
pub(crate) const PREVIEW_OWNER: u64 = 1;

/// 草稿配置文件的最大字节数（1 MiB），与设置程序保持一致。
const MAX_DRAFT_CONFIG_BYTES: usize = 1024 * 1024;

/// 渲染器的命令行启动模式。
#[derive(Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// 实时候选窗模式。
    Live,
    /// 独立外观预览模式；提供 `config_path` 时从指定草稿 JSON 读取配置，否则向 broker 查询。
    Preview { config_path: Option<PathBuf> },
}

/// 将命令行参数解析为 renderer 的运行模式。
///
/// 不带参数时使用实时模式；接受 `--preview` 以及可选的 `--preview-config <path>` 进入预览模式。
///
/// # 错误
///
/// 参数组合不受支持时返回用法提示。
pub fn parse_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<LaunchMode, String> {
    let args: Vec<_> = args.into_iter().collect();
    match args.as_slice() {
        [] => Ok(LaunchMode::Live),
        [arg] if arg == "--preview" => Ok(LaunchMode::Preview { config_path: None }),
        [preview, flag, path]
            if preview == "--preview"
                && flag == "--preview-config"
                && !path.is_empty()
                && path != "--preview"
                && path != "--preview-config" =>
        {
            Ok(LaunchMode::Preview {
                config_path: Some(PathBuf::from(path)),
            })
        }
        _ => Err("usage: weasel-renderer.exe [--preview [--preview-config <path>]]".into()),
    }
}

/// 从本地草稿 JSON 文件加载并校验预览配置快照。
pub(crate) fn load_draft_config(path: &Path) -> Result<ConfigSnapshot, String> {
    let file = fs::File::open(path)
        .map_err(|error| format!("无法读取预览草稿配置 {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((MAX_DRAFT_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取预览草稿配置失败: {error}"))?;
    if bytes.len() > MAX_DRAFT_CONFIG_BYTES {
        return Err("预览草稿配置超过 1 MiB".into());
    }
    let json = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|error| format!("预览草稿配置不是有效的 UTF-8: {error}"))?;
    let settings = ConfigSnapshot::from_json(json)
        .map_err(|error| format!("预览草稿配置 JSON 无效: {error}"))?;
    let theme = settings
        .required::<String>(".theme")
        .map_err(|error| format!("预览草稿配置缺少有效的 theme 字段: {error}"))?;
    if !crate::rpc::supports_theme(&theme) {
        return Err(format!("预览草稿配置指定了不受支持的主题 {theme:?}"));
    }
    Ok(settings)
}

/// 构造用于展示主题各部分的合成候选快照。
///
/// 快照包含带注释的候选行，并模拟非首页且前后均可翻页的状态，以便主题同时呈现翻页
/// 控件和表情快捷操作面板。锚点仅提供满足可见性校验的有效矩形；预览窗口自行定位，
/// 不依赖该坐标。调用方可将结果交给常规快照校验及展示适配逻辑。
pub fn synthetic_snapshot() -> RenderSnapshot {
    let samples = [
        ("你好", "nihao"),
        ("小狼毫", "xiaolanghao"),
        ("Rime", ""),
        ("中州韻", ""),
    ];
    let items = samples
        .into_iter()
        .map(|(primary, secondary)| RenderItem {
            primary_text: primary.into(),
            secondary_text: secondary.into(),
            enabled: true,
            kind: "candidate".into(),
        })
        .collect();
    RenderSnapshot {
        lease_ms: 0,
        visibility_id: 0,
        preedit: None,
        active: true,
        ascii_mode: Some(false),
        mode_indicator: None,
        visible: true,
        sequence: 1,
        session_id: 1,
        revision: 1,
        // The preview positions itself on the primary monitor and ignores the
        // anchor; it only needs to be valid to satisfy the visibility rule.
        anchor: Some(RenderRect {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
            valid: true,
        }),
        items,
        selected_index: 0,
        page_start: 10,
        total_item_count: Some(30),
        can_page_previous: true,
        can_page_next: true,
        token: None,
    }
}

/// 启动独立预览窗口。
///
/// 提供 `config_path` 时从该草稿 JSON 读取主题配置，否则从 broker 查询已保存配置。
///
/// # 错误
///
/// 窗口类、窗口控件或工作线程初始化失败时返回错误文本。
pub fn run(config_path: Option<PathBuf>) -> Result<(), String> {
    crate::preview_window::run(config_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arguments_are_strict() {
        let parse = |args: &[&str]| parse_args(args.iter().map(std::ffi::OsString::from));
        assert_eq!(parse(&[]).unwrap(), LaunchMode::Live);
        assert_eq!(
            parse(&["--preview"]).unwrap(),
            LaunchMode::Preview { config_path: None }
        );
        assert_eq!(
            parse(&["--preview", "--preview-config", r"C:\temp\draft.json"]).unwrap(),
            LaunchMode::Preview {
                config_path: Some(PathBuf::from(r"C:\temp\draft.json")),
            }
        );
        assert!(parse(&["--preview", "--preview-config"]).is_err());
        assert!(parse(&["--preview", "--preview-config", ""]).is_err());
        assert!(parse(&["--preview", "--preview-config", "--preview"]).is_err());
        assert!(parse(&["--preview-config", r"C:\temp\draft.json"]).is_err());
        assert!(parse(&["--preview", "--preview-config", "a.json", "extra"]).is_err());
        assert!(parse(&["--preview", "--preedit"]).is_err());
        assert!(parse(&["--preedit"]).is_err());
        assert!(parse(&["--preview", "--preview"]).is_err());
        assert!(parse(&["--preveiw"]).is_err());
        assert!(parse(&["--preview", "ten"]).is_err());
    }

    #[test]
    fn load_draft_config_validates_json_and_theme() {
        let path = std::env::temp_dir().join(format!(
            "weasel-renderer-draft-test-{}.json",
            std::process::id()
        ));
        fs::write(
            &path,
            "\u{feff}{\"theme\":\"eleven\",\"inline_preedit\":true}",
        )
        .unwrap();
        let snapshot = load_draft_config(&path).unwrap();
        assert_eq!(snapshot.required::<String>(".theme").unwrap(), "eleven");

        fs::write(&path, "{\"theme\":\"unknown_theme\"}").unwrap();
        assert!(
            load_draft_config(&path)
                .unwrap_err()
                .contains("不受支持的主题")
        );

        fs::write(&path, "{\"inline_preedit\":true}").unwrap();
        assert!(load_draft_config(&path).is_err());

        fs::write(&path, "not json").unwrap();
        assert!(load_draft_config(&path).is_err());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn synthetic_snapshot_is_valid_and_visible() {
        let snapshot = synthetic_snapshot();
        crate::state::validate(&snapshot).unwrap();
        assert!(crate::presentation::is_visible(
            &crate::theme_adapter::view(&snapshot, 1)
        ));
        assert!(snapshot.can_page_previous && snapshot.can_page_next);
        assert_eq!(snapshot.selected_index, 0);
        assert!((snapshot.selected_index as usize) < snapshot.items.len());
    }
}
