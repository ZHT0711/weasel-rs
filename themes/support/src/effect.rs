//! 供 `Windows.UI.Composition` 消费的原生 Direct2D 效果 COM 包装，不依赖 Win2D。
//!
//! 暴露 [`Property`] 与 [`Effect`]，供需要亚克力或毛玻璃宿主背景的主题复用。

use crate::d2d_bindings::{Windows, *};
use Windows::Foundation::{IPropertyValue, PropertyValue};
use Windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use std::sync::Mutex;
use windows_core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};

/// D2D 效果原生属性支持的 WinRT 值类型。
pub enum Property {
    /// 单个 32 位浮点属性。
    Float(f32),
    /// 32 位浮点数组属性，例如颜色矩阵或混合权重。
    Floats(Vec<f32>),
    /// 32 位无符号整数属性。
    Uint(u32),
    /// 布尔属性。
    Bool(bool),
}

/// 将 D2D 效果 ID、原生索引属性和输入节点暴露为 Composition 效果源。
///
/// 除 Composition 可读写的名称外，其余字段在创建后保持不变。
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
pub struct Effect {
    /// D2D CLSID，决定原生效果类型。
    id: GUID,
    /// Composition 可读写的效果名称；锁中毒时接口方法返回 `E_UNEXPECTED`。
    name: Mutex<HSTRING>,
    /// 按 D2D 原生属性索引排列的参数。
    properties: Vec<Property>,
    /// 效果输入节点；强引用保证整棵效果树在绑定期间存活。
    sources: Vec<IGraphicsEffectSource>,
}

impl Effect {
    /// 创建作为效果源使用的 COM 对象，并固定其属性与输入节点。
    pub fn source(
        id: GUID,
        properties: Vec<Property>,
        sources: Vec<IGraphicsEffectSource>,
    ) -> IGraphicsEffectSource {
        Self {
            id,
            name: Mutex::new(HSTRING::new()),
            properties,
            sources,
        }
        .into()
    }
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffect_Impl for Effect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(self
            .name
            .lock()
            .map_err(|_| windows_core::Error::from_hresult(E_UNEXPECTED))?
            .clone())
    }

    fn SetName(&self, value: &HSTRING) -> Result<()> {
        *self
            .name
            .lock()
            .map_err(|_| windows_core::Error::from_hresult(E_UNEXPECTED))? = value.clone();
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(self.id)
    }

    fn GetNamedPropertyMapping(&self, _: &PCWSTR, _: *mut u32, _: *mut i32) -> Result<()> {
        // 属性均按 D2D 原生索引提供，无需命名属性映射。
        Err(windows_core::Error::from_hresult(E_INVALIDARG))
    }

    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.properties.len() as u32)
    }

    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let value = match self.properties.get(index as usize) {
            Some(Property::Float(v)) => PropertyValue::CreateSingle(*v)?,
            Some(Property::Floats(v)) => PropertyValue::CreateSingleArray(v)?,
            Some(Property::Uint(v)) => PropertyValue::CreateUInt32(*v)?,
            Some(Property::Bool(v)) => PropertyValue::CreateBoolean(*v)?,
            None => return Err(windows_core::Error::from_hresult(E_INVALIDARG)),
        };
        value.cast()
    }

    fn GetSourceCount(&self) -> Result<u32> {
        Ok(self.sources.len() as u32)
    }

    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        self.sources
            .get(index as usize)
            .cloned()
            .ok_or_else(|| windows_core::Error::from_hresult(E_INVALIDARG))
    }
}
