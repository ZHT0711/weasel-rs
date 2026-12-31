//! 原生 Direct2D/DirectWrite 主题共享的渲染目标、画刷缓存、绘制守卫与设备丢失恢复逻辑。
//!
//! 所有 Direct2D/DirectWrite 资源都绑定在创建它们的 UI 线程上；[`Target`] 将
//! `ID2D1HwndRenderTarget` 与其绑定的 `ID2D1SolidColorBrush` 打包存放，确保设备丢失时
//! 二者一并释放，避免设备相关画刷活过失效的渲染目标。

use crate::d2d_bindings::*;

/// 连续设备丢失时的最大重试次数。
const MAX_RECOVERY_FAILURES: u8 = 3;

/// Direct2D 设备丢失后的有限重试状态。
///
/// 连续设备丢失最多允许三次重建尝试；非设备丢失错误不消耗重试额度。任意一次成功绘制
/// 都会清零失败计数并结束等待态。
#[derive(Default)]
pub struct Recovery {
    /// 当前连续设备丢失次数。
    failures: u8,
    /// 是否正在等待重试定时器触发；为真时窗口过程暂缓绘制。
    pub waiting: bool,
}

impl Recovery {
    /// 记录一次绘制失败；仅可恢复的设备丢失且额度未耗尽时返回 `true` 并进入等待态。
    pub fn failed(&mut self, device_lost: bool) -> bool {
        if !device_lost || self.failures >= MAX_RECOVERY_FAILURES {
            return false;
        }
        self.failures += 1;
        self.waiting = true;
        true
    }

    /// 记录一次成功绘制，重置失败计数与等待态。
    pub fn succeeded(&mut self) {
        self.failures = 0;
        self.waiting = false;
    }
}

/// 与 HWND 关联的 Direct2D 渲染目标及其可复用的纯色画刷。
///
/// 画刷与渲染目标同生共死；清空 `Option<Target>` 即可同时释放二者。
pub struct Target {
    /// HWND 渲染目标。
    pub target: ID2D1HwndRenderTarget,
    /// 随目标创建的纯色画刷，绘制期间通过 `SetColor` 复用。
    pub brush: ID2D1SolidColorBrush,
}

/// 首次使用或目标已丢弃时创建渲染目标与缓存画刷；已有目标保持不变。
///
/// 客户区尺寸每边至少为 1 像素；任一创建步骤失败时不会留下半成品。
pub fn ensure_target(
    factory: &ID2D1Factory,
    slot: &mut Option<Target>,
    hwnd: HWND,
    dpi: u32,
) -> windows_core::Result<()> {
    if slot.is_none() {
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc).ok()?;
            let properties = D2D1_RENDER_TARGET_PROPERTIES {
                dpiX: dpi as f32,
                dpiY: dpi as f32,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    ..Default::default()
                },
                ..Default::default()
            };
            let target = factory.CreateHwndRenderTarget(
                &properties,
                &D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: D2D_SIZE_U {
                        width: (rc.right - rc.left).max(1) as u32,
                        height: (rc.bottom - rc.top).max(1) as u32,
                    },
                    presentOptions: D2D1_PRESENT_OPTIONS_NONE,
                },
            )?;
            let brush = target.CreateSolidColorBrush(&color(0x000000), None)?;
            *slot = Some(Target { target, brush });
        }
    }
    Ok(())
}

/// 将已创建的渲染目标的 DPI 和像素尺寸同步到窗口当前客户区。
pub fn resize_target(
    target: &ID2D1HwndRenderTarget,
    hwnd: HWND,
    dpi: u32,
) -> windows_core::Result<()> {
    unsafe {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc).ok()?;
        target.SetDpi(dpi as f32, dpi as f32);
        target
            .Resize(&D2D_SIZE_U {
                width: (rc.right - rc.left).max(1) as u32,
                height: (rc.bottom - rc.top).max(1) as u32,
            })
            .ok()?;
    }
    Ok(())
}

/// Direct2D 绘制周期的 RAII 守卫；提前返回时尽力调用 `EndDraw`。
pub struct DrawGuard<'a> {
    /// 本次绘制借用的渲染目标。
    target: &'a ID2D1HwndRenderTarget,
    /// 显式 `finish` 后置位，避免析构时重复调用 `EndDraw`。
    ended: bool,
}

impl<'a> DrawGuard<'a> {
    /// 开始一次 Direct2D 绘制周期，并返回配对的 RAII 守卫。
    ///
    /// # Safety
    ///
    /// 必须在创建该渲染目标的 UI 线程上调用，且不得嵌套未结束的 `BeginDraw`。
    pub unsafe fn begin(target: &'a ID2D1HwndRenderTarget) -> Self {
        unsafe {
            target.BeginDraw();
        }
        Self {
            target,
            ended: false,
        }
    }

    /// 显式结束 Direct2D 绘制，并将设备错误返回给调用方。
    pub fn finish(mut self) -> windows_core::Result<()> {
        self.ended = true;
        unsafe { self.target.EndDraw(None, None).ok() }
    }
}

impl Drop for DrawGuard<'_> {
    fn drop(&mut self) {
        if !self.ended {
            unsafe {
                let _ = self.target.EndDraw(None, None);
            }
        }
    }
}

/// 将 `0xRRGGBB` 转为不透明的 Direct2D 浮点颜色。
pub fn color(rgb: u32) -> D2D_COLOR_F {
    D2D_COLOR_F {
        r: ((rgb >> 16) & 255) as f32 / 255.0,
        g: ((rgb >> 8) & 255) as f32 / 255.0,
        b: (rgb & 255) as f32 / 255.0,
        a: 1.0,
    }
}

/// 按 DIP 坐标构造 Direct2D 矩形。
pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// 使用 DirectWrite 工厂创建常规字重、`zh-CN` 区域、垂直居中且不换行的文本格式。
pub fn create_text_format(
    write: &IDWriteFactory,
    font: windows_strings::PCWSTR,
    size: f32,
    align: DWRITE_TEXT_ALIGNMENT,
) -> windows_core::Result<IDWriteTextFormat> {
    unsafe {
        let format = write.CreateTextFormat(
            font,
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            windows_strings::w!("zh-CN"),
        )?;
        format.SetTextAlignment(align).ok()?;
        format
            .SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)
            .ok()?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).ok()?;
        Ok(format)
    }
}

/// 使用 DirectWrite 工厂创建设备无关的文本布局。
pub fn create_text_layout(
    write: &IDWriteFactory,
    value: &str,
    format: &IDWriteTextFormat,
    max_width: f32,
    max_height: f32,
) -> windows_core::Result<IDWriteTextLayout> {
    let chars: Vec<u16> = value.encode_utf16().collect();
    unsafe { write.CreateTextLayout(&chars, format, max_width, max_height) }
}

/// 设置画刷颜色并在指定 DIP 原点绘制已预整形的文本布局。
///
/// # Safety
///
/// 必须在有效的 `BeginDraw`/`EndDraw` 区间内调用，且 `brush` 须属于 `target`。
pub unsafe fn draw_text_layout(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    layout: &IDWriteTextLayout,
    x: f32,
    y: f32,
    rgb: u32,
    options: D2D1_DRAW_TEXT_OPTIONS,
) {
    unsafe {
        brush.SetColor(&color(rgb));
        target.DrawTextLayout(windows_numerics::Vector2 { x, y }, layout, brush, options);
    }
}

/// 设置画刷颜色并在给定裁剪矩形内绘制单行 UTF-16 文本。
///
/// # Safety
///
/// 必须在有效的 `BeginDraw`/`EndDraw` 区间内调用，且 `brush` 须属于 `target`。
pub unsafe fn text(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    format: &IDWriteTextFormat,
    value: &str,
    bounds: D2D_RECT_F,
    rgb: u32,
) {
    let value: Vec<u16> = value.encode_utf16().collect();
    unsafe {
        brush.SetColor(&color(rgb));
        target.DrawText(
            &value,
            format,
            &bounds,
            brush,
            D2D1_DRAW_TEXT_OPTIONS_CLIP,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_is_bounded_and_success_resets_budget() {
        let mut recovery = Recovery::default();
        for _ in 0..3 {
            assert!(recovery.failed(true));
            assert!(recovery.waiting);
            recovery.waiting = false;
        }
        assert!(!recovery.failed(true));
        recovery.succeeded();
        assert!(recovery.failed(true));
        recovery.succeeded();
        assert!(!recovery.failed(false));
        assert!(!recovery.waiting);
    }
}
