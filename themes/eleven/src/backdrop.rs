//! eleven 主题宿主窗口的 Composition `HostBackdrop` 亚克力背景层。
//!
//! 候选窗始终以 `WS_EX_NOACTIVATE` 非激活状态显示，而系统 XAML `AcrylicBrush` 在
//! 窗口失焦时会退回不透明纯色。本模块在宿主 HWND 上创建位于 XAML Island 下方的
//! `DesktopWindowTarget`（`isTopmost = false`），直接用 D2D 效果树渲染亚克力模糊
//! 材质；关闭系统透明效果或配置不透明背景色时切换为纯色画刷。

use crate::d2d_bindings::{Windows, *};
use std::cell::{Cell, RefCell};
use std::sync::Mutex;
use weasel_theme_support::windows_numerics::Vector2;
use windows_core::{GUID, HSTRING, Interface, PCWSTR, Result, implement};

use Windows::Foundation::{IPropertyValue, PropertyValue};
use Windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use Windows::UI::Composition::{
    CompositionBrush, CompositionEffectSourceParameter, Compositor, Desktop::DesktopWindowTarget,
    SpriteVisual,
};

const ACRYLIC_BLUR_SIGMA_DIP: f32 = 30.0;
const BASE_DPI: f32 = 96.0;
const D2D_GAUSSIAN_BLUR_OPTIMIZATION_BALANCED: u32 = 1;
const D2D_BORDER_MODE_HARD: u32 = 1;
const D2D_COLORMATRIX_ALPHA_PREMULTIPLIED: u32 = 1;

const REC709_RED: f32 = 0.2126;
const REC709_GREEN: f32 = 0.7152;
const REC709_BLUE: f32 = 0.0722;

const LIGHT_TINT_RGB: [u8; 3] = [0xFC, 0xFC, 0xFC];
const LIGHT_FALLBACK_RGB: [u8; 3] = [0xF9, 0xF9, 0xF9];
const LIGHT_TINT_OPACITY: f32 = 0.12;
const LIGHT_LUMINOSITY_OPACITY: f32 = 0.76;

const DARK_TINT_RGB: [u8; 3] = [0x2C, 0x2C, 0x2C];
const DARK_FALLBACK_RGB: [u8; 3] = [0x2C, 0x2C, 0x2C];
const DARK_TINT_OPACITY: f32 = 0.18;
const DARK_LUMINOSITY_OPACITY: f32 = 0.78;

const CUSTOM_LUMINOSITY_FLOOR: f32 = 0.65;
const HOST_BACKDROP_PARAM: &str = "HostBackdrop";

/// 单次渲染所需的宿主背景材质规格。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropSpec {
    /// 是否启用 `HostBackdrop` 模糊透光；为 `false` 时直接填充 `fallback`。
    pub translucent: bool,
    /// 亚克力叠色 RGB。
    pub tint_rgb: [u8; 3],
    /// 亚克力叠色不透明度（`0.0..=1.0`）。
    pub tint_opacity: f32,
    /// 亚克力光度混合不透明度（`0.0..=1.0`）。
    pub luminosity_opacity: f32,
    /// 不可用或关闭透明效果时的不透明回退色。
    pub fallback: crate::bindings::Color,
}

impl BackdropSpec {
    /// 根据系统明暗模式、用户自定义背景色和系统透明开关解析材质规格。
    pub fn resolve(
        dark: bool,
        custom_background: Option<crate::bindings::Color>,
        transparency_enabled: bool,
    ) -> Self {
        let base_rgb = if dark {
            DARK_FALLBACK_RGB
        } else {
            LIGHT_FALLBACK_RGB
        };
        match custom_background {
            None => Self {
                translucent: transparency_enabled,
                tint_rgb: if dark { DARK_TINT_RGB } else { LIGHT_TINT_RGB },
                tint_opacity: if dark {
                    DARK_TINT_OPACITY
                } else {
                    LIGHT_TINT_OPACITY
                },
                luminosity_opacity: if dark {
                    DARK_LUMINOSITY_OPACITY
                } else {
                    LIGHT_LUMINOSITY_OPACITY
                },
                fallback: opaque(base_rgb),
            },
            Some(color) if color.A == u8::MAX => Self {
                translucent: false,
                tint_rgb: [color.R, color.G, color.B],
                tint_opacity: 1.0,
                luminosity_opacity: 1.0,
                fallback: color,
            },
            Some(color) => {
                let alpha = color.A as f32 / 255.0;
                Self {
                    translucent: transparency_enabled,
                    tint_rgb: [color.R, color.G, color.B],
                    tint_opacity: alpha,
                    luminosity_opacity: alpha.max(CUSTOM_LUMINOSITY_FLOOR),
                    fallback: blend_over_opaque(color, base_rgb),
                }
            }
        }
    }
}

/// 将 WinUI Fluent Luminosity + Tint 两步混合折叠为单次 5×4 D2D 行主序颜色矩阵。
pub(crate) fn acrylic_matrix(
    tint_rgb: [u8; 3],
    tint_opacity: f32,
    luminosity_opacity: f32,
) -> [f32; 20] {
    let t_r = tint_rgb[0] as f32 / 255.0;
    let t_g = tint_rgb[1] as f32 / 255.0;
    let t_b = tint_rgb[2] as f32 / 255.0;
    let alpha_t = tint_opacity.clamp(0.0, 1.0);
    let alpha_l = luminosity_opacity.clamp(0.0, 1.0);
    let k = 1.0 - alpha_t;
    let m = k * alpha_l;
    let y_t = REC709_RED * t_r + REC709_GREEN * t_g + REC709_BLUE * t_b;
    let offset = m * y_t;
    [
        k - m * REC709_RED,
        -m * REC709_RED,
        -m * REC709_RED,
        0.0,
        -m * REC709_GREEN,
        k - m * REC709_GREEN,
        -m * REC709_GREEN,
        0.0,
        -m * REC709_BLUE,
        -m * REC709_BLUE,
        k - m * REC709_BLUE,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        offset + alpha_t * t_r,
        offset + alpha_t * t_g,
        offset + alpha_t * t_b,
        1.0,
    ]
}

fn opaque(rgb: [u8; 3]) -> crate::bindings::Color {
    crate::bindings::Color {
        A: u8::MAX,
        R: rgb[0],
        G: rgb[1],
        B: rgb[2],
    }
}

fn blend_over_opaque(fg: crate::bindings::Color, bg: [u8; 3]) -> crate::bindings::Color {
    let alpha = fg.A as f32 / 255.0;
    let inv = 1.0 - alpha;
    let mix = |f: u8, b: u8| {
        (f as f32 * alpha + b as f32 * inv)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    crate::bindings::Color {
        A: u8::MAX,
        R: mix(fg.R, bg[0]),
        G: mix(fg.G, bg[1]),
        B: mix(fg.B, bg[2]),
    }
}

fn d2d_color(color: crate::bindings::Color) -> Windows::UI::Color {
    Windows::UI::Color {
        A: color.A,
        R: color.R,
        G: color.G,
        B: color.B,
    }
}

enum Property {
    Float(f32),
    Floats(Vec<f32>),
    Uint(u32),
    Bool(bool),
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect {
    id: GUID,
    name: Mutex<HSTRING>,
    properties: Vec<Property>,
    sources: Vec<IGraphicsEffectSource>,
}

impl Effect {
    fn source(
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

fn create_acrylic_brush(
    compositor: &Compositor,
    spec: BackdropSpec,
    dpi: u32,
) -> Result<CompositionBrush> {
    let source_name = HSTRING::from(HOST_BACKDROP_PARAM);
    let source: IGraphicsEffectSource =
        CompositionEffectSourceParameter::Create(&source_name)?.cast()?;
    let sigma = ACRYLIC_BLUR_SIGMA_DIP * dpi.max(1) as f32 / BASE_DPI;
    let blur = Effect::source(
        CLSID_D2D1GaussianBlur,
        vec![
            Property::Float(sigma),
            Property::Uint(D2D_GAUSSIAN_BLUR_OPTIMIZATION_BALANCED),
            Property::Uint(D2D_BORDER_MODE_HARD),
        ],
        vec![source],
    );
    let matrix = acrylic_matrix(spec.tint_rgb, spec.tint_opacity, spec.luminosity_opacity);
    let tinted: IGraphicsEffect = Effect::source(
        CLSID_D2D1ColorMatrix,
        vec![
            Property::Floats(matrix.to_vec()),
            Property::Uint(D2D_COLORMATRIX_ALPHA_PREMULTIPLIED),
            Property::Bool(true),
        ],
        vec![blur],
    )
    .cast()?;
    let brush = compositor.CreateEffectFactory(&tinted)?.CreateBrush()?;
    brush.SetSourceParameter(&source_name, &compositor.CreateHostBackdropBrush()?)?;
    brush.cast()
}

/// 绑定在宿主 HWND 上的 Composition 背景层；须留在创建它的 UI STA 上使用和销毁。
pub struct WindowBackdrop {
    hwnd: HWND,
    compositor: Compositor,
    target: DesktopWindowTarget,
    visual: SpriteVisual,
    desired: Cell<Option<BackdropSpec>>,
    applied: RefCell<Option<(BackdropSpec, u32)>>,
}

impl WindowBackdrop {
    /// 当 XAML Island 已启用背景透明时，在宿主 HWND 下方创建 Composition 背景目标。
    pub fn new(hwnd: crate::bindings::HWND, xaml_transparent: bool) -> Option<Box<Self>> {
        if !xaml_transparent {
            return None;
        }
        let d2d_hwnd = HWND(hwnd.0);
        let created = (|| -> Result<Box<Self>> {
            let compositor = Compositor::new()?;
            let interop: ICompositorDesktopInterop = compositor.cast()?;
            let target: DesktopWindowTarget =
                unsafe { interop.CreateDesktopWindowTarget(d2d_hwnd, false)?.cast()? };
            let visual = compositor.CreateSpriteVisual()?;
            target.SetRoot(&visual)?;
            Ok(Box::new(Self {
                hwnd: d2d_hwnd,
                compositor,
                target,
                visual,
                desired: Cell::new(None),
                applied: RefCell::new(None),
            }))
        })();
        match created {
            Ok(backdrop) => Some(backdrop),
            Err(error) => {
                crate::diagnostics::record(format_args!(
                    "host backdrop initialization failed; using solid XAML fallback: {error}"
                ));
                None
            }
        }
    }

    /// 记录期望的背景规格；不在持借用状态下调用 Win32 窗口定位 API。
    pub fn set_spec(&self, spec: BackdropSpec) {
        self.desired.set(Some(spec));
    }

    /// 同步背景视觉尺寸；仅当材质规格或 DPI 变化时重建画刷并更新 DWM 属性。
    pub fn sync(&self, width: i32, height: i32, dpi: u32) {
        let size = Vector2 {
            x: width.max(0) as f32,
            y: height.max(0) as f32,
        };
        if let Err(error) = self.visual.SetSize(size) {
            crate::diagnostics::record(format_args!("host backdrop resize failed: {error}"));
        }
        let Some(spec) = self.desired.get() else {
            return;
        };
        let dpi = dpi.max(1);
        let key = (spec, dpi);
        let Ok(mut applied) = self.applied.try_borrow_mut() else {
            return;
        };
        if *applied == Some(key) {
            return;
        }
        let enabled = windows_core::BOOL(i32::from(spec.translucent));
        let dwm_result = unsafe {
            DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH as u32,
                &enabled as *const _ as *const core::ffi::c_void,
                std::mem::size_of_val(&enabled) as u32,
            )
            .ok()
        };
        let brush_result: Result<CompositionBrush> = if spec.translucent && dwm_result.is_ok() {
            create_acrylic_brush(&self.compositor, spec, dpi)
        } else {
            if spec.translucent
                && let Err(error) = &dwm_result
            {
                crate::diagnostics::record(format_args!(
                    "DWMWA_USE_HOSTBACKDROPBRUSH rejected; using solid fallback: {error}"
                ));
            }
            self.compositor
                .CreateColorBrushWithColor(d2d_color(spec.fallback))
                .and_then(|brush| brush.cast())
        };
        let brush = match brush_result {
            Ok(brush) => brush,
            Err(error) => {
                crate::diagnostics::record(format_args!(
                    "acrylic host backdrop brush unavailable; using solid fallback: {error}"
                ));
                match self
                    .compositor
                    .CreateColorBrushWithColor(d2d_color(spec.fallback))
                    .and_then(|brush| brush.cast())
                {
                    Ok(solid) => solid,
                    Err(solid_error) => {
                        crate::diagnostics::record(format_args!(
                            "solid fallback backdrop brush failed: {solid_error}"
                        ));
                        return;
                    }
                }
            }
        };
        if let Err(error) = self.visual.SetBrush(&brush) {
            crate::diagnostics::record(format_args!("host backdrop brush assign failed: {error}"));
            return;
        }
        *applied = Some(key);
    }
}

impl Drop for WindowBackdrop {
    fn drop(&mut self) {
        let _ = self.target.SetRoot(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_matrix(matrix: &[f32; 20], rgb: [f32; 3]) -> [f32; 3] {
        let out = |col: usize| {
            (rgb[0] * matrix[col]
                + rgb[1] * matrix[4 + col]
                + rgb[2] * matrix[8 + col]
                + matrix[16 + col])
                .clamp(0.0, 1.0)
        };
        [out(0), out(1), out(2)]
    }

    #[test]
    fn system_defaults_keep_noticeable_translucency_and_contrast() {
        for (dark, text_lum) in [(false, 0.1), (true, 1.0)] {
            let spec = BackdropSpec::resolve(dark, None, true);
            assert!(spec.translucent);
            let matrix = acrylic_matrix(spec.tint_rgb, spec.tint_opacity, spec.luminosity_opacity);
            let on_black = apply_matrix(&matrix, [0.0, 0.0, 0.0]);
            let on_white = apply_matrix(&matrix, [1.0, 1.0, 1.0]);
            let diff = (on_white[0] - on_black[0]).abs()
                + (on_white[1] - on_black[1]).abs()
                + (on_white[2] - on_black[2]).abs();
            assert!(diff > 0.35, "expected translucent contrast, got {diff}");
            for sample in [on_black, on_white] {
                let bg_lum =
                    REC709_RED * sample[0] + REC709_GREEN * sample[1] + REC709_BLUE * sample[2];
                assert!((bg_lum - text_lum).abs() > 0.5);
            }
        }
        assert!(!BackdropSpec::resolve(true, None, false).translucent);
    }

    #[test]
    fn acrylic_matrix_preserves_chroma_hue() {
        let spec = BackdropSpec::resolve(false, None, true);
        let matrix = acrylic_matrix(spec.tint_rgb, spec.tint_opacity, spec.luminosity_opacity);
        let on_blue = apply_matrix(&matrix, [0.0, 0.0, 1.0]);
        assert!(on_blue[2] > on_blue[0] + 0.15);
        assert!(on_blue[2] > on_blue[1] + 0.15);
    }

    #[test]
    fn opaque_custom_background_disables_translucency_and_is_constant() {
        let custom = crate::bindings::Color {
            A: 0xFF,
            R: 0x20,
            G: 0x40,
            B: 0x60,
        };
        let spec = BackdropSpec::resolve(true, Some(custom), true);
        assert!(!spec.translucent);
        assert_eq!(spec.fallback, custom);
        let matrix = acrylic_matrix(spec.tint_rgb, spec.tint_opacity, spec.luminosity_opacity);
        let on_black = apply_matrix(&matrix, [0.0, 0.0, 0.0]);
        let on_white = apply_matrix(&matrix, [1.0, 1.0, 1.0]);
        for c in 0..3 {
            assert!((on_black[c] - on_white[c]).abs() < 1e-5);
        }
    }

    #[test]
    fn translucent_custom_background_preblends_opaque_fallback() {
        let custom = crate::bindings::Color {
            A: 0x80,
            R: 0xFF,
            G: 0x00,
            B: 0x00,
        };
        let spec = BackdropSpec::resolve(true, Some(custom), false);
        assert!(!spec.translucent);
        assert_eq!(spec.fallback.A, 0xFF);
        assert!(spec.fallback.R > 0x80 && spec.fallback.R < 0xA0);
        assert!(spec.luminosity_opacity >= CUSTOM_LUMINOSITY_FLOOR);
    }
}
