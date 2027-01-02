//! Windows 10 候选栏主题后端，使用 Direct2D/DirectWrite 绘制独立弹出窗口。
//!
//! HWND、图形资源和输入状态均由本模块内部管理；窗口消息回调由共享的 [`D2dWindow`]
//! 宿主管理稳定分配，所有原生窗口和图形操作都应在创建它们的 UI 线程执行。
mod logic;

use crate::d2d_bindings::*;
use crate::theme_api::CandidateView;
use crate::theme_api::{EventSink, ThemeBackend, UiAction, UiMode};
use logic::{
    Gesture, HEIGHT, Hit, INDICATOR_SIZE, Layout, NUMBER, Palette, SCALE, enabled, pixels,
};
use std::rc::Rc;
use weasel_theme_support::d2d::{self, DrawGuard, color, rect};
use weasel_theme_support::d2d_window::{D2dWindow, D2dWindowConfig, D2dWindowHandler};
use windows_strings::w;

const CLASS: windows_strings::PCWSTR = w!("Weasel.ThemeTen.D2D");

/// 持有 Direct2D 工厂、DirectWrite 格式、静态文本布局及按需创建的 HWND 绘制目标。
///
/// 工厂和绘制目标随窗口在 UI 线程使用；目标失效后连同其缓存画刷一并清空并在后续绘制时重建。
struct Graphics {
    /// 创建 HWND 绘制目标的单线程 Direct2D 工厂。
    factory: ID2D1Factory,
    /// 供文本测量和布局使用的共享 DirectWrite 工厂。
    write: IDWriteFactory,
    /// 候选序号格式。
    number: IDWriteTextFormat,
    /// 候选主文本格式。
    text: IDWriteTextFormat,
    /// 候选次要文本格式。
    comment: IDWriteTextFormat,
    /// 静态“英”模式提示文本布局。
    mode_ascii: IDWriteTextLayout,
    /// 静态“中”模式提示文本布局。
    mode_zh: IDWriteTextLayout,
    /// 静态上一页图标文本布局。
    icon_previous: IDWriteTextLayout,
    /// 静态下一页图标文本布局。
    icon_next: IDWriteTextLayout,
    /// 静态表情图标文本布局。
    icon_emoji: IDWriteTextLayout,
    /// 与此 HWND 关联、可在设备丢失后连同画刷一并丢弃并重建的绘制目标。
    target: Option<d2d::Target>,
}

impl Graphics {
    /// 创建共享的 DirectWrite 工厂、字体格式与静态文本布局。
    ///
    /// 字体格式或静态布局创建失败会向上传播，使主题工厂能在窗口显示前回退。
    fn new() -> windows_core::Result<Self> {
        unsafe {
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let number = d2d::create_text_format(
                &write,
                w!("Segoe UI"),
                27.0 * SCALE,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?;
            let text = d2d::create_text_format(
                &write,
                w!("Microsoft YaHei UI"),
                27.0 * SCALE,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let comment = d2d::create_text_format(
                &write,
                w!("Microsoft YaHei UI"),
                20.0 * SCALE,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let mode = d2d::create_text_format(
                &write,
                w!("Microsoft YaHei UI"),
                25.0 * SCALE,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let icon = d2d::create_text_format(
                &write,
                w!("Segoe MDL2 Assets"),
                20.0 * SCALE,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let mode_ascii =
                d2d::create_text_layout(&write, "英", &mode, INDICATOR_SIZE, INDICATOR_SIZE)?;
            let mode_zh =
                d2d::create_text_layout(&write, "中", &mode, INDICATOR_SIZE, INDICATOR_SIZE)?;
            let icon_previous =
                d2d::create_text_layout(&write, "\u{E76B}", &icon, 49.0 * SCALE, HEIGHT)?;
            let icon_next =
                d2d::create_text_layout(&write, "\u{E76C}", &icon, 49.0 * SCALE, HEIGHT)?;
            let icon_emoji =
                d2d::create_text_layout(&write, "\u{E76E}", &icon, 74.0 * SCALE, HEIGHT)?;
            Ok(Self {
                factory,
                number,
                text,
                comment,
                mode_ascii,
                mode_zh,
                icon_previous,
                icon_next,
                icon_emoji,
                write,
                target: None,
            })
        }
    }
    /// 为文本构造设备无关的 DirectWrite 布局并测量其 DIP 宽度（包含尾随空白）。
    fn measure_layout(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
    ) -> windows_core::Result<(IDWriteTextLayout, f32)> {
        let layout = d2d::create_text_layout(&self.write, text, format, 1_000_000.0, HEIGHT)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe {
            layout.GetMetrics(&mut metrics).ok()?;
        }
        Ok((layout, metrics.widthIncludingTrailingWhitespace))
    }
    /// 为窗口惰性创建绘制目标与缓存画刷；已有目标由窗口的 resize/DPI 消息调整。
    ///
    /// 创建失败由调用方转换为主题错误或进入设备丢失恢复流程。
    fn ensure_target(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()> {
        d2d::ensure_target(&self.factory, &mut self.target, hwnd, dpi)
    }
}

/// 单个候选项预整形后的 DirectWrite 文本布局集合。
struct CandidateLayouts {
    /// 候选序号布局（`"1"`..`"N"`）。
    number: IDWriteTextLayout,
    /// 主文本布局。
    primary: IDWriteTextLayout,
    /// 次要注释文本布局（无注释时为 `None`）。
    secondary: Option<IDWriteTextLayout>,
}

/// 一次呈现所需的不可变快照、事件发送端、预计算布局及缓存文本布局。
///
/// `primary_widths` 与 `candidates` 按候选项索引对应，用于在绘制时复用预整形文本。
struct Content {
    /// 当前呈现的数据快照；索引与 `layout` 中的候选区域一致。
    snapshot: CandidateView,
    /// 点击操作发往渲染器的事件通道。
    events: EventSink,
    /// 根据文本测量宽度构造的命中与绘制几何。
    layout: Layout,
    primary_widths: Vec<f32>,
    candidates: Vec<CandidateLayouts>,
}
/// 窗口 UI 状态；由 [`D2dWindow`] 的动态借用保护，避免回调重入时别名可变访问。
struct App {
    /// 为真时采用居中定位的预览窗口行为。
    preview: bool,
    /// 本窗口的 Direct2D/DirectWrite 资源。
    graphics: Graphics,
    /// 当前内容；为 `None` 时窗口没有可呈现的候选栏。
    content: Option<Content>,
    /// 当前鼠标按下与悬停状态。
    gesture: Gesture,
    /// 绘制时使用的当前外观色板。
    palette: Palette,
}

type Window = D2dWindow<App>;

/// 实现主题接口的轻量句柄；窗口回调通过共享的稳定分配访问状态。
struct Ten {
    /// 保持 HWND 保存的指针稳定，并允许后端移动时不移动窗口状态。
    window: Rc<Window>,
}

/// 初始化图形资源和窗口，并返回候选栏后端。
///
/// `Live` 模式创建不激活且不显示任务栏按钮的工具窗口，其他模式创建可关闭的预览窗。
/// 窗口类、HWND 或初始绘制目标创建失败时返回错误；调用方可在首次显示前回退。
fn create(mode: UiMode) -> Result<Box<dyn ThemeBackend>, String> {
    let preview = mode != UiMode::Live;
    let app = App {
        preview,
        graphics: Graphics::new().map_err(|e| e.to_string())?,
        content: None,
        gesture: Gesture::default(),
        palette: Palette::new(crate::appearance::is_dark()),
    };
    let window = D2dWindow::create(
        D2dWindowConfig {
            class_name: CLASS,
            owner: None,
            preview,
            activatable_preview: preview,
            invalidate_on_lbuttondown: false,
            panic_message: "theme_ten native callback panicked",
        },
        app,
    )?;
    Ok(Box::new(Ten { window }))
}

impl App {
    /// 在当前布局中查找 DIP 坐标命中的控件。
    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.content.as_ref().and_then(|c| c.layout.hit(x, y))
    }
}

impl D2dWindowHandler for App {
    fn ensure_target(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()> {
        self.graphics.ensure_target(hwnd, dpi)
    }

    fn target(&self) -> Option<&d2d::Target> {
        self.graphics.target.as_ref()
    }

    fn drop_target(&mut self) {
        self.graphics.target = None;
    }

    fn compute_bounds(&self, dpi: u32) -> Option<(i32, i32, i32, i32)> {
        if self.preview {
            // The preview has no caret; center the strip on the primary
            // monitor instead of anchoring to a rect.
            self.content.as_ref().map(|c| {
                let width = pixels(c.layout.width, dpi);
                let height = pixels(c.layout.height, dpi);
                let (x, y) = crate::presentation::preview_position(width, height);
                (x, y, width, height)
            })
        } else {
            self.content.as_ref().and_then(|c| {
                c.snapshot
                    .anchor
                    .as_ref()
                    .filter(|a| a.valid)
                    .map(|anchor| {
                        let width = pixels(c.layout.width, dpi);
                        let height = pixels(c.layout.height, dpi);
                        let (x, y) = crate::presentation::popup_position(anchor, width, height);
                        (x, y, width, height)
                    })
            })
        }
    }

    fn paint(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()> {
        self.graphics.ensure_target(hwnd, dpi)?;
        let d2d::Target { target, brush } = self
            .graphics
            .target
            .as_ref()
            .ok_or_else(|| windows_core::Error::from_hresult(E_UNEXPECTED))?;
        let p = self.palette;
        unsafe {
            let draw = DrawGuard::begin(target);
            target.Clear(Some(&color(p.background)));
            if let Some(c) = &self.content {
                if let Some(indicator) = &c.snapshot.mode_indicator {
                    d2d::draw_text_layout(
                        target,
                        brush,
                        if indicator.ascii_mode {
                            &self.graphics.mode_ascii
                        } else {
                            &self.graphics.mode_zh
                        },
                        0.0,
                        0.0,
                        p.text,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                for cell in &c.layout.cells {
                    let selected = matches!(cell.hit, Hit::Candidate(i) if i == c.snapshot.selected_index as usize);
                    let usable = enabled(&c.snapshot, cell.hit);
                    let bounds = rect(cell.left, 0.0, cell.right, c.layout.height);
                    if selected || (usable && self.gesture.hovered == Some(cell.hit)) {
                        brush.SetColor(&color(if selected { p.active } else { p.hover }));
                        target.FillRectangle(&bounds, brush);
                    }
                    match cell.hit {
                        Hit::Candidate(i) => {
                            let layouts = &c.candidates[i];
                            d2d::draw_text_layout(
                                target,
                                brush,
                                &layouts.number,
                                cell.left,
                                0.0,
                                if !usable {
                                    p.disabled
                                } else if selected {
                                    p.active_number
                                } else {
                                    p.secondary
                                },
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                            d2d::draw_text_layout(
                                target,
                                brush,
                                &layouts.primary,
                                cell.left + NUMBER,
                                0.0,
                                if usable { p.text } else { p.disabled },
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                            if let Some(secondary) = &layouts.secondary {
                                d2d::draw_text_layout(
                                    target,
                                    brush,
                                    secondary,
                                    cell.left + NUMBER + c.primary_widths[i] + 8.0 * SCALE,
                                    0.0,
                                    if usable { p.secondary } else { p.disabled },
                                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                );
                            }
                        }
                        hit => {
                            let icon = match hit {
                                Hit::Previous => &self.graphics.icon_previous,
                                Hit::Next => &self.graphics.icon_next,
                                _ => &self.graphics.icon_emoji,
                            };
                            d2d::draw_text_layout(
                                target,
                                brush,
                                icon,
                                cell.left,
                                -2.0 * SCALE,
                                if usable { p.text } else { p.disabled },
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }
                brush.SetColor(&color(p.border));
                for cell in &c.layout.cells {
                    if matches!(cell.hit, Hit::Previous | Hit::Emoji) {
                        target.FillRectangle(
                            &rect(cell.left, 0.0, cell.left + SCALE, c.layout.height),
                            brush,
                        );
                    }
                }
                for edge in [
                    rect(0.0, 0.0, c.layout.width, SCALE),
                    rect(
                        0.0,
                        c.layout.height - SCALE,
                        c.layout.width,
                        c.layout.height,
                    ),
                    rect(0.0, 0.0, SCALE, c.layout.height),
                    rect(c.layout.width - SCALE, 0.0, c.layout.width, c.layout.height),
                ] {
                    target.FillRectangle(&edge, brush);
                }
            }
            draw.finish()?;
        }
        Ok(())
    }

    fn cancel_gesture(&mut self) {
        self.gesture.cancel();
    }

    fn clear_content(&mut self) {
        self.content = None;
    }

    fn press(&mut self, x: f32, y: f32) -> bool {
        let hit = self.hit(x, y);
        if let Some(c) = &self.content {
            self.gesture.press(hit, &c.snapshot);
        }
        self.gesture.pressed.is_some()
    }

    fn release(&mut self, x: f32, y: f32) -> Option<(EventSink, UiAction)> {
        let hit = self.hit(x, y);
        let Self {
            content, gesture, ..
        } = self;
        content.as_ref().and_then(|c| {
            gesture
                .release(hit, &c.snapshot)
                .map(|e| (c.events.clone(), e))
        })
    }

    fn motion(&mut self, x: f32, y: f32) -> bool {
        let hit = self.hit(x, y);
        self.gesture.motion(hit)
    }

    fn wheel(&mut self, action: UiAction) -> Option<(EventSink, UiAction)> {
        let content = self.content.as_ref()?;
        if content.snapshot.mode_indicator.is_some() {
            return None;
        }
        let allowed = match action {
            UiAction::NavigatePrevious => content.snapshot.can_page_previous,
            UiAction::NavigateNext => content.snapshot.can_page_next,
            _ => false,
        };
        allowed.then(|| (content.events.clone(), action))
    }
}

impl ThemeBackend for Ten {
    fn candidates_visible(&self) -> bool {
        self.window.is_visible()
    }
    /// 更新候选栏；相同内容的锚点/布局更新只重新定位窗口。
    fn render(&mut self, snapshot: &CandidateView, events: &EventSink) -> Result<(), String> {
        render_window(&self.window, snapshot, events)
    }
    /// 隐藏窗口并清除内容、输入捕获和待重试状态。
    fn hide(&mut self) {
        self.window.hide();
    }
    /// 重新读取系统明暗外观并请求重绘。
    fn refresh_appearance(&mut self) -> Result<(), String> {
        self.window.handler_mut().palette = Palette::new(crate::appearance::is_dark());
        self.window.invalidate();
        self.window.health()
    }
    /// 返回已记录的首个窗口或图形故障。
    fn check_health(&mut self) -> Result<(), String> {
        self.window.health()
    }
}

/// 应用候选快照并显示窗口。
///
/// 可见且内容未变时仅更新快照/事件发送端并重新定位，保留当前手势和已测量布局；
/// 内容变化时取消手势、重测文本并重建布局。隐藏或锚点无效的快照会隐藏窗口。
/// 原生定位错误直接返回；首次显示前的绘制错误进入图形恢复流程。
fn render_window(
    window: &Window,
    snapshot: &CandidateView,
    events: &EventSink,
) -> Result<(), String> {
    // Layout-only snapshots must not cancel a pressed candidate, rebuild
    // text layouts, or repaint content. position() handles DPI transitions.
    let moved = {
        let mut app = window.handler_mut();
        if let Some(content) = app.content.as_mut()
            && (crate::presentation::is_visible(snapshot)
                || crate::presentation::is_mode_indicator_visible(snapshot))
            && crate::theme_api::same_content(&content.snapshot, snapshot)
        {
            content.snapshot = snapshot.clone();
            content.events = events.clone();
            true
        } else {
            false
        }
    };
    if moved {
        window.position().map_err(|e| e.to_string())?;
        return window.health();
    }
    window.cancel();
    window.health()?;
    if !(crate::presentation::is_visible(snapshot)
        || crate::presentation::is_mode_indicator_visible(snapshot))
    {
        window.hide();
        return Ok(());
    }
    let reused = {
        let mut app = window.handler_mut();
        if let Some(content) = app.content.as_mut()
            && logic::same_layout_content(&content.snapshot, snapshot)
        {
            content.snapshot = snapshot.clone();
            content.events = events.clone();
            true
        } else {
            false
        }
    };
    if reused {
        window.position().map_err(|e| e.to_string())?;
        window.invalidate();
        return window.health();
    }
    let was_hidden = window.handler().content.is_none();
    {
        let mut app = window.handler_mut();
        let (layout, primary_widths, candidates) = if snapshot.mode_indicator.is_some() {
            (Layout::mode_indicator(), Vec::new(), Vec::new())
        } else {
            let mut primary_widths = Vec::with_capacity(snapshot.items.len());
            let mut widths = Vec::with_capacity(snapshot.items.len());
            let mut candidates = Vec::with_capacity(snapshot.items.len());
            for (index, item) in snapshot.items.iter().enumerate() {
                let number = d2d::create_text_layout(
                    &app.graphics.write,
                    &(index + 1).to_string(),
                    &app.graphics.number,
                    NUMBER - 8.0 * SCALE,
                    HEIGHT,
                )
                .map_err(|e| e.to_string())?;
                let (primary_layout, primary) = app
                    .graphics
                    .measure_layout(&item.primary_text, &app.graphics.text)
                    .map_err(|e| e.to_string())?;
                let (secondary_layout, secondary) = if item.secondary_text.is_empty() {
                    (None, 0.0)
                } else {
                    let (layout, width) = app
                        .graphics
                        .measure_layout(&item.secondary_text, &app.graphics.comment)
                        .map_err(|e| e.to_string())?;
                    (Some(layout), 8.0 * SCALE + width)
                };
                primary_widths.push(primary);
                widths.push(primary + secondary);
                candidates.push(CandidateLayouts {
                    number,
                    primary: primary_layout,
                    secondary: secondary_layout,
                });
            }
            let layout = Layout::new(widths);
            for (index, cand) in candidates.iter().enumerate() {
                let cell = &layout.cells[index];
                let primary_box = ((cell.right - logic::PAD) - (cell.left + NUMBER)).max(0.0);
                unsafe {
                    cand.primary
                        .SetMaxWidth(primary_box)
                        .ok()
                        .map_err(|e| e.to_string())?;
                    if let Some(secondary) = &cand.secondary {
                        let secondary_left =
                            cell.left + NUMBER + primary_widths[index] + 8.0 * SCALE;
                        let secondary_box = ((cell.right - logic::PAD) - secondary_left).max(0.0);
                        secondary
                            .SetMaxWidth(secondary_box)
                            .ok()
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            (layout, primary_widths, candidates)
        };
        app.content = Some(Content {
            snapshot: snapshot.clone(),
            events: events.clone(),
            layout,
            primary_widths,
            candidates,
        });
    }
    window.position().map_err(|e| e.to_string())?;
    if was_hidden {
        // The HWND render target retains its previous frame while hidden.
        // Present this composition before making the window visible.
        if let Err(error) = window.paint() {
            window.graphics_error(error);
            // Keep the existing recovery path; device loss may require a
            // fresh target and the timer-driven repaint below.
        }
    }
    window.show();
    window.invalidate();
    window.health()
}

/// ten 候选栏主题的工厂入口。
pub struct Factory;

impl crate::theme_api::ThemeFactory for Factory {
    /// 返回用于主题选择和诊断的稳定名称。
    fn name(&self) -> &'static str {
        "ten"
    }
    /// 声明此主题只提供候选栏界面。
    fn capabilities(&self) -> crate::theme_api::ThemeCapabilities {
        crate::theme_api::ThemeCapabilities {
            mode_indicator: true,
            ..crate::theme_api::ThemeCapabilities::CANDIDATES_ONLY
        }
    }
    /// 校验 ten 专属配置并创建对应模式的窗口后端。
    ///
    /// 当前接受任意 JSON 对象作为主题配置；窗口或配置校验失败会转换为创建错误。
    fn create(
        &self,
        mode: UiMode,
        settings: &weasel_common::settings::ConfigSnapshot,
    ) -> crate::theme_api::ThemeCreation {
        (|| -> Result<Box<dyn ThemeBackend>, String> {
            // Theme-local validation; style fields will be defined by this theme.
            let _: serde_json::Map<String, serde_json::Value> = settings.theme_settings("ten")?;
            create(mode)
        })()
        .into()
    }
}
