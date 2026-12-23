//! 处理宿主自身发起的文本或选区变更回调，必要时退出当前 composition。
//!
//! TSF 禁止在 `OnEndEdit` 回调期间发起新的写 edit session，因此这里只记录待收尾状态，
//! 由更新窗口在回调返回后统一完成清理。
use super::*;
use composition::{Uncommitted, is_deleted_by_host, is_outside};

impl TextService {
    pub(super) fn on_host_edit(
        &self,
        context: Ref<'_, ITfContext>,
        ec: TfEditCookie,
        record: Ref<'_, ITfEditRecord>,
    ) -> Result<()> {
        let Some(context) = context.to_owned() else {
            return Ok(());
        };
        let Some(state) = self.find_context(&context)? else {
            return Ok(());
        };
        let selection_changed = record
            .to_owned()
            .map(|record| unsafe { record.GetSelectionStatus() })
            .transpose()?
            .is_some_and(|changed| changed.as_bool());
        if selection_changed {
            self.queue_secure_field_probe(&state)?;
        }
        if state.editing.load(Ordering::Acquire) || !self.is_focused(&state)? {
            return Ok(());
        }
        // 宿主未提供有效选区时无法判断是否发生光标移动，按未移动处理
        let caret_moved = selection_changed && self.remember_caret(&state, ec).unwrap_or(false);
        let Some(composition) = self.lock(&state.composition)?.clone() else {
            // 尚未写入宿主的待提交内容属于移动前的光标位置，需在此放弃，对应 `HostText.tla` 中的 `MoveCaret`
            if caret_moved && !self.lock(&self.session)?.is_settled() {
                self.leave(Uncommitted::Keep)?;
            }
            return Ok(());
        };
        let range = unsafe { composition.GetRange()? };
        if is_deleted_by_host(&state, &range, ec)? {
            return self.leave(Uncommitted::Deleted);
        }
        if selection_changed
            && let Some((selected, _)) = selection(&context, ec)?
            && is_outside(&selected, &range, ec)?
        {
            self.leave(Uncommitted::Keep)?;
        }
        Ok(())
    }

    /// 处理宿主主动终止 composition 的回调；传入的写 `TfEditCookie` 仅在本次回调执行期间有效。
    pub(super) fn on_composition_terminated(
        &self,
        terminated: &ITfComposition,
        ec: TfEditCookie,
    ) -> Result<()> {
        let Some(state) = self.focused_state()? else {
            return Ok(());
        };
        if self.lock(&state.composition)?.as_ref() != Some(terminated) {
            return Ok(());
        }
        self.leave(Uncommitted::Keep)?;
        let leftover = self
            .lock(&self.leftovers)?
            .pop_if(|leftover| leftover.composition == *terminated);
        match leftover {
            Some(leftover) => self.finish(leftover, ec, true),
            None => Ok(()),
        }
    }
}
