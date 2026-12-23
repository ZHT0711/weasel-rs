//! 用于端到端测试的真实 TSF 宿主实现（`ITextStoreACP`），允许测试代码精确控制编辑锁的批准时机。

use std::cell::{Cell, RefCell};

use windows_core::{ComObject, IUnknown, Interface, Ref, Result, implement};

use crate::bindings::*;

const VIEW: TsViewCookie = TsViewCookie(1);

/// 控制测试宿主如何响应 TSF 的 `RequestLock` 编辑锁请求。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Editing {
    Allowed,
    /// 拒绝同步写锁，将异步写锁请求挂起，直到测试调用 [`TextStore::grant`] 时再批准。
    Postponed,
    /// 拒绝所有读/写锁请求，直接返回 `E_FAIL`。
    Refused,
}

/// 模拟单个输入框的文本存储与选区状态。
#[implement(ITextStoreACP, ITfContextOwnerCompositionSink)]
pub struct TextStore {
    text: RefCell<Vec<u16>>,
    selection: Cell<(i32, i32)>,
    sink: RefCell<Option<ITextStoreACPSink>>,
    editing: Cell<Editing>,
    lock: Cell<u32>,
    postponed: Cell<u32>,
    /// 记录最近一次进入 composition 时文档中已有的文本内容。
    text_before_composition: RefCell<Option<String>>,
}

impl TextStore {
    pub fn new() -> ComObject<Self> {
        ComObject::new(Self {
            text: RefCell::default(),
            selection: Cell::default(),
            sink: RefCell::default(),
            editing: Cell::new(Editing::Allowed),
            lock: Cell::new(0),
            postponed: Cell::new(0),
            text_before_composition: RefCell::default(),
        })
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text.borrow())
    }

    pub fn text_before_composition(&self) -> Option<String> {
        self.text_before_composition.borrow().clone()
    }

    pub fn set_editing(&self, editing: Editing) {
        self.editing.set(editing);
        if editing == Editing::Allowed {
            self.grant();
        }
    }

    /// 批准并执行此前挂起的异步编辑锁请求。
    pub fn grant(&self) {
        let flags = self.postponed.take();
        if flags != 0 {
            let _ = self.run_locked(flags);
        }
    }

    /// 模拟宿主应用自身在当前插入点直接输入文本，并向 TSF 发送文本与选区变更通知。
    pub fn type_natively(&self, text: &str) {
        let (start, end) = self.selection.get();
        let change = self.replace(start, end, text.encode_utf16().collect());
        self.selection.set((change.acpNewEnd, change.acpNewEnd));
        if let Some(sink) = self.sink() {
            let _ = unsafe { sink.OnTextChange(0, &change) };
            let _ = unsafe { sink.OnSelectionChange() };
        }
    }

    pub fn move_caret(&self, position: i32) {
        self.selection.set((position, position));
        if let Some(sink) = self.sink() {
            let _ = unsafe { sink.OnSelectionChange() };
        }
    }

    fn sink(&self) -> Option<ITextStoreACPSink> {
        self.sink.borrow().clone()
    }

    fn run_locked(&self, flags: u32) -> windows_core::HRESULT {
        let Some(sink) = self.sink() else {
            return E_FAIL;
        };
        self.lock.set(flags);
        let result = unsafe { sink.OnLockGranted(flags) };
        self.lock.set(0);
        result
    }

    fn replace(&self, start: i32, end: i32, new: Vec<u16>) -> TS_TEXTCHANGE {
        let length = new.len() as i32;
        self.text
            .borrow_mut()
            .splice(start as usize..end as usize, new);
        TS_TEXTCHANGE {
            acpStart: start,
            acpOldEnd: end,
            acpNewEnd: start + length,
        }
    }

    fn check_lock(&self, needed: u32) -> Result<()> {
        if self.lock.get() & needed == needed {
            Ok(())
        } else {
            fail(TS_E_NOLOCK)
        }
    }

    fn end(&self) -> i32 {
        self.text.borrow().len() as i32
    }
}

fn fail<Value>(code: i32) -> Result<Value> {
    Err(windows_core::HRESULT(code).into())
}

/// SAFETY: 当 `length > 0` 时，`text` 必须指向至少包含 `length` 个有效 UTF-16 code unit 的内存区域。
unsafe fn read(text: *const u16, length: u32) -> Vec<u16> {
    if length == 0 {
        return Vec::new();
    }
    unsafe { std::slice::from_raw_parts(text, length as usize) }.to_vec()
}

impl ITfContextOwnerCompositionSink_Impl for TextStore_Impl {
    fn OnStartComposition(&self, _: Ref<'_, ITfCompositionView>) -> Result<windows_core::BOOL> {
        *self.text_before_composition.borrow_mut() = Some(self.text());
        Ok(true.into())
    }

    fn OnUpdateComposition(
        &self,
        _: Ref<'_, ITfCompositionView>,
        _: Ref<'_, ITfRange>,
    ) -> Result<()> {
        Ok(())
    }

    fn OnEndComposition(&self, _: Ref<'_, ITfCompositionView>) -> Result<()> {
        Ok(())
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl ITextStoreACP_Impl for TextStore_Impl {
    fn AdviseSink(
        &self,
        _: *const windows_core::GUID,
        sink: Ref<'_, IUnknown>,
        _: u32,
    ) -> Result<()> {
        *self.sink.borrow_mut() = Some(sink.ok()?.cast()?);
        Ok(())
    }

    fn UnadviseSink(&self, _: Ref<'_, IUnknown>) -> Result<()> {
        self.sink.take();
        Ok(())
    }

    fn RequestLock(&self, flags: u32) -> Result<windows_core::HRESULT> {
        if self.editing.get() == Editing::Refused {
            return fail(E_FAIL.0);
        }
        let is_sync = flags & TS_LF_SYNC != 0;
        let writes = flags & TS_LF_READWRITE == TS_LF_READWRITE;
        let is_postponed = writes && self.editing.get() == Editing::Postponed;
        if self.lock.get() != 0 || is_postponed {
            if is_sync {
                return Ok(windows_core::HRESULT(TS_E_SYNCHRONOUS));
            }
            self.postponed.set(self.postponed.get() | flags);
            return Ok(windows_core::HRESULT(TS_S_ASYNC));
        }
        Ok(self.run_locked(flags))
    }

    fn GetStatus(&self) -> Result<TS_STATUS> {
        Ok(TS_STATUS::default())
    }

    fn QueryInsert(
        &self,
        start: i32,
        end: i32,
        _: u32,
        result_start: *mut i32,
        result_end: *mut i32,
    ) -> Result<()> {
        unsafe {
            *result_start = start;
            *result_end = end;
        }
        Ok(())
    }

    fn GetSelection(
        &self,
        _: u32,
        _: u32,
        selection: *mut TS_SELECTION_ACP,
        fetched: *mut u32,
    ) -> Result<()> {
        self.check_lock(TS_LF_READ)?;
        let (start, end) = self.selection.get();
        unsafe {
            *selection = TS_SELECTION_ACP {
                acpStart: start,
                acpEnd: end,
                ..Default::default()
            };
            *fetched = 1;
        }
        Ok(())
    }

    fn SetSelection(&self, _: u32, selection: *const TS_SELECTION_ACP) -> Result<()> {
        self.check_lock(TS_LF_READWRITE)?;
        let selection = unsafe { &*selection };
        self.selection.set((selection.acpStart, selection.acpEnd));
        Ok(())
    }

    fn GetText(
        &self,
        start: i32,
        end: i32,
        plain: *mut u16,
        plain_capacity: u32,
        plain_length: *mut u32,
        runs: *mut TS_RUNINFO,
        run_capacity: u32,
        run_count: *mut u32,
        next: *mut i32,
    ) -> Result<()> {
        self.check_lock(TS_LF_READ)?;
        let end = if end < 0 { self.end() } else { end };
        if start < 0 || end > self.end() || start > end {
            return fail(TS_E_INVALIDPOS);
        }
        let mut length = (end - start) as u32;
        if plain_capacity > 0 {
            length = length.min(plain_capacity);
        }
        unsafe {
            if plain_capacity > 0 {
                let text = self.text.borrow();
                plain.copy_from_nonoverlapping(text[start as usize..].as_ptr(), length as usize);
            }
            *plain_length = if plain_capacity > 0 { length } else { 0 };
            *run_count = 0;
            if run_capacity > 0 && length > 0 {
                *runs = TS_RUNINFO {
                    uCount: length,
                    ..Default::default()
                };
                *run_count = 1;
            }
            *next = start + length as i32;
        }
        Ok(())
    }

    fn SetText(
        &self,
        _: u32,
        start: i32,
        end: i32,
        text: *const u16,
        length: u32,
    ) -> Result<TS_TEXTCHANGE> {
        self.check_lock(TS_LF_READWRITE)?;
        if start < 0 || end > self.end() || start > end {
            return fail(TS_E_INVALIDPOS);
        }
        let change = self.replace(start, end, unsafe { read(text, length) });
        self.selection.set((change.acpNewEnd, change.acpNewEnd));
        Ok(change)
    }

    fn InsertTextAtSelection(
        &self,
        flags: u32,
        text: *const u16,
        length: u32,
        result_start: *mut i32,
        result_end: *mut i32,
        change: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        self.check_lock(TS_LF_READ)?;
        let (start, end) = self.selection.get();
        let mut range = (start, end);
        if flags & TS_IAS_QUERYONLY == 0 {
            self.check_lock(TS_LF_READWRITE)?;
            let made = self.replace(start, end, unsafe { read(text, length) });
            range = (made.acpStart, made.acpNewEnd);
            self.selection.set(range);
            if !change.is_null() {
                unsafe { *change = made };
            }
        }
        unsafe {
            if !result_start.is_null() {
                *result_start = range.0;
            }
            if !result_end.is_null() {
                *result_end = range.1;
            }
        }
        Ok(())
    }

    fn GetEndACP(&self) -> Result<i32> {
        self.check_lock(TS_LF_READ)?;
        Ok(self.end())
    }

    fn GetActiveView(&self) -> Result<TsViewCookie> {
        Ok(VIEW)
    }

    fn GetTextExt(
        &self,
        _: TsViewCookie,
        start: i32,
        end: i32,
        rect: *mut RECT,
        clipped: *mut windows_core::BOOL,
    ) -> Result<()> {
        const WIDTH: i32 = 10;
        const HEIGHT: i32 = 20;
        unsafe {
            *rect = RECT {
                left: start * WIDTH,
                top: 0,
                right: end * WIDTH,
                bottom: HEIGHT,
            };
            *clipped = false.into();
        }
        Ok(())
    }

    fn GetScreenExt(&self, _: TsViewCookie) -> Result<RECT> {
        Ok(RECT::default())
    }

    fn GetWnd(&self, _: TsViewCookie) -> Result<HWND> {
        Ok(HWND::default())
    }

    fn GetACPFromPoint(&self, _: TsViewCookie, _: *const POINT, _: u32) -> Result<i32> {
        Err(E_NOTIMPL.into())
    }

    fn GetFormattedText(&self, _: i32, _: i32) -> Result<IDataObject> {
        Err(E_NOTIMPL.into())
    }

    fn GetEmbedded(
        &self,
        _: i32,
        _: *const windows_core::GUID,
        _: *const windows_core::GUID,
        _: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryInsertEmbedded(
        &self,
        _: *const windows_core::GUID,
        _: *const FORMATETC,
    ) -> Result<windows_core::BOOL> {
        Ok(false.into())
    }

    fn InsertEmbedded(
        &self,
        _: u32,
        _: i32,
        _: i32,
        _: Ref<'_, IDataObject>,
    ) -> Result<TS_TEXTCHANGE> {
        Err(E_NOTIMPL.into())
    }

    fn InsertEmbeddedAtSelection(
        &self,
        _: u32,
        _: Ref<'_, IDataObject>,
        _: *mut i32,
        _: *mut i32,
        _: *mut TS_TEXTCHANGE,
    ) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn RequestSupportedAttrs(&self, _: u32, _: u32, _: *const TS_ATTRID) -> Result<()> {
        Ok(())
    }

    fn RequestAttrsAtPosition(&self, _: i32, _: u32, _: *const TS_ATTRID, _: u32) -> Result<()> {
        Ok(())
    }

    fn RequestAttrsTransitioningAtPosition(
        &self,
        _: i32,
        _: u32,
        _: *const TS_ATTRID,
        _: u32,
    ) -> Result<()> {
        Ok(())
    }

    fn FindNextAttrTransition(
        &self,
        _: i32,
        halt: i32,
        _: u32,
        _: *const TS_ATTRID,
        _: u32,
        next: *mut i32,
        found: *mut windows_core::BOOL,
        offset: *mut i32,
    ) -> Result<()> {
        unsafe {
            *next = halt;
            *found = false.into();
            *offset = 0;
        }
        Ok(())
    }

    fn RetrieveRequestedAttrs(&self, _: u32, _: *mut TS_ATTRVAL, fetched: *mut u32) -> Result<()> {
        unsafe { *fetched = 0 };
        Ok(())
    }
}
