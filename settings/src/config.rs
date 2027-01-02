//! 加载、合并并保存设置 JSON，同时保留用户覆盖中的未知字段。
//!
//! 文档将程序默认值、可选的程序目录覆盖和用户自定义补丁分开保存；写回前
//! 比较文件原始字节以发现外部修改，并通过同目录临时文件完成替换。
use serde_json::Value;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use weasel_common::{
    process::RuntimePaths,
    settings::{merge, parse_user_data_dir},
};
/// 设置配置的基底、用户补丁及用于冲突检测的文件快照。
#[derive(Clone)]
pub struct Document {
    /// 内嵌默认配置与程序目录覆盖合并后的基底。
    pub base: Value,
    /// 用户可编辑的覆盖对象；未知字段也会原样保留在该补丁中。
    pub patch: Value,
    /// 用户自定义配置文件位置。
    path: PathBuf,
    /// 加载时文件的原始字节；`None` 表示当时文件不存在。
    original: Option<Vec<u8>>,
    /// 最近保存的目录覆盖，避免编辑其他选项时探测离线磁盘。
    saved_user_data_dir: Option<Value>,
}

/// 后台只准备临时文件。超时、窗口关闭或草稿失效时，丢弃它不会替换配置。
pub struct PreparedSave {
    file: tempfile::NamedTempFile,
    bytes: Vec<u8>,
    patch: Value,
}
/// 读取配置文件，最多接受 1 MiB；文件不存在返回 `Ok(None)`。
///
/// 超大文件或其他 I/O 错误返回 `Err`。保留原始字节而非规范化 JSON，供保存时
/// 精确检测外部写入。
fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(1048577)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 1048576 {
        return Err("配置超过 1 MiB".into());
    }
    Ok(Some(bytes))
}
/// 将 UTF-8 JSON（可带 BOM）解析为对象；拒绝非对象根节点。
fn object(bytes: &[u8]) -> Result<Value, String> {
    let value: Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            .map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("配置必须为 JSON 对象".into());
    }
    Ok(value)
}
impl Document {
    /// 返回基底与用户补丁合并后的新配置值，不修改文档自身。
    pub fn effective(&self) -> Value {
        let mut result = self.base.clone();
        merge(&mut result, self.patch.clone());
        result
    }
    /// 加载内嵌默认配置、可选程序目录覆盖和用户自定义补丁。
    ///
    /// 合并顺序为内嵌默认值、程序目录 `weasel.json`、用户补丁。缺少用户文件时
    /// 补丁为空对象且原始快照为 `None`；任何存在但无效的配置或读取错误都会失败。
    pub fn load(paths: &RuntimePaths) -> Result<Self, String> {
        let mut base = object(include_bytes!("../../weasel.json"))?;
        if let Some(bytes) = read(&paths.executable_directory.join("weasel.json"))? {
            merge(&mut base, object(&bytes)?);
        }
        let path = paths.user_data.join("weasel.custom.json");
        let original = read(&path)?;
        let patch = match &original {
            Some(bytes) => object(bytes)?,
            None => serde_json::json!({}),
        };
        Ok(Self {
            base,
            saved_user_data_dir: patch.get("user_data_dir").cloned(),
            patch,
            path,
            original,
        })
    }
    /// 未覆盖时继承安装配置，显式空串始终指向默认目录。
    pub fn user_data_dir(&self) -> Result<Option<&Path>, &'static str> {
        let value = self
            .patch
            .get("user_data_dir")
            .unwrap_or(&self.base["user_data_dir"]);
        parse_user_data_dir(value.as_str().ok_or("用户方案文件夹必须是字符串")?)
    }

    /// 只检查本次切换的目录，避免其他设置依赖离线磁盘。临时文件随句柄关闭而删除。
    fn check_user_data_dir(&self) -> Result<(), String> {
        let pending = self.patch.get("user_data_dir");
        if pending == self.saved_user_data_dir.as_ref() {
            return Ok(());
        }
        // 避免为已经冲突的草稿创建目录。替换配置前仍需复查。
        self.check_original()?;
        let Some(dir) = self.user_data_dir()? else {
            return Ok(());
        };
        if dir.is_file() {
            return Err("用户方案路径指向文件，请选择文件夹。".into());
        }
        fs::create_dir_all(dir).map_err(|e| format!("无法创建用户方案文件夹：{e}"))?;
        tempfile::tempfile_in(dir).map_err(|e| format!("用户方案文件夹不可写：{e}"))?;
        Ok(())
    }

    fn check_original(&self) -> Result<(), String> {
        if read(&self.path)? != self.original {
            return Err("文件已被其他程序修改，请关闭后重新打开设置。".into());
        }
        Ok(())
    }

    /// 在工作线程校验目录、序列化补丁并同步临时文件。
    pub fn prepare_save(self) -> Result<PreparedSave, String> {
        let parent = self.path.parent().ok_or("配置路径无父目录")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut bytes = serde_json::to_vec_pretty(&self.patch).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        if bytes.len() > 1048576 {
            return Err("配置超过 1 MiB".into());
        }
        if !weasel_common::settings::fits_rpc_frame(&self.effective()) {
            return Err("合并后的配置超过 RPC 传输上限，请缩小配置文件。".into());
        }
        self.check_user_data_dir()?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        Ok(PreparedSave {
            file,
            bytes,
            patch: self.patch,
        })
    }

    /// 在事件线程复查草稿和磁盘快照，仅成功替换后更新已保存状态。
    pub fn commit(&mut self, prepared: PreparedSave) -> Result<(), String> {
        if self.patch != prepared.patch {
            return Err("保存期间设置已更改，请重新保存。".into());
        }
        self.check_original()?;
        prepared
            .file
            .persist(&self.path)
            .map_err(|e| e.to_string())?;
        self.original = Some(prepared.bytes);
        self.saved_user_data_dir = self.patch.get("user_data_dir").cloned();
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn temp_doc() -> (tempfile::TempDir, Document) {
    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths {
        executable_directory: dir.path().to_path_buf(),
        user_data: dir.path().join("user"),
        logs: dir.path().join("logs"),
    };
    let doc = Document::load(&paths).unwrap();
    (dir, doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    impl Document {
        fn save(&mut self) -> Result<(), String> {
            self.commit(self.clone().prepare_save()?)
        }
    }

    #[test]
    fn prepared_save_does_not_publish_a_cancelled_or_stale_folder() {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: temp.path().to_owned(),
            user_data: temp.path().join("user"),
            logs: temp.path().join("logs"),
        };
        let mut doc = Document::load(&paths).unwrap();
        doc.patch["user_data_dir"] = serde_json::json!(temp.path().join("A"));
        drop(doc.clone().prepare_save().unwrap());
        assert!(!doc.path.exists());
        let prepared = doc.clone().prepare_save().unwrap();
        doc.patch["user_data_dir"] = serde_json::json!(temp.path().join("B"));
        assert!(doc.commit(prepared).is_err());
        assert!(!doc.path.exists());
        let prepared = doc.clone().prepare_save().unwrap();
        fs::write(&doc.path, b"{}").unwrap();
        assert!(doc.commit(prepared).is_err());
        assert_eq!(fs::read(&doc.path).unwrap(), b"{}");
        assert_eq!(fs::read_dir(paths.user_data).unwrap().count(), 1);
    }
    #[test]
    fn oversized_merge_never_replaces_the_config_or_creates_a_directory() {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: temp.path().to_owned(),
            user_data: temp.path().join("default"),
            logs: temp.path().join("logs"),
        };
        paths.ensure().unwrap();
        fs::write(
            temp.path().join("weasel.json"),
            serde_json::json!({"first": "x".repeat(600_000)}).to_string(),
        )
        .unwrap();
        let path = paths.user_data.join("weasel.custom.json");
        fs::write(&path, b"{}").unwrap();
        let mut doc = Document::load(&paths).unwrap();
        let target = temp.path().join("unused");
        doc.patch = serde_json::json!({"user_data_dir": target, "second": "y".repeat(600_000)});
        assert!(doc.save().unwrap_err().contains("RPC"));
        assert_eq!(fs::read(path).unwrap(), b"{}");
        assert!(!target.exists());
    }

    #[test]
    fn switching_rime_folders_keeps_profiles_separate_and_settings_at_home() {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: temp.path().to_owned(),
            user_data: temp.path().join("default"),
            logs: temp.path().join("logs"),
        };
        paths.ensure().unwrap();
        let other = temp.path().join("中文 方案");
        fs::create_dir(&other).unwrap();
        let config = paths.user_data.join("weasel.custom.json");
        let schema = "default.custom.yaml";
        fs::write(paths.user_data.join(schema), "original").unwrap();
        fs::write(other.join(schema), "selected").unwrap();
        let load = || weasel_common::settings::load(&paths, |w| panic!("{w}"));
        let mut doc = Document::load(&paths).unwrap();
        doc.patch["user_data_dir"] = serde_json::json!(other);
        doc.save().unwrap();
        assert_eq!(load().user_data_dir(), Some(other.as_path()));
        assert!(config.is_file());
        assert_eq!(fs::read_dir(&other).unwrap().count(), 1);

        let saved = fs::read(&config).unwrap();
        let mut doc = Document::load(&paths).unwrap();
        doc.patch["user_data_dir"] = serde_json::json!(other.join(schema));
        assert!(doc.save().is_err());
        assert_eq!(fs::read(&config).unwrap(), saved);
        doc.patch.as_object_mut().unwrap().remove("user_data_dir");
        doc.save().unwrap();
        assert_eq!(load().user_data_dir(), None);
        assert_eq!(
            fs::read_to_string(paths.user_data.join(schema)).unwrap(),
            "original"
        );
        assert_eq!(fs::read_to_string(other.join(schema)).unwrap(), "selected");
    }

    #[test]
    fn explicit_default_is_distinct_from_inheritance_and_conflicts_do_not_create_folders() {
        let temp = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: temp.path().to_owned(),
            user_data: temp.path().join("default"),
            logs: temp.path().join("logs"),
        };
        let inherited = temp.path().join("安装配置指定").join("Rime");
        fs::write(
            temp.path().join("weasel.json"),
            serde_json::json!({"user_data_dir": inherited}).to_string(),
        )
        .unwrap();
        let mut doc = Document::load(&paths).unwrap();
        let load = || weasel_common::settings::load(&paths, |w| panic!("{w}"));
        assert_eq!(load().user_data_dir(), Some(inherited.as_path()));
        doc.patch["user_data_dir"] = serde_json::json!("");
        doc.save().unwrap();
        assert_eq!(load().user_data_dir(), None);
        assert!(!inherited.exists());
        doc.patch.as_object_mut().unwrap().remove("user_data_dir");
        doc.save().unwrap();
        assert_eq!(load().user_data_dir(), Some(inherited.as_path()));
        assert!(inherited.is_dir());

        let stale = temp.path().join("stale");
        doc.patch["user_data_dir"] = serde_json::json!(stale);
        fs::write(&doc.path, b"{}").unwrap();
        assert!(doc.save().is_err());
        assert!(!stale.exists());
    }

    #[test]
    fn preserves_unknown_fields_and_rejects_external_changes() {
        let directory = tempfile::tempdir().unwrap();
        let paths = RuntimePaths {
            executable_directory: directory.path().to_path_buf(),
            user_data: directory.path().join("user"),
            logs: directory.path().join("logs"),
        };
        fs::create_dir_all(&paths.user_data).unwrap();
        let path = paths.user_data.join("weasel.custom.json");
        fs::write(
            &path,
            br#"{"themeSettings":{"future":{"value":42}},"ascii_mode":true,"legacy":{"custom":7},"app_options":{"a.exe":{"custom":false}}}"#,
        )
        .unwrap();
        let mut doc = Document::load(&paths).unwrap();
        doc.patch.as_object_mut().unwrap().remove("ascii_mode");
        doc.save().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["themeSettings"]["future"]["value"], 42);
        assert_eq!(saved["legacy"]["custom"], 7);
        assert_eq!(saved["app_options"]["a.exe"]["custom"], false);
        assert!(saved.get("ascii_mode").is_none());
        fs::write(&path, b"{}").unwrap();
        assert!(doc.save().is_err());
        assert_eq!(fs::read(&path).unwrap(), b"{}");
    }
}
