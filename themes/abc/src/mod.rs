//! 提供经典 ABC 风格的输入预编辑框与候选窗，绘制由 Direct2D/DirectWrite 完成，
//!
//! 窗口只呈现并转发候选快照中的交互事件；输入状态仍归 TIP 所有。原生窗口回调
//! 由 [`D2dWindow`] 持有稳定的 `Rc` 分配，绘图资源在创建它们的 UI 线程上使用。
mod logic;

use crate::d2d_bindings::*;
use crate::theme_api::CandidateView;
use crate::theme_api::{EventSink, ThemeBackend, UiAction, UiMode};
use logic::{Gesture, Hit, Layout, MODE_INDICATOR_SIZE, PAD, Role, enabled, pixels};
use std::rc::Rc;
use weasel_theme_support::d2d::{self, DrawGuard, color, rect};
use weasel_theme_support::d2d_window::{D2dWindow, D2dWindowConfig, D2dWindowHandler};
use windows_strings::w;

const CLASS: windows_strings::PCWSTR = w!("Weasel.ThemeAbc.D2D");

/// 一组绑定到当前 UI 线程的 Direct2D/DirectWrite 资源。
///
/// 工厂、文本格式与静态文本布局随窗口存活；HWND 渲染目标及其缓存画刷可在设备丢失后
/// 一并丢弃，并由 [`Graphics::ensure_target`] 按需重建。
struct Graphics {
    /// 创建 HWND 渲染目标的单线程 Direct2D 工厂。
    factory: ID2D1Factory,
    /// 创建文本布局的 DirectWrite 工厂。
    write: IDWriteFactory,
    /// 预编辑及候选项文本格式。
    text: IDWriteTextFormat,
    /// 候选窗底部“数字”标签静态文本布局。
    label_digits: IDWriteTextLayout,
    /// 模式提示窗“英”静态文本布局。
    mode_ascii: IDWriteTextLayout,
    /// 模式提示窗“中”静态文本布局。
    mode_zh: IDWriteTextLayout,
    /// 与当前 HWND 关联的渲染目标及缓存画刷；设备失效时设为 `None`。
    target: Option<d2d::Target>,
}

impl Graphics {
    /// 在调用线程创建工厂、固定文本格式与静态文本布局；底层 API 失败时原样返回错误。
    fn new() -> windows_core::Result<Self> {
        unsafe {
            let factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let text =
                d2d::create_text_format(&write, w!("SimSun"), 16.0, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let label =
                d2d::create_text_format(&write, w!("SimSun"), 12.0, DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let mode_indicator =
                d2d::create_text_format(&write, w!("SimSun"), 16.0, DWRITE_TEXT_ALIGNMENT_CENTER)?;
            let mode_box = MODE_INDICATOR_SIZE - 2.0 * PAD;
            let label_digits = d2d::create_text_layout(&write, "数字", &label, 32.0, 14.0)?;
            let mode_ascii =
                d2d::create_text_layout(&write, "英", &mode_indicator, mode_box, mode_box)?;
            let mode_zh =
                d2d::create_text_layout(&write, "中", &mode_indicator, mode_box, mode_box)?;
            Ok(Self {
                factory,
                text,
                label_digits,
                mode_ascii,
                mode_zh,
                write,
                target: None,
            })
        }
    }
    /// 首次使用或目标已丢弃时创建渲染目标与缓存画刷，已有目标保持不变。
    ///
    /// 尺寸取 HWND 当前客户区且每边至少为一个像素；创建失败时不留下半成品。
    fn ensure_target(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()> {
        d2d::ensure_target(&self.factory, &mut self.target, hwnd, dpi)
    }
}

/// 预编辑输入窗缓存的 DirectWrite 文本布局及插入点横向位置（DIP）。
struct PreeditLayout {
    /// 预编辑文本布局。
    layout: IDWriteTextLayout,
    /// 通过 `HitTestTextPosition` 预计算的光标横向 DIP 偏移。
    caret_x: f32,
}

/// 某一可见窗口当前呈现的数据快照、事件接收端、命中区域及缓存文本布局。
struct Content {
    /// 用于绘制和判断控件是否仍可操作的最新快照。
    snapshot: CandidateView,
    /// 点击释放时接收 UI 操作的发送端。
    events: EventSink,
    /// 按当前窗口角色和候选数量计算的 DIP 布局。
    layout: Layout,
    /// 仅 `Role::Input` 持有的预编辑文本与光标测量缓存。
    preedit: Option<PreeditLayout>,
    /// 仅 `Role::Candidates` 持有的候选项预整形文本布局（`"{i+1}:{primary_text}"`）。
    candidates: Vec<IDWriteTextLayout>,
}
/// 窗口独占的可变 UI 状态；借用期间不得调用可能同步重入窗口过程的原生 API。
struct App {
    /// 是否启用文本抗锯齿。
    antialiasing: bool,
    /// 此窗口是否属于可交互的主题预览模式。
    preview: bool,
    /// 输入框、候选窗或模式提示窗，决定布局及交互策略。
    role: Role,
    /// 当前窗口的图形资源。
    graphics: Graphics,
    /// 无内容时为 `None`，避免隐藏窗口继续持有旧快照和事件发送端。
    content: Option<Content>,
    /// 鼠标按压与悬停状态机。
    gesture: Gesture,
}

type Window = D2dWindow<App>;

/// 主题后端持有三个 HWND 状态分配，并与原生回调共享其稳定地址。
struct Abc {
    /// 输入框以候选窗为 owner；声明顺序确保输入框先于候选窗销毁。
    input: Rc<Window>,
    /// 独立正方形模式提示窗；不依附会在提示期间隐藏的候选窗。
    mode_indicator: Rc<Window>,
    /// 候选窗及其对应的状态。
    candidates: Rc<Window>,
}

/// 创建候选窗及其 owner 输入窗和模式提示窗；任一窗口创建失败都会返回错误。
fn create(mode: UiMode, antialiasing: bool) -> Result<Box<dyn ThemeBackend>, String> {
    let candidates = create_window(mode, Role::Candidates, None, antialiasing)?;
    let input = create_window(mode, Role::Input, Some(candidates.hwnd()), antialiasing)?;
    let mode_indicator = create_window(mode, Role::ModeIndicator, None, antialiasing)?;
    Ok(Box::new(Abc {
        input,
        mode_indicator,
        candidates,
    }))
}

/// 创建一个窗口及其状态，并在返回前验证渲染目标和窗口健康状态。
///
/// `owner` 仅用于建立原生窗口所有权关系；`mode` 决定是否使用预览窗口策略。
fn create_window(
    mode: UiMode,
    role: Role,
    owner: Option<HWND>,
    antialiasing: bool,
) -> Result<Rc<Window>, String> {
    let preview = mode != UiMode::Live;
    let app = App {
        antialiasing,
        preview,
        role,
        graphics: Graphics::new().map_err(|e| e.to_string())?,
        content: None,
        gesture: Gesture::default(),
    };
    D2dWindow::create(
        D2dWindowConfig {
            class_name: CLASS,
            owner,
            preview,
            activatable_preview: preview && role == Role::Candidates,
            invalidate_on_lbuttondown: true,
            panic_message: "theme_abc native callback panicked",
        },
        app,
    )
}

impl App {
    /// 在当前布局中查找 DIP 坐标命中的控件。
    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.content.as_ref().and_then(|c| c.layout.hit(x, y))
    }

    /// 判断当前角色是否应消费并展示这份快照。
    fn is_visible(&self, snapshot: &CandidateView) -> bool {
        match self.role {
            Role::Input => crate::presentation::is_visible(snapshot) && snapshot.preedit.is_some(),
            Role::Candidates => {
                crate::presentation::is_visible(snapshot) && !snapshot.items.is_empty()
            }
            Role::ModeIndicator => {
                crate::presentation::is_mode_indicator_visible(snapshot)
                    && !crate::presentation::is_visible(snapshot)
            }
        }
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
        self.content.as_ref().and_then(|c| {
            let candidate = Layout::new(c.snapshot.items.len(), Role::Candidates);
            if self.role == Role::ModeIndicator {
                let width = pixels(c.layout.width, dpi);
                let height = pixels(c.layout.height, dpi);
                let (x, y) = if self.preview {
                    crate::presentation::preview_position(width, height)
                } else {
                    let anchor = c.snapshot.anchor.as_ref().filter(|a| a.valid)?;
                    crate::presentation::popup_position(anchor, width, height)
                };
                return Some((x, y, width, height));
            }
            let input = c.snapshot.preedit.is_some();
            let candidates = !c.snapshot.items.is_empty();
            let candidate_offset = if input && candidates {
                logic::INPUT_WIDTH + logic::GAP
            } else {
                0.0
            };
            let group_width = if candidates {
                candidate_offset + candidate.width
            } else {
                logic::INPUT_WIDTH
            };
            let group_height = if candidates {
                candidate.height
            } else {
                logic::INPUT_HEIGHT
            };
            if self.preview {
                let (x, y) = crate::presentation::preview_position(
                    pixels(group_width, dpi),
                    pixels(group_height, dpi),
                );
                return Some((
                    x + if self.role == Role::Candidates && input {
                        pixels(candidate_offset, dpi)
                    } else {
                        0
                    },
                    y,
                    pixels(c.layout.width, dpi),
                    pixels(c.layout.height, dpi),
                ));
            }
            let anchor = c.snapshot.anchor.as_ref().filter(|a| a.valid)?;
            let (x, y) = if input {
                let input_position = crate::presentation::popup_position(
                    anchor,
                    pixels(logic::INPUT_WIDTH, dpi),
                    pixels(logic::INPUT_HEIGHT, dpi),
                );
                if self.role == Role::Candidates {
                    if let Some(work) = crate::presentation::work_area(anchor) {
                        logic::candidate_position(
                            input_position,
                            pixels(logic::INPUT_WIDTH, dpi),
                            (pixels(candidate.width, dpi), pixels(candidate.height, dpi)),
                            pixels(logic::GAP, dpi),
                            &work,
                        )
                    } else {
                        (
                            input_position.0 + pixels(candidate_offset, dpi),
                            input_position.1,
                        )
                    }
                } else {
                    input_position
                }
            } else {
                crate::presentation::popup_position(
                    anchor,
                    pixels(candidate.width, dpi),
                    pixels(candidate.height, dpi),
                )
            };
            Some((
                x,
                y,
                pixels(c.layout.width, dpi),
                pixels(c.layout.height, dpi),
            ))
        })
    }

    fn paint(&mut self, hwnd: HWND, dpi: u32) -> windows_core::Result<()> {
        self.graphics.ensure_target(hwnd, dpi)?;
        let d2d::Target { target, brush } = self
            .graphics
            .target
            .as_ref()
            .ok_or_else(|| windows_core::Error::from_hresult(E_UNEXPECTED))?;
        unsafe {
            target.SetTextAntialiasMode(if self.antialiasing {
                D2D1_TEXT_ANTIALIAS_MODE_DEFAULT
            } else {
                D2D1_TEXT_ANTIALIAS_MODE_ALIASED
            });
            target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            let draw = DrawGuard::begin(target);
            target.Clear(Some(&color(0xC0C0C0)));
            if let Some(c) = &self.content {
                let width = c.layout.width;
                let height = c.layout.height;
                draw_frame(target, brush, width, height);
                if self.role == Role::Input
                    && let Some(preedit) = &c.preedit
                {
                    let area = rect(PAD, PAD, width - 6.0, height - PAD);
                    let scroll = (preedit.caret_x - (area.right - area.left - 3.0)).max(0.0);
                    target.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
                    d2d::draw_text_layout(
                        target,
                        brush,
                        &preedit.layout,
                        area.left - scroll,
                        area.top,
                        0x000000,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    brush.SetColor(&color(0x3FC0C0));
                    let scale = dpi as f32 / 96.0;
                    let caret_x = ((area.left + preedit.caret_x - scroll) * scale).round() / scale;
                    let caret_width = (2.0 * scale).round().max(1.0) / scale;
                    target.FillRectangle(
                        &rect(
                            caret_x,
                            ((area.top + 1.0) * scale).round() / scale,
                            caret_x + caret_width,
                            ((area.bottom - 1.0) * scale).round() / scale,
                        ),
                        brush,
                    );
                    target.PopAxisAlignedClip();
                }
                if self.role == Role::Candidates {
                    d2d::draw_text_layout(
                        target,
                        brush,
                        &self.graphics.label_digits,
                        (width - 32.0) / 2.0,
                        height - 18.0,
                        0x000080,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                if self.role == Role::ModeIndicator
                    && let Some(indicator) = &c.snapshot.mode_indicator
                {
                    d2d::draw_text_layout(
                        target,
                        brush,
                        if indicator.ascii_mode {
                            &self.graphics.mode_ascii
                        } else {
                            &self.graphics.mode_zh
                        },
                        PAD,
                        PAD,
                        0x800080,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
                for cell in &c.layout.cells {
                    let usable = enabled(&c.snapshot, cell.hit);
                    let pressed = self.gesture.pressed == Some(cell.hit);
                    let bounds = rect(cell.left, cell.top, cell.right, cell.bottom);
                    if pressed {
                        brush.SetColor(&color(0xA0A0A0));
                        target.FillRectangle(&bounds, brush);
                    }
                    match cell.hit {
                        Hit::Candidate(i) => {
                            d2d::draw_text_layout(
                                target,
                                brush,
                                &c.candidates[i],
                                cell.left,
                                cell.top,
                                if !usable { 0x808080 } else { 0x800080 },
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                        Hit::Previous
                        | Hit::Next
                        | Hit::PreviousDecorative
                        | Hit::NextDecorative => {
                            draw_arrow(
                                target,
                                brush,
                                cell.left,
                                cell.top,
                                matches!(cell.hit, Hit::Previous | Hit::PreviousDecorative),
                                usable,
                                pressed,
                            );
                            if matches!(cell.hit, Hit::PreviousDecorative | Hit::NextDecorative) {
                                let y = cell.top
                                    + if cell.hit == Hit::PreviousDecorative {
                                        3.0
                                    } else {
                                        10.0
                                    };
                                let offset = if pressed { 1.0 } else { 0.0 };
                                brush.SetColor(&color(if usable { 0x000000 } else { 0x808080 }));
                                target.FillRectangle(
                                    &rect(
                                        cell.left + 3.0 + offset,
                                        y + offset,
                                        cell.left + 10.0 + offset,
                                        y + 1.0 + offset,
                                    ),
                                    brush,
                                );
                            }
                        }
                    }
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
        if self.role != Role::Candidates {
            return None;
        }
        let content = self.content.as_ref()?;
        let allowed = match action {
            UiAction::NavigatePrevious => content.snapshot.can_page_previous,
            UiAction::NavigateNext => content.snapshot.can_page_next,
            _ => false,
        };
        allowed.then(|| (content.events.clone(), action))
    }
}

impl ThemeBackend for Abc {
    fn candidates_visible(&self) -> bool {
        self.candidates.is_visible() || self.input.is_visible()
    }
    /// 在普通候选界面与独立模式提示窗之间切换；任一侧失败时隐藏整组界面。
    fn render(&mut self, snapshot: &CandidateView, events: &EventSink) -> Result<(), String> {
        let show_indicator = crate::presentation::is_mode_indicator_visible(snapshot)
            && !crate::presentation::is_visible(snapshot);
        let result = if show_indicator {
            // Hide the larger windows before exposing the transient square so a
            // transition cannot briefly show both presentations.
            self.input.hide();
            self.candidates.hide();
            render_window(&self.mode_indicator, snapshot, events)
        } else {
            self.mode_indicator.hide();
            render_window(&self.candidates, snapshot, events)
                .and_then(|_| render_window(&self.input, snapshot, events))
        };
        if result.is_err() {
            self.hide();
        }
        result
    }
    /// 隐藏三个窗口，并清除各自的交互与快照状态。
    fn hide(&mut self) {
        self.input.hide();
        self.mode_indicator.hide();
        self.candidates.hide();
    }
    /// 请求三个窗口重绘并检查其健康状态。
    fn refresh_appearance(&mut self) -> Result<(), String> {
        self.input.invalidate();
        self.mode_indicator.invalidate();
        self.candidates.invalidate();
        self.check_health()
    }
    /// 按输入窗、模式提示窗、候选窗顺序返回首个已记录的致命错误。
    fn check_health(&mut self) -> Result<(), String> {
        self.input
            .health()
            .and_then(|_| self.mode_indicator.health())
            .and_then(|_| self.candidates.health())
    }
}

/// 应用新快照，并按可见性决定只更新定位还是重建并显示内容。
///
/// 预编辑游标等仅布局变化可复用当前内容，不取消按压手势，也不重建布局；
/// 内容或可见性发生变化时先取消手势。快照校验、定位和健康检查错误均向上传播。
fn render_window(
    window: &Window,
    snapshot: &CandidateView,
    events: &EventSink,
) -> Result<(), String> {
    if let Some(preedit) = &snapshot.preedit {
        preedit.validate()?;
    }
    // Layout-only snapshots must not cancel a pressed candidate, rebuild
    // text layouts, or repaint content. position() handles DPI transitions.
    let moved = {
        let mut app = window.handler_mut();
        let visible = app.is_visible(snapshot);
        if let Some(content) = app.content.as_mut()
            && visible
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
    if !window.handler().is_visible(snapshot) {
        window.hide();
        return Ok(());
    }
    let was_hidden = window.handler().content.is_none();
    {
        let mut app = window.handler_mut();
        let layout = Layout::new(snapshot.items.len(), app.role);
        let preedit = if app.role == Role::Input
            && let Some(preedit) = &snapshot.preedit
        {
            let text_layout = d2d::create_text_layout(
                &app.graphics.write,
                &preedit.text,
                &app.graphics.text,
                1_000_000.0,
                layout.height - 2.0 * PAD,
            )
            .map_err(|e| e.to_string())?;
            let mut caret_x = 0.0;
            let mut caret_y = 0.0;
            let mut metrics = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                text_layout
                    .HitTestTextPosition(
                        preedit.cursor,
                        false,
                        &mut caret_x,
                        &mut caret_y,
                        &mut metrics,
                    )
                    .ok()
                    .map_err(|e| e.to_string())?;
            }
            Some(PreeditLayout {
                layout: text_layout,
                caret_x,
            })
        } else {
            None
        };
        let candidates = if app.role == Role::Candidates {
            let mut layouts = Vec::with_capacity(snapshot.items.len());
            for (i, item) in snapshot.items.iter().enumerate() {
                let cell = &layout.cells[i];
                let label = format!("{}:{}", i + 1, item.primary_text);
                layouts.push(
                    d2d::create_text_layout(
                        &app.graphics.write,
                        &label,
                        &app.graphics.text,
                        cell.right - cell.left,
                        cell.bottom - cell.top,
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
            layouts
        } else {
            Vec::new()
        };
        app.content = Some(Content {
            snapshot: snapshot.clone(),
            events: events.clone(),
            layout,
            preedit,
            candidates,
        });
    }
    window.position().map_err(|e| e.to_string())?;
    if was_hidden {
        // A hidden HWND render target retains its last presented pixels.
        // Replace them before the window can expose the previous composition.
        if let Err(error) = window.paint() {
            window.graphics_error(error);
        }
    }
    window.show();
    window.invalidate();
    window.health()
}

/// ABC 主题工厂；默认配置来自同目录的 `config.json`。
pub struct Factory;

impl crate::theme_api::ThemeFactory for Factory {
    /// 返回注册表使用的主题标识。
    fn name(&self) -> &'static str {
        "abc"
    }
    /// 声明支持预编辑框且不要求常驻窗口。
    fn capabilities(&self) -> crate::theme_api::ThemeCapabilities {
        crate::theme_api::ThemeCapabilities {
            preedit: true,
            resident: false,
            mode_indicator: true,
        }
    }
    /// 解析编译期嵌入的默认配置；配置无效时返回带主题上下文的错误。
    fn default_settings(&self) -> Result<serde_json::Value, String> {
        serde_json::from_str(include_str!("config.json"))
            .map_err(|error| format!("invalid ABC default settings: {error}"))
    }
    /// 从配置快照读取抗锯齿选项并创建后端；缺项、类型错误或窗口初始化失败都会体现在创建结果中。
    fn create(
        &self,
        mode: UiMode,
        settings: &weasel_common::settings::ConfigSnapshot,
    ) -> crate::theme_api::ThemeCreation {
        (|| -> Result<Box<dyn ThemeBackend>, String> {
            let antialiasing = settings
                .get::<bool>(".themeSettings.abc.antialiasing")?
                .ok_or("missing ABC antialiasing setting")?;
            create(mode, antialiasing)
        })()
        .into()
    }
}

/// 绘制三层经典凸起边框；边线颜色顺序构成外、中、内三道明暗反差。
unsafe fn draw_frame(target: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush, w: f32, h: f32) {
    unsafe {
        for (inset, light, dark) in [
            (0.0, 0xC0C0C0, 0x000000),
            (1.0, 0xFFFFFF, 0x808080),
            (3.0, 0x808080, 0xFFFFFF),
        ] {
            for (edge, rgb) in [
                (rect(inset, inset, w - inset - 1.0, inset + 1.0), light),
                (rect(inset, inset, inset + 1.0, h - inset - 1.0), light),
                (rect(inset, h - inset - 1.0, w - inset, h - inset), dark),
                (rect(w - inset - 1.0, inset, w - inset, h - inset), dark),
            ] {
                brush.SetColor(&color(rgb));
                target.FillRectangle(&edge, brush);
            }
        }
    }
}
/// 绘制带按下态和禁用态反馈的分页箭头按钮。
///
/// `up` 控制箭头方向，`enabled` 只影响箭头颜色，`pressed` 同时改变按钮边框和图形偏移。
unsafe fn draw_arrow(
    target: &ID2D1HwndRenderTarget,
    brush: &ID2D1SolidColorBrush,
    x: f32,
    y: f32,
    up: bool,
    enabled: bool,
    pressed: bool,
) {
    unsafe {
        // Separate button identities preserve cancellation when moving between
        // the two controls which happen to invoke the same page action.
        for (edge, rgb) in [
            (
                rect(x, y, x + 13.0, y + 1.0),
                if pressed { 0x404040 } else { 0xFFFFFF },
            ),
            (
                rect(x, y, x + 1.0, y + 13.0),
                if pressed { 0x404040 } else { 0xFFFFFF },
            ),
            (
                rect(x, y + 13.0, x + 14.0, y + 14.0),
                if pressed { 0xFFFFFF } else { 0x404040 },
            ),
            (
                rect(x + 13.0, y, x + 14.0, y + 14.0),
                if pressed { 0xFFFFFF } else { 0x404040 },
            ),
        ] {
            brush.SetColor(&color(rgb));
            target.FillRectangle(&edge, brush);
        }
        brush.SetColor(&color(if enabled { 0x000000 } else { 0x808080 }));
        let offset = if pressed { 1.0 } else { 0.0 };
        for row in 0..4 {
            let span = if up { row } else { 3 - row } as f32;
            target.FillRectangle(
                &rect(
                    x + 6.0 - span + offset,
                    y + 5.0 + row as f32 + offset,
                    x + 7.0 + span + offset,
                    y + 6.0 + row as f32 + offset,
                ),
                brush,
            );
        }
    }
}
