//! 只读导入官方小狼毫（`weasel.yaml` 与 `weasel.custom.yaml`）中受支持的行为与应用设置。
//!
//! 导入过程绝不修改源目录中的任何 YAML 文件；确认后仅将受支持字段合并到当前内存草稿
//! `Document.patch` 中，并保留 `weasel.custom.json` 内原有的其他或未知字段。
use crate::config::Document;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use weasel_common::settings::{merge, parse_user_data_dir};

/// 单个官方小狼毫 YAML 文件允许读取的最大字节数（1 MiB）。
const MAX_YAML_BYTES: usize = 1024 * 1024;
/// `app_options` 允许的条目总数上限，与设置窗口保持一致。
const MAX_APP_OPTIONS: usize = 256;
/// `input_mode_indicator_duration_ms` 允许的最小与最大值（毫秒）。
const MIN_INDICATOR_DURATION_MS: i64 = 100;
const MAX_INDICATOR_DURATION_MS: i64 = 10_000;

/// 预览导入结果：列出将要写入草稿的字段、被跳过或不支持的键以及可合并的 JSON 补丁。
#[derive(Clone, Debug)]
pub(crate) struct ImportPreview {
    pub source_dir: PathBuf,
    pub source_files: Vec<String>,
    pub mapped_items: Vec<String>,
    pub skipped_items: Vec<String>,
    pub patch: Map<String, Value>,
}

impl ImportPreview {
    pub fn has_changes(&self) -> bool {
        !self.patch.is_empty()
    }
}

/// 自动探测官方小狼毫默认目录 `%APPDATA%\Rime`，仅当存在配置文件时返回。
pub(crate) fn detect_default_weasel_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let dir = PathBuf::from(appdata).join("Rime");
    if dir.join("weasel.yaml").is_file() || dir.join("weasel.custom.yaml").is_file() {
        Some(dir)
    } else {
        None
    }
}

/// 从指定目录只读解析 `weasel.yaml` 和 `weasel.custom.yaml`，生成导入预览。
pub(crate) fn inspect_folder(dir: &Path, doc: &Document) -> Result<ImportPreview, String> {
    let base_path = dir.join("weasel.yaml");
    let custom_path = dir.join("weasel.custom.yaml");
    let base_text = read_yaml_file(&base_path)?;
    let custom_text = read_yaml_file(&custom_path)?;
    if base_text.is_none() && custom_text.is_none() {
        return Err(format!(
            "所选文件夹 {} 中未找到 weasel.yaml 或 weasel.custom.yaml。",
            dir.display()
        ));
    }

    let mut source_files = Vec::new();
    let mut merged = YamlMap::new();
    if let Some(text) = base_text {
        source_files.push("weasel.yaml".into());
        let parsed = parse_yaml_document(&text)
            .map_err(|error| format!("解析 weasel.yaml 失败：{error}"))?;
        let map = parsed
            .into_map()
            .ok_or_else(|| "weasel.yaml 根节点必须是映射表".to_owned())?;
        merged = map;
    }
    if let Some(text) = custom_text {
        source_files.push("weasel.custom.yaml".into());
        let parsed = parse_yaml_document(&text)
            .map_err(|error| format!("解析 weasel.custom.yaml 失败：{error}"))?;
        let custom_map = parsed
            .into_map()
            .ok_or_else(|| "weasel.custom.yaml 根节点必须是映射表".to_owned())?;
        if let Some(patch_value) = custom_map.get("patch") {
            match patch_value {
                YamlValue::Null => {}
                YamlValue::Map(patch_map) => apply_patch_map(&mut merged, patch_map),
                _ => return Err("weasel.custom.yaml 中的 patch 字段必须是映射表".into()),
            }
        }
    }

    let existing_apps = existing_app_names(doc);
    let mut patch = Map::new();
    let mut mapped_items = Vec::new();
    let mut skipped_items = Vec::new();

    for (key, value) in merged {
        match key.as_str() {
            "global_ascii" => match value.as_bool() {
                Some(flag) => {
                    patch.insert("global_ascii_status".into(), Value::Bool(flag));
                    mapped_items.push(format!("global_ascii -> global_ascii_status = {flag}"));
                }
                None => skipped_items.push("global_ascii（值不是布尔类型，已跳过）".into()),
            },
            "show_notifications" => match value.as_bool() {
                Some(flag) => {
                    let indicator = if flag { "switch_only" } else { "never" };
                    patch.insert(
                        "input_mode_indicator".into(),
                        Value::String(indicator.into()),
                    );
                    mapped_items.push(format!(
                        "show_notifications ({flag}) -> input_mode_indicator = \"{indicator}\""
                    ));
                }
                None => skipped_items.push("show_notifications（值不是布尔类型，已跳过）".into()),
            },
            "show_notifications_time" => match value.as_i64() {
                Some(ms) => {
                    let clamped = ms.clamp(MIN_INDICATOR_DURATION_MS, MAX_INDICATOR_DURATION_MS);
                    patch.insert("input_mode_indicator_duration_ms".into(), json!(clamped));
                    if clamped != ms {
                        mapped_items.push(format!(
                            "show_notifications_time ({ms}) -> input_mode_indicator_duration_ms = {clamped}（已限制在 100..=10000 ms）"
                        ));
                    } else {
                        mapped_items.push(format!(
                            "show_notifications_time -> input_mode_indicator_duration_ms = {clamped}"
                        ));
                    }
                }
                None => skipped_items.push("show_notifications_time（值不是整数，已跳过）".into()),
            },
            "style" => map_style(value, &mut patch, &mut mapped_items, &mut skipped_items),
            "app_options" => map_app_options(
                value,
                &existing_apps,
                &mut patch,
                &mut mapped_items,
                &mut skipped_items,
            ),
            "customization" | "config_version" => {}
            "preset_color_schemes" => {
                skipped_items
                    .push("preset_color_schemes（旧版配色方案需在主题设置中手动选择）".into());
            }
            other => {
                skipped_items.push(format!("{other}（暂不支持导入）"));
            }
        }
    }

    Ok(ImportPreview {
        source_dir: dir.to_path_buf(),
        source_files,
        mapped_items,
        skipped_items,
        patch,
    })
}

/// 将用户确认的导入预览合并到 `Document.patch` 中，保留所有无关或未知 JSON 字段。
pub(crate) fn apply_import(
    doc: &mut Document,
    preview: &ImportPreview,
    set_user_data_dir: bool,
) -> Result<(), String> {
    if set_user_data_dir {
        let dir_str = preview.source_dir.to_string_lossy();
        parse_user_data_dir(&dir_str)
            .map_err(|error| format!("无法设置用户方案文件夹：{error}"))?;
    }
    if !doc.patch.is_object() {
        return Err("当前配置补丁不是 JSON 对象".into());
    }
    if !preview.patch.is_empty() {
        merge(&mut doc.patch, Value::Object(preview.patch.clone()));
    }
    if set_user_data_dir {
        doc.patch.as_object_mut().expect("checked above").insert(
            "user_data_dir".into(),
            Value::String(preview.source_dir.to_string_lossy().into_owned()),
        );
    }
    Ok(())
}

fn existing_app_names(doc: &Document) -> HashSet<String> {
    doc.effective()["app_options"]
        .as_object()
        .map(|map| map.keys().map(|k| k.to_ascii_lowercase()).collect())
        .unwrap_or_default()
}

fn map_style(
    value: YamlValue,
    patch: &mut Map<String, Value>,
    mapped: &mut Vec<String>,
    skipped: &mut Vec<String>,
) {
    let Some(style_map) = value.into_map() else {
        skipped.push("style（值不是映射表，已跳过）".into());
        return;
    };
    for (key, val) in style_map {
        match key.as_str() {
            "inline_preedit" => match val.as_bool() {
                Some(flag) => {
                    patch.insert("inline_preedit".into(), Value::Bool(flag));
                    mapped.push(format!("style/inline_preedit -> inline_preedit = {flag}"));
                }
                None => skipped.push("style/inline_preedit（值不是布尔类型，已跳过）".into()),
            },
            "preedit_type" => match val.as_str() {
                Some(kind @ ("composition" | "preview")) => {
                    patch.insert("preedit_type".into(), Value::String(kind.into()));
                    mapped.push(format!("style/preedit_type -> preedit_type = \"{kind}\""));
                }
                Some(other) => skipped.push(format!(
                    "style/preedit_type = \"{other}\"（仅支持 composition 或 preview，已跳过）"
                )),
                None => skipped.push("style/preedit_type（值不是字符串，已跳过）".into()),
            },
            "color_scheme" | "color_scheme_dark" => {
                skipped.push(format!("style/{key}（旧版配色方案需在主题设置中手动选择）"));
            }
            other => {
                skipped.push(format!("style/{other}（外观样式由主题设置单独控制）"));
            }
        }
    }
}

fn map_app_options(
    value: YamlValue,
    existing_apps: &HashSet<String>,
    patch: &mut Map<String, Value>,
    mapped: &mut Vec<String>,
    skipped: &mut Vec<String>,
) {
    let Some(apps_map) = value.into_map() else {
        skipped.push("app_options（值不是映射表，已跳过）".into());
        return;
    };
    let mut imported_apps = Map::new();
    let mut total_apps = existing_apps.len();
    let mut seen_new = HashSet::new();

    for (raw_name, opts_val) in apps_map {
        let name = raw_name.trim();
        if !is_valid_exe_name(name) {
            skipped.push(format!(
                "app_options/{raw_name}（不是有效的 .exe 文件名，已跳过）"
            ));
            continue;
        }
        let Some(opts_map) = opts_val.into_map() else {
            skipped.push(format!("app_options/{name}（值不是映射表，已跳过）"));
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_new = !existing_apps.contains(&lower) && !seen_new.contains(&lower);
        if is_new && total_apps >= MAX_APP_OPTIONS {
            skipped.push(format!(
                "app_options/{name}（已达到 256 个应用项上限，已跳过）"
            ));
            continue;
        }
        let mut entry = Map::new();
        for (opt_key, opt_val) in opts_map {
            match opt_key.as_str() {
                "ascii_mode" | "inline_preedit" | "vim_mode" => match opt_val.as_bool() {
                    Some(flag) => {
                        entry.insert(opt_key.clone(), Value::Bool(flag));
                        mapped.push(format!("app_options/{name}/{opt_key} = {flag}"));
                    }
                    None => skipped.push(format!(
                        "app_options/{name}/{opt_key}（值不是布尔类型，已跳过）"
                    )),
                },
                other => {
                    skipped.push(format!("app_options/{name}/{other}（暂不支持导入）"));
                }
            }
        }
        if !entry.is_empty() {
            if is_new {
                seen_new.insert(lower);
                total_apps += 1;
            }
            imported_apps.insert(name.to_owned(), Value::Object(entry));
        }
    }

    if !imported_apps.is_empty() {
        patch.insert("app_options".into(), Value::Object(imported_apps));
    }
}

fn is_valid_exe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.to_ascii_lowercase().ends_with(".exe")
        && !name
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
}

fn read_yaml_file(path: &Path) -> Result<Option<String>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法打开 {}：{error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take((MAX_YAML_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    if bytes.len() > MAX_YAML_BYTES {
        return Err(format!("{} 超过 1 MiB 大小限制", path.display()));
    }
    let text = std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))
        .map_err(|error| format!("{} 不是有效的 UTF-8 文本：{error}", path.display()))?;
    Ok(Some(text.to_owned()))
}

// ---------------------------------------------------------------- YAML 子集解析器

type YamlMap = BTreeMap<String, YamlValue>;

#[derive(Clone, Debug, PartialEq)]
enum YamlValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<YamlValue>),
    Map(YamlMap),
}

impl YamlValue {
    fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn into_map(self) -> Option<YamlMap> {
        match self {
            Self::Map(map) => Some(map),
            _ => None,
        }
    }
}

/// 将 `weasel.custom.yaml` 的 `patch:` 映射合并到基础映射中，同时支持嵌套映射与斜杠路径键。
fn apply_patch_map(base: &mut YamlMap, patch: &YamlMap) {
    for (raw_key, value) in patch {
        let segments: Vec<&str> = raw_key
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        if segments.is_empty() {
            continue;
        }
        insert_patch_path(base, &segments, value.clone());
    }
}

fn insert_patch_path(target: &mut YamlMap, segments: &[&str], value: YamlValue) {
    if segments.len() == 1 {
        let key = segments[0].to_owned();
        match (target.get_mut(&key), value) {
            (Some(YamlValue::Map(existing)), YamlValue::Map(overlay)) => {
                apply_patch_map(existing, &overlay);
            }
            (_, next) => {
                target.insert(key, next);
            }
        }
        return;
    }
    let key = segments[0].to_owned();
    let child = target
        .entry(key)
        .or_insert_with(|| YamlValue::Map(YamlMap::new()));
    if !matches!(child, YamlValue::Map(_)) {
        *child = YamlValue::Map(YamlMap::new());
    }
    if let YamlValue::Map(child_map) = child {
        insert_patch_path(child_map, &segments[1..], value);
    }
}

struct Line<'a> {
    number: usize,
    indent: usize,
    content: &'a str,
}

fn parse_yaml_document(input: &str) -> Result<YamlValue, String> {
    let mut lines = Vec::new();
    for (idx, raw_line) in input.lines().enumerate() {
        let number = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed_start = line.trim_start_matches(' ');
        if trimmed_start.starts_with('\t') {
            return Err(format!(
                "第 {number} 行使用了制表符缩进，YAML 仅允许空格缩进"
            ));
        }
        let indent = line.len() - trimmed_start.len();
        let stripped = strip_comment(trimmed_start).trim_end();
        if stripped.is_empty() || stripped == "---" || stripped == "..." {
            continue;
        }
        lines.push(Line {
            number,
            indent,
            content: stripped,
        });
    }
    if lines.is_empty() {
        return Ok(YamlValue::Map(YamlMap::new()));
    }
    let mut cursor = 0;
    let base_indent = lines[0].indent;
    let value = parse_block(&lines, &mut cursor, base_indent)?;
    if cursor < lines.len() {
        return Err(format!(
            "第 {} 行缩进无效或存在多余内容",
            lines[cursor].number
        ));
    }
    Ok(value)
}

fn parse_block(lines: &[Line<'_>], cursor: &mut usize, indent: usize) -> Result<YamlValue, String> {
    if *cursor >= lines.len() {
        return Ok(YamlValue::Null);
    }
    if lines[*cursor].content.starts_with("- ") || lines[*cursor].content == "-" {
        parse_sequence(lines, cursor, indent)
    } else if lines[*cursor].content.starts_with('{') || lines[*cursor].content.starts_with('[') {
        let line = &lines[*cursor];
        *cursor += 1;
        parse_inline_value(line.content, line.number)
    } else {
        parse_mapping(lines, cursor, indent)
    }
}

fn parse_sequence(
    lines: &[Line<'_>],
    cursor: &mut usize,
    indent: usize,
) -> Result<YamlValue, String> {
    let mut items = Vec::new();
    while *cursor < lines.len() && lines[*cursor].indent == indent {
        let line = &lines[*cursor];
        let rest = if let Some(rest) = line.content.strip_prefix("- ") {
            rest.trim_start()
        } else if line.content == "-" {
            ""
        } else {
            break;
        };
        *cursor += 1;
        if rest.is_empty() {
            if *cursor < lines.len() && lines[*cursor].indent > indent {
                let child_indent = lines[*cursor].indent;
                items.push(parse_block(lines, cursor, child_indent)?);
            } else {
                items.push(YamlValue::Null);
            }
        } else if let Some((key, val_part)) = split_key_value(rest, line.number)? {
            let mut map = YamlMap::new();
            let val = if val_part.is_empty() {
                if *cursor < lines.len() && lines[*cursor].indent > indent {
                    let child_indent = lines[*cursor].indent;
                    parse_block(lines, cursor, child_indent)?
                } else {
                    YamlValue::Null
                }
            } else {
                parse_inline_value(val_part, line.number)?
            };
            map.insert(key, val);
            if *cursor < lines.len() && lines[*cursor].indent > indent {
                let child_indent = lines[*cursor].indent;
                if let YamlValue::Map(extra) = parse_mapping(lines, cursor, child_indent)? {
                    map.extend(extra);
                }
            }
            items.push(YamlValue::Map(map));
        } else {
            items.push(parse_inline_value(rest, line.number)?);
        }
    }
    Ok(YamlValue::Seq(items))
}

fn parse_mapping(
    lines: &[Line<'_>],
    cursor: &mut usize,
    indent: usize,
) -> Result<YamlValue, String> {
    let mut map = YamlMap::new();
    while *cursor < lines.len() {
        let line = &lines[*cursor];
        if line.indent < indent {
            break;
        }
        if line.indent > indent {
            return Err(format!("第 {} 行缩进超出当前层级", line.number));
        }
        let Some((key, val_part)) = split_key_value(line.content, line.number)? else {
            return Err(format!("第 {} 行缺少键值分隔符 ':'", line.number));
        };
        *cursor += 1;
        let value = if val_part.is_empty() {
            if *cursor < lines.len() && lines[*cursor].indent > indent {
                let child_indent = lines[*cursor].indent;
                parse_block(lines, cursor, child_indent)?
            } else {
                YamlValue::Null
            }
        } else {
            parse_inline_value(val_part, line.number)?
        };
        map.insert(key, value);
    }
    Ok(YamlValue::Map(map))
}

fn split_key_value(text: &str, line_no: usize) -> Result<Option<(String, &str)>, String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes[0] == b'"' || bytes[0] == b'\'' {
        let quote = bytes[0];
        let (key, end) = parse_quoted_prefix(text, quote, line_no)?;
        let rest = text[end..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':')
            && (after_colon.is_empty() || after_colon.starts_with(' '))
        {
            return Ok(Some((key, after_colon.trim_start())));
        }
        return Ok(None);
    }
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for (idx, ch) in text.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match ch {
            '\\' if in_double => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            ':' if !in_single && !in_double => {
                let after = &text[idx + 1..];
                if after.is_empty() || after.starts_with(' ') {
                    let key = text[..idx].trim_end();
                    if key.is_empty() {
                        return Err(format!("第 {line_no} 行键名不能为空"));
                    }
                    return Ok(Some((key.to_owned(), after.trim_start())));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn parse_inline_value(text: &str, line_no: usize) -> Result<YamlValue, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(YamlValue::Null);
    }
    if text.starts_with('{') {
        return parse_flow_map(text, line_no);
    }
    if text.starts_with('[') {
        return parse_flow_seq(text, line_no);
    }
    if text.starts_with('"') {
        let (s, end) = parse_quoted_prefix(text, b'"', line_no)?;
        if !text[end..].trim().is_empty() {
            return Err(format!("第 {line_no} 行双引号字符串后存在多余字符"));
        }
        return Ok(YamlValue::Str(s));
    }
    if text.starts_with('\'') {
        let (s, end) = parse_quoted_prefix(text, b'\'', line_no)?;
        if !text[end..].trim().is_empty() {
            return Err(format!("第 {line_no} 行单引号字符串后存在多余字符"));
        }
        return Ok(YamlValue::Str(s));
    }
    if text.eq_ignore_ascii_case("null") || text == "~" {
        return Ok(YamlValue::Null);
    }
    if text.eq_ignore_ascii_case("true") {
        return Ok(YamlValue::Bool(true));
    }
    if text.eq_ignore_ascii_case("false") {
        return Ok(YamlValue::Bool(false));
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))
        && let Ok(n) = i64::from_str_radix(hex, 16)
    {
        return Ok(YamlValue::Int(n));
    }
    if let Ok(n) = text.parse::<i64>() {
        return Ok(YamlValue::Int(n));
    }
    if let Ok(f) = text.parse::<f64>()
        && f.is_finite()
    {
        return Ok(YamlValue::Float(f));
    }
    Ok(YamlValue::Str(text.to_owned()))
}

fn parse_flow_map(text: &str, line_no: usize) -> Result<YamlValue, String> {
    let Some(inner) = text.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(format!("第 {line_no} 行内联映射未闭合"));
    };
    let mut map = YamlMap::new();
    for entry in split_flow_items(inner, line_no)? {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((key, val)) = split_key_value(entry, line_no)? else {
            return Err(format!("第 {line_no} 行内联映射项无效：{entry}"));
        };
        map.insert(key, parse_inline_value(val, line_no)?);
    }
    Ok(YamlValue::Map(map))
}

fn parse_flow_seq(text: &str, line_no: usize) -> Result<YamlValue, String> {
    let Some(inner) = text.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Err(format!("第 {line_no} 行内联列表未闭合"));
    };
    let mut items = Vec::new();
    for entry in split_flow_items(inner, line_no)? {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        items.push(parse_inline_value(entry, line_no)?);
    }
    Ok(YamlValue::Seq(items))
}

fn split_flow_items(inner: &str, line_no: usize) -> Result<Vec<&str>, String> {
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    for (idx, ch) in inner.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match ch {
            '\\' if in_double => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '{' if !in_single && !in_double => depth_brace += 1,
            '}' if !in_single && !in_double => {
                depth_brace = depth_brace
                    .checked_sub(1)
                    .ok_or_else(|| format!("第 {line_no} 行存在多余的 '}}'"))?;
            }
            '[' if !in_single && !in_double => depth_bracket += 1,
            ']' if !in_single && !in_double => {
                depth_bracket = depth_bracket
                    .checked_sub(1)
                    .ok_or_else(|| format!("第 {line_no} 行存在多余的 ']'"))?;
            }
            ',' if !in_single && !in_double && depth_brace == 0 && depth_bracket == 0 => {
                items.push(&inner[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if in_single || in_double || depth_brace != 0 || depth_bracket != 0 {
        return Err(format!("第 {line_no} 行存在未闭合的引号或括号"));
    }
    items.push(&inner[start..]);
    Ok(items)
}

fn parse_quoted_prefix(text: &str, quote: u8, line_no: usize) -> Result<(String, usize), String> {
    let mut out = String::new();
    let mut chars = text[1..].char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if quote == b'\'' {
            if ch == '\'' {
                if let Some(&(_, '\'')) = chars.peek() {
                    chars.next();
                    out.push('\'');
                } else {
                    return Ok((out, idx + 2));
                }
            } else {
                out.push(ch);
            }
        } else if ch == '\\' {
            let Some((_, escaped)) = chars.next() else {
                return Err(format!("第 {line_no} 行转义字符不完整"));
            };
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
        } else if ch == '"' {
            return Ok((out, idx + 2));
        } else {
            out.push(ch);
        }
    }
    Err(format!("第 {line_no} 行引号未闭合"))
}

fn strip_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut prev_space = true;
    for (idx, ch) in line.char_indices() {
        if escape {
            escape = false;
            prev_space = false;
            continue;
        }
        match ch {
            '\\' if in_double => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '#' if !in_single && !in_double && prev_space => return &line[..idx],
            _ => {}
        }
        prev_space = ch.is_whitespace();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use weasel_common::process::RuntimePaths;

    fn temp_doc() -> (tempfile::TempDir, Document) {
        let dir = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: dir.path().to_path_buf(),
            user_data: dir.path().join("user"),
            logs: dir.path().join("logs"),
        };
        let doc = Document::load(&paths).unwrap();
        (dir, doc)
    }

    #[test]
    fn imports_base_and_custom_slash_patch_with_clamping_and_skipped_report() {
        let (dir, mut doc) = temp_doc();
        doc.patch = json!({
            "legacy": {"custom": 7},
            "app_options": {"a.exe": {"custom": false}}
        });
        let rime_dir = dir.path().join("rime");
        fs::create_dir_all(&rime_dir).unwrap();
        let base_yaml = "\
global_ascii: false
show_notifications: true
show_notifications_time: 50
style:
  color_scheme: aqua
  inline_preedit: false
  preedit_type: composition
app_options:
  cmd.exe:
    ascii_mode: true
";
        let custom_yaml = "\
patch:
  global_ascii: true
  show_notifications_time: 25000
  style/inline_preedit: true
  style/preedit_type: preview
  style/font_face: 'Microsoft YaHei'
  app_options/code.exe/vim_mode: true
  app_options/code.exe/ascii_mode: false
";
        fs::write(rime_dir.join("weasel.yaml"), base_yaml).unwrap();
        fs::write(rime_dir.join("weasel.custom.yaml"), custom_yaml).unwrap();

        let preview = inspect_folder(&rime_dir, &doc).unwrap();
        assert_eq!(preview.patch["global_ascii_status"], true);
        assert_eq!(preview.patch["input_mode_indicator"], "switch_only");
        assert_eq!(preview.patch["input_mode_indicator_duration_ms"], 10_000);
        assert_eq!(preview.patch["inline_preedit"], true);
        assert_eq!(preview.patch["preedit_type"], "preview");
        assert_eq!(preview.patch["app_options"]["cmd.exe"]["ascii_mode"], true);
        assert_eq!(preview.patch["app_options"]["code.exe"]["vim_mode"], true);
        assert_eq!(
            preview.patch["app_options"]["code.exe"]["ascii_mode"],
            false
        );
        assert!(
            preview
                .skipped_items
                .iter()
                .any(|item| item.contains("style/color_scheme"))
        );
        assert!(
            preview
                .skipped_items
                .iter()
                .any(|item| item.contains("style/font_face"))
        );

        apply_import(&mut doc, &preview, false).unwrap();
        // 保留原有未知字段，且源 YAML 文件未被修改。
        assert_eq!(doc.patch["legacy"]["custom"], 7);
        assert_eq!(doc.patch["app_options"]["a.exe"]["custom"], false);
        assert_eq!(
            fs::read_to_string(rime_dir.join("weasel.yaml")).unwrap(),
            base_yaml
        );
        assert_eq!(
            fs::read_to_string(rime_dir.join("weasel.custom.yaml")).unwrap(),
            custom_yaml
        );
    }

    #[test]
    fn rejects_malformed_and_oversized_yaml_without_mutating_draft() {
        let (dir, doc) = temp_doc();
        let bad_dir = dir.path().join("bad");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::write(
            bad_dir.join("weasel.custom.yaml"),
            "patch:\n\tinvalid: true\n",
        )
        .unwrap();
        assert!(inspect_folder(&bad_dir, &doc).is_err());

        let big_dir = dir.path().join("big");
        fs::create_dir_all(&big_dir).unwrap();
        let huge = format!(
            "global_ascii: true\n# {}\n",
            "a".repeat(MAX_YAML_BYTES + 16)
        );
        fs::write(big_dir.join("weasel.yaml"), huge).unwrap();
        assert!(
            inspect_folder(&big_dir, &doc)
                .unwrap_err()
                .contains("1 MiB")
        );
    }

    #[test]
    fn enforces_app_options_256_entry_limit() {
        let (dir, doc) = temp_doc();
        let rime_dir = dir.path().join("many");
        fs::create_dir_all(&rime_dir).unwrap();
        let mut yaml = String::from("app_options:\n");
        for i in 0..270 {
            yaml.push_str(&format!("  app{i}.exe:\n    ascii_mode: true\n"));
        }
        fs::write(rime_dir.join("weasel.yaml"), yaml).unwrap();
        let preview = inspect_folder(&rime_dir, &doc).unwrap();
        let existing = existing_app_names(&doc).len();
        let imported = preview.patch["app_options"].as_object().unwrap().len();
        assert_eq!(existing + imported, MAX_APP_OPTIONS);
        assert!(
            preview
                .skipped_items
                .iter()
                .any(|item| item.contains("256"))
        );
    }
}
