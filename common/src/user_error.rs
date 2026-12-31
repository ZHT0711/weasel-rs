//! 面向用户的本地化错误结构，将简体中文说明与技术诊断详情分离。

use std::fmt;

/// 结构化的用户可见错误。
///
/// `summary` 与 `hint` 面向最终用户，始终使用简洁的简体中文；
/// `detail` 保留退出码、系统错误码或底层异常文本，用于日志记录和
/// Task Dialog 的可展开诊断区域。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserError {
    /// 面向用户的简体中文错误摘要。
    pub summary: String,
    /// 可选的下一步恢复建议。
    pub hint: Option<String>,
    /// 可选的技术诊断详情。
    pub detail: Option<String>,
}

impl UserError {
    /// 创建仅包含简体中文摘要的用户错误。
    pub fn new(summary: impl Into<String>) -> Self {
        Self {
            summary: summary.into(),
            hint: None,
            detail: None,
        }
    }

    /// 附加面向用户的恢复建议；空白文本会被忽略。
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        let hint = hint.into();
        if !hint.trim().is_empty() {
            self.hint = Some(hint);
        }
        self
    }

    /// 附加技术诊断详情，用于日志和 Task Dialog 展开区；空白文本会被忽略。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        if !detail.trim().is_empty() {
            self.detail = Some(detail);
        }
        self
    }

    /// 生成面向用户展示的正文（摘要加可选的恢复建议）。
    pub fn content(&self) -> String {
        match &self.hint {
            Some(hint) => format!("{}\n\n{hint}", self.summary),
            None => self.summary.clone(),
        }
    }

    /// 返回适合放入 Task Dialog 展开区的诊断详情。
    pub fn expanded_detail(&self) -> Option<&str> {
        self.detail.as_deref()
    }

    /// 生成适合写入组件日志的完整文本，保留技术诊断详情。
    pub fn log_text(&self) -> String {
        match &self.detail {
            Some(detail) => format!("{} ({detail})", self.summary),
            None => self.summary.clone(),
        }
    }
}

impl fmt::Display for UserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.content())
    }
}

impl std::error::Error for UserError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_user_content_and_keeps_technical_details_separate() {
        let error = UserError::new("无法打开目标。")
            .with_hint("请确认文件是否存在。")
            .with_detail("ShellExecuteW code=2");
        assert_eq!(error.content(), "无法打开目标。\n\n请确认文件是否存在。");
        assert_eq!(error.expanded_detail(), Some("ShellExecuteW code=2"));
        assert_eq!(error.log_text(), "无法打开目标。 (ShellExecuteW code=2)");
    }

    #[test]
    fn ignores_empty_hint_and_detail() {
        let error = UserError::new("操作失败。")
            .with_hint("   ")
            .with_detail("");
        assert_eq!(error.content(), "操作失败。");
        assert_eq!(error.expanded_detail(), None);
        assert_eq!(error.log_text(), "操作失败。");
    }
}
