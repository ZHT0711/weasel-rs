//! 模拟自行绘制候选列表的 UILess 宿主。

use std::cell::Cell;

use windows_core::{BOOL, ComObject, Interface, Result, implement};

use crate::bindings::*;

#[implement(ITfUIElementSink)]
struct Sink {
    element: Cell<Option<u32>>,
    /// 下次 `BeginUIElement` 时停用该 TIP，用于模拟宿主重入。
    deactivates: Cell<Option<ITfTextInputProcessor>>,
}

impl ITfUIElementSink_Impl for Sink_Impl {
    fn BeginUIElement(&self, _: u32, show: *mut BOOL) -> Result<()> {
        if let Some(processor) = self.deactivates.take() {
            unsafe { processor.Deactivate() }.ok()?;
        }
        unsafe { *show = false.into() };
        Ok(())
    }

    /// 按 UILess Mode Overview 的约定，隐藏候选窗后从首次 `UpdateUIElement` 开始读取候选。
    fn UpdateUIElement(&self, id: u32) -> Result<()> {
        self.element.set(Some(id));
        Ok(())
    }

    fn EndUIElement(&self, _: u32) -> Result<()> {
        self.element.set(None);
        Ok(())
    }
}

pub struct UiHost {
    manager: ITfUIElementMgr,
    sink: ComObject<Sink>,
    cookie: u32,
}

impl UiHost {
    pub fn attach(thread_mgr: &ITfThreadMgr) -> Self {
        let sink = ComObject::new(Sink {
            element: Cell::new(None),
            deactivates: Cell::new(None),
        });
        let source: ITfSource = thread_mgr.cast().unwrap();
        let interface: ITfUIElementSink = sink.to_interface();
        let cookie = unsafe { source.AdviseSink(&ITfUIElementSink::IID, &interface) }.unwrap();
        Self {
            manager: thread_mgr.cast().unwrap(),
            sink,
            cookie,
        }
    }

    fn list(&self) -> Option<ITfCandidateListUIElement> {
        let element = unsafe { self.manager.GetUIElement(self.sink.element.get()?) };
        Some(element.unwrap().cast().unwrap())
    }

    pub fn candidates(&self) -> Vec<String> {
        let Some(list) = self.list() else {
            return Vec::new();
        };
        let count = unsafe { list.GetCount() }.unwrap();
        (0..count)
            .map(|index| String::from_utf16_lossy(&unsafe { list.GetString(index) }.unwrap()))
            .collect()
    }

    /// 直接调用虚表，以区分 `S_OK` 与 `S_FALSE`。
    pub fn selection_status(&self) -> windows_core::HRESULT {
        let list = self.list().unwrap();
        let mut selected = 0;
        unsafe { (list.vtable().GetSelection)(list.as_raw(), &mut selected) }
    }

    pub fn show(&self, is_shown: bool) {
        unsafe { self.list().unwrap().Show(is_shown) }.unwrap();
    }

    pub fn deactivate_on_begin(&self, processor: ITfTextInputProcessor) {
        self.sink.deactivates.set(Some(processor));
    }
}

impl Drop for UiHost {
    fn drop(&mut self) {
        let source: ITfSource = self.manager.cast().unwrap();
        let _ = unsafe { source.UnadviseSink(self.cookie) };
    }
}
