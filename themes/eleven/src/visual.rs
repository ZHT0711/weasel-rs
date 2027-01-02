//! eleven 主题的候选项、快捷操作视觉树及 Windows 11 Fluent 配色资源。
//!
//! 所有 XAML 对象在所属 UI STA 使用；画刷、字体和系统调色板按主题实例缓存，
//! 外观刷新时统一失效。事件撤销句柄由渲染调用方持有，以便销毁或替换视觉树。

use crate::theme_api::{CandidateView, EventSink, UiAction};
use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use weasel_theme_support::wheel::WheelAccumulator;
use windows_core::HSTRING;
use windows_version::OsVersion;

use crate::bindings::{
    Border, Color, CornerRadius, ElementTheme, FontFamily, Grid, HorizontalAlignment, Orientation,
    SolidColorBrush, StackPanel, TextAlignment, TextBlock, Thickness, UIColorType, UISettings,
    VerticalAlignment, Visibility,
};

const PANEL_CORNER_RADIUS: f64 = 8.0;
const PANEL_BORDER_THICKNESS: f64 = 1.0;
const PANEL_MIN_WIDTH: f64 = 120.0;
const ITEM_CORNER_RADIUS: f64 = 4.0;
const ITEM_MIN_WIDTH: f64 = 36.0;
const ITEM_MIN_HEIGHT: f64 = 28.0;
const ITEM_MARGIN: f64 = 1.0;
const ITEM_PADDING_Y: f64 = 3.0;
const ITEM_CONTENT_LEFT: f64 = 10.0;
const ITEM_CONTENT_RIGHT: f64 = 9.0;
const ROWS_SPACING: f64 = 2.0;

const INDICATOR_WIDTH: f64 = 3.0;
const INDICATOR_CORNER_RADIUS: f64 = 1.5;
const INDICATOR_MARGIN_LEFT: f64 = 2.0;
const INDICATOR_HEIGHT_RATIO: f64 = 1.15;
const INDICATOR_MIN_HEIGHT: f64 = 15.0;
const INDICATOR_MAX_HEIGHT: f64 = 24.0;
const INDICATOR_PRESSED_RATIO: f64 = 0.625;
const INDICATOR_PRESSED_MIN_HEIGHT: f64 = 9.0;

const SECONDARY_FONT_RATIO: f64 = 0.86;
const SECONDARY_MIN_FONT_SIZE: f64 = 11.0;
const ORDINAL_GAP: f64 = 5.0;
const COMMENT_GAP: f64 = 6.0;

const MODE_INDICATOR_SCALE: f64 = 1.8;
const MODE_INDICATOR_PADDING: f64 = 12.0;
const MODE_ACCENT_WIDTH_RATIO: f64 = 1.15;
const MODE_ACCENT_MIN_WIDTH: f64 = 16.0;
const MODE_ACCENT_HEIGHT: f64 = 3.0;
const MODE_ACCENT_CORNER_RADIUS: f64 = 1.5;
const MODE_ACCENT_MARGIN_TOP: f64 = 2.0;

const ACTION_SPACING: f64 = 2.0;
const PAGE_BUTTON_WIDTH: f64 = 26.0;
const ACTION_BUTTON_HEIGHT: f64 = 28.0;
const PAGE_ICON_SIZE: f64 = 9.0;
const EMOJI_BUTTON_WIDTH: f64 = 28.0;
const EMOJI_ICON_SIZE: f64 = 14.5;
const DIVIDER_WIDTH: f64 = 1.0;
const DIVIDER_HEIGHT: f64 = 16.0;
const DIVIDER_MARGIN_X: f64 = 2.0;

const DARK_SECONDARY_TEXT_ALPHA: u8 = 0xC5;
const LIGHT_SECONDARY_TEXT_ALPHA: u8 = 0x9E;
const DISABLED_TEXT_ALPHA: u8 = 0x5C;
const PRESSED_TEXT_ALPHA: u8 = 0x78;
const LIGHT_PRIMARY_TEXT_ALPHA: u8 = 0xE4;

const GLYPH_PAGE_PREVIOUS: &str = "\u{EDD9}";
const GLYPH_PAGE_NEXT: &str = "\u{EDDA}";

const DARK_LUMINANCE_THRESHOLD: u32 = 128_000;
const FALLBACK_ACCENT: Color = Color {
    A: 0xFF,
    R: 0x00,
    G: 0x78,
    B: 0xD4,
};
const TRANSPARENT: Color = Color {
    A: 0,
    R: 0,
    G: 0,
    B: 0,
};

/// 根据系统版本选择包含所需字形的图标字体，兼顾旧版 Windows 10。
fn icon_font_for_version(version: OsVersion) -> &'static str {
    const WINDOWS_10: OsVersion = OsVersion::new(10, 0, 0, 0);
    const WINDOWS_11: OsVersion = OsVersion::new(10, 0, 0, 22_000);
    if version >= WINDOWS_10 && version < WINDOWS_11 {
        "Segoe MDL2 Assets"
    } else {
        "Segoe Fluent Icons"
    }
}

/// 获取当前进程选定的图标字体；进程内只检测并缓存一次。
fn icon_font() -> &'static str {
    static FONT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    FONT.get_or_init(|| icon_font_for_version(OsVersion::current()))
}

/// 返回与对应系统图标字体匹配的表情面板入口字形。
fn emoji_glyph_for_version(version: OsVersion) -> &'static str {
    if icon_font_for_version(version) == "Segoe MDL2 Assets" {
        "\u{E76E}" // Emoji2：兼容旧版 Windows 10 MDL2 字体。
    } else {
        "\u{F6B8}" // ExpressiveInputEntry：Windows 11 Fluent 表情入口图标。
    }
}

/// 获取当前进程选定的表情面板入口字形；进程内只检测并缓存一次。
fn emoji_glyph() -> &'static str {
    static GLYPH: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
    GLYPH.get_or_init(|| emoji_glyph_for_version(OsVersion::current()))
}

const QUICK_ACTION_PREVIOUS: usize = 0;
const QUICK_ACTION_NEXT: usize = 1;
const QUICK_ACTION_EMOJI: usize = 2;
const QUICK_ACTION_COUNT: usize = 3;

/// 判断从 `previous` 切换到 `next` 时是否需要重新测量根视觉树尺寸。
///
/// 仅选择索引、项启用状态或翻页按钮启用状态变化时，控件几何尺寸不变，可复用
/// 已测量的 DIP 尺寸；外观失效、模式切换、条目数或文本变化则必须重新测量。
pub(crate) fn needs_remeasure(
    previous: Option<&CandidateView>,
    next: &CandidateView,
    appearance_dirty: bool,
) -> bool {
    if appearance_dirty {
        return true;
    }
    let Some(old) = previous else {
        return true;
    };
    if old.mode_indicator != next.mode_indicator {
        return true;
    }
    if next.mode_indicator.is_some() {
        return false;
    }
    if old.items.len() != next.items.len() {
        return true;
    }
    old.items
        .iter()
        .zip(&next.items)
        .any(|(a, b)| a.primary_text != b.primary_text || a.secondary_text != b.secondary_text)
}

/// 控件当前的指针视觉态，用于在快照更新后重置残留的悬停/按压样式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PointerVisualState {
    #[default]
    Rest,
    Hover,
    Pressed,
}

/// 单个快捷操作按钮在 STA 回调中的共享交互状态。
#[derive(Clone, Copy, Debug, Default)]
struct ActionSlotState {
    enabled: bool,
    pointer: PointerVisualState,
}

/// 单个候选行在 STA 回调中的共享交互状态。
#[derive(Clone, Copy, Debug, Default)]
struct RowSlotState {
    visible: bool,
    enabled: bool,
    selected: bool,
    pointer: PointerVisualState,
}

/// 当前帧交互回调使用的画刷与指示条高度集合。
struct InteractionBrushes {
    foreground: SolidColorBrush,
    secondary_foreground: SolidColorBrush,
    disabled_foreground: SolidColorBrush,
    pressed_foreground: SolidColorBrush,
    accent: SolidColorBrush,
    selection_background: SolidColorBrush,
    hover_background: SolidColorBrush,
    selected_hover_background: SolidColorBrush,
    pressed_background: SolidColorBrush,
    transparent: SolidColorBrush,
    indicator_rest_height: f64,
    indicator_pressed_height: f64,
}

/// 由持久化 XAML 事件回调与 `CandidateTheme::render` 在同一 UI STA 共享的交互状态。
#[derive(Default)]
struct InteractionState {
    /// 当前活跃帧的事件接收端；隐藏时清空，防止旧回调触发过时动作。
    events: Option<EventSink>,
    /// 当前调色板对应的画刷集合；外观刷新后重建。
    brushes: Option<InteractionBrushes>,
    /// 三个快捷操作按钮的启用态与指针态。
    quick_actions: [ActionSlotState; QUICK_ACTION_COUNT],
    /// 候选行池中每个槽位的可见性、启用态、选中态与指针态。
    rows: Vec<RowSlotState>,
    /// 滚轮增量累加器，用于在隐藏前折叠高精度滚轮事件。
    wheel: WheelAccumulator,
}

/// 单个持久化快捷操作按钮的 XAML 句柄及其缓存状态。
struct QuickActionVisual {
    item: Border,
    text: TextBlock,
    enabled: bool,
}

/// 持久化快捷操作区：上一页、下一页、分隔线和表情按钮。
struct QuickActionsVisual {
    buttons: [QuickActionVisual; QUICK_ACTION_COUNT],
    divider: Border,
}

/// 候选行池中单个槽位的缓存纯数据快照，用于差分跳过未变化的 XAML 属性写入。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RowSlotCache {
    visible: bool,
    primary_text: String,
    secondary_text: String,
    comment_visible: bool,
    enabled: bool,
    selected: bool,
}

/// 单行差分结果，描述需要同步到 XAML 控件的最小属性集合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RowDiff {
    visibility_changed: bool,
    primary_changed: bool,
    secondary_changed: bool,
    comment_visibility_changed: bool,
    style_changed: bool,
}

/// 纯逻辑槽位池跟踪器，供 `CandidateTheme` 与单元测试共用。
#[derive(Debug, Default)]
struct RowPoolTracker {
    slots: Vec<RowSlotCache>,
    allocations: usize,
}

impl RowPoolTracker {
    /// 确保池容量至少覆盖 `needed`，返回新增分配的槽位数。
    fn ensure_capacity(&mut self, needed: usize) -> usize {
        if needed <= self.slots.len() {
            return 0;
        }
        let added = needed - self.slots.len();
        self.slots.resize_with(needed, RowSlotCache::default);
        self.allocations += added;
        added
    }

    /// 计算第 `index` 个活跃槽位的差分并更新缓存。
    fn diff_active(
        &mut self,
        index: usize,
        primary_text: &str,
        secondary_text: &str,
        enabled: bool,
        selected: bool,
        force_style: bool,
    ) -> RowDiff {
        let slot = &mut self.slots[index];
        let visibility_changed = !slot.visible;
        let primary_changed = slot.primary_text != primary_text;
        let has_comment = !secondary_text.is_empty();
        let secondary_changed = has_comment && slot.secondary_text != secondary_text;
        let comment_visibility_changed = slot.comment_visible != has_comment;
        let style_changed = force_style
            || visibility_changed
            || slot.enabled != enabled
            || slot.selected != selected;

        slot.visible = true;
        if primary_changed {
            slot.primary_text.clear();
            slot.primary_text.push_str(primary_text);
        }
        if secondary_changed {
            slot.secondary_text.clear();
            slot.secondary_text.push_str(secondary_text);
        } else if !has_comment && !slot.secondary_text.is_empty() {
            slot.secondary_text.clear();
        }
        slot.comment_visible = has_comment;
        slot.enabled = enabled;
        slot.selected = selected;

        RowDiff {
            visibility_changed,
            primary_changed,
            secondary_changed,
            comment_visibility_changed,
            style_changed,
        }
    }

    /// 将索引 `active_count..` 中当前可见的尾部槽位标记为折叠，返回需要折叠的索引。
    fn collapse_trailing(&mut self, active_count: usize) -> Vec<usize> {
        let mut collapsed = Vec::new();
        for (index, slot) in self.slots.iter_mut().enumerate().skip(active_count) {
            if slot.visible {
                slot.visible = false;
                slot.selected = false;
                collapsed.push(index);
            }
        }
        collapsed
    }
}

/// 候选行池中单个槽位持有的 XAML 控件句柄。
struct CandidateRowVisual {
    row: Border,
    _container: Grid,
    indicator: Border,
    _line: StackPanel,
    ordinal: TextBlock,
    text: TextBlock,
    comment: TextBlock,
}

/// eleven 候选窗的视觉配置、控件池与 UI 资源缓存。
///
/// 内部 `RefCell`/`Cell` 缓存允许渲染辅助方法通过共享引用复用 COM 对象；因此
/// 实例只应在创建它的 UI STA 上串行访问。`refresh` 会使外观相关缓存失效，
/// 但保留控件池和持久化事件撤销句柄，等待下次渲染按新外观原地刷新。
pub struct CandidateTheme {
    /// 当前主题的字体、颜色配置及共享告警缓冲区。
    config: super::config::ThemeConfig,
    /// 按 RGBA 键缓存的纯色画刷，避免重复创建 WinRT 画刷对象。
    brushes: RefCell<Vec<([u8; 4], SolidColorBrush)>>,
    /// 当前系统/配置合成的调色板；外观刷新后清空。
    palette: Cell<Option<Palette>>,
    /// 已创建的候选字体族对象；外观刷新后清空。
    font: RefCell<Option<FontFamily>>,
    /// 已创建的图标字体族对象；外观刷新后清空。
    icon_font: RefCell<Option<FontFamily>>,
    /// STA 局部共享交互状态，由持久化 WinRT 回调读取。
    ///
    /// WinRT 事件委托要求回调满足 `Send + 'static`，实际仅在单一 UI STA 线程无竞争访问。
    interaction: Arc<Mutex<InteractionState>>,
    /// 持久化快捷操作控件；初始化阶段创建一次。
    quick_actions: RefCell<Option<QuickActionsVisual>>,
    /// 只增不减的候选行 XAML 控件池。
    row_pool: RefCell<Vec<CandidateRowVisual>>,
    /// 与 `row_pool` 一一对应的纯数据缓存与分配计数。
    row_tracker: RefCell<RowPoolTracker>,
    /// 最近一次渲染是否处于模式提示视图；隐藏或外观刷新时重置以同步面板可见性。
    showing_mode_indicator: Cell<Option<bool>>,
    /// 最近一次写入的模式提示文本，避免重复 `SetText`。
    last_mode_text: Cell<Option<&'static str>>,
}

/// 中英文模式提示的独立 XAML 子树。
///
/// 该视图与候选面板共享同一个 Island 和宿主 HWND，但拥有自己的布局树，避免
/// 候选使用的横向 `StackPanel`、列定义和最小宽度影响正方形提示的测量结果。
pub struct ModeIndicatorVisual {
    /// 覆盖在候选面板上的提示根节点。
    panel: Grid,
    /// 自然尺寸的“中”或“英”文字；不设置固定高度，以便真正垂直居中。
    label: TextBlock,
    /// 文字下方的主题强调色横条。
    accent: Border,
}

impl ModeIndicatorVisual {
    /// 创建并连接提示子树，初始保持折叠。
    pub fn new() -> windows_core::Result<Self> {
        let panel = Grid::new()?;
        let content = StackPanel::new()?;
        let label = TextBlock::new()?;
        let accent = Border::new()?;

        content.SetOrientation(Orientation::Vertical)?;
        content.SetHorizontalAlignment(HorizontalAlignment::Center)?;
        content.SetVerticalAlignment(VerticalAlignment::Center)?;
        content.SetSpacing(0.0)?;
        let children = content.Children()?;
        children.Append(&label)?;
        children.Append(&accent)?;
        panel.Children()?.Append(&content)?;
        panel.SetVisibility(Visibility::Collapsed)?;

        Ok(Self {
            panel,
            label,
            accent,
        })
    }

    /// 返回可附加到外层展示容器的根元素。
    pub fn panel(&self) -> &Grid {
        &self.panel
    }
}

impl CandidateTheme {
    /// 取出主题配置加载或渲染期间累积的告警。
    pub fn take_notices(&self) -> Vec<crate::theme_api::ThemeNotice> {
        self.config.take_notices()
    }

    /// 创建具有空 UI 资源缓存与空控件池的主题状态。
    pub fn new(config: super::config::ThemeConfig) -> Self {
        Self {
            config,
            brushes: Default::default(),
            palette: Default::default(),
            font: Default::default(),
            icon_font: Default::default(),
            interaction: Arc::new(Mutex::new(InteractionState::default())),
            quick_actions: RefCell::new(None),
            row_pool: RefCell::new(Vec::new()),
            row_tracker: RefCell::new(RowPoolTracker::default()),
            showing_mode_indicator: Cell::new(None),
            last_mode_text: Cell::new(None),
        }
    }

    /// 更新当前活跃帧的事件接收端，使持久化回调始终指向最新快照。
    pub fn set_events(&self, events: &EventSink) {
        self.interaction
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .events = Some(events.clone());
    }

    /// 清除当前活跃帧的事件接收端并记录隐藏态，防止隐藏后触发过时回调或跳过可见性恢复。
    pub fn clear_events(&self) {
        let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
        interaction.events = None;
        for slot in &mut interaction.quick_actions {
            slot.pointer = PointerVisualState::Rest;
        }
        for slot in &mut interaction.rows {
            slot.pointer = PointerVisualState::Rest;
        }
        interaction.wheel.reset();
        self.showing_mode_indicator.set(None);
    }

    /// 使画刷、配色和字体缓存失效，供系统外观变化后重新读取并刷新所有保留控件。
    pub fn refresh(&mut self) {
        self.brushes.get_mut().clear();
        self.palette.set(None);
        *self.font.get_mut() = None;
        *self.icon_font.get_mut() = None;
        self.interaction
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .brushes = None;
        self.showing_mode_indicator.set(None);
    }

    /// 计算当前明暗模式与用户配置对应的宿主背景材质规格。
    pub fn backdrop_spec(&self, transparency_enabled: bool) -> super::backdrop::BackdropSpec {
        let dark = self
            .palette
            .get()
            .map_or_else(crate::appearance::is_dark, |palette| palette.dark);
        super::backdrop::BackdropSpec::resolve(
            dark,
            self.config.background(dark),
            transparency_enabled,
        )
    }

    /// 返回指定颜色的缓存画刷；首次创建失败时传播 WinRT 错误且不缓存失败项。
    fn brush(&self, color: Color) -> windows_core::Result<SolidColorBrush> {
        let key = [color.A, color.R, color.G, color.B];
        let mut cache = self.brushes.borrow_mut();
        if let Some((_, brush)) = cache.iter().find(|(k, _)| *k == key) {
            return Ok(brush.clone());
        }
        let brush = solid(color)?;
        cache.push((key, brush.clone()));
        Ok(brush)
    }

    /// 获取候选文字字体族并缓存成功结果；创建失败会在当前调用中向上传播。
    fn candidate_font(&self) -> windows_core::Result<FontFamily> {
        if let Some(font) = self.font.borrow().as_ref() {
            return Ok(font.clone());
        }
        let font = FontFamily::CreateInstanceWithName(&HSTRING::from(&self.config.font))?;
        *self.font.borrow_mut() = Some(font.clone());
        Ok(font)
    }

    /// 获取图标字体族并缓存成功结果。
    fn cached_icon_font(&self) -> windows_core::Result<FontFamily> {
        if let Some(font) = self.icon_font.borrow().as_ref() {
            return Ok(font.clone());
        }
        let font = FontFamily::CreateInstanceWithName(&HSTRING::from(icon_font()))?;
        *self.icon_font.borrow_mut() = Some(font.clone());
        Ok(font)
    }

    /// 解析并缓存当前调色板。
    fn current_palette(&self) -> Palette {
        if let Some(palette) = self.palette.get() {
            return palette;
        }
        let mut palette = Palette::system();
        palette.accent = self.config.accent(palette.dark, palette.accent);
        palette.foreground = self.config.foreground(palette.dark, palette.foreground);
        self.palette.set(Some(palette));
        palette
    }

    /// 构建当前调色板与字体尺寸对应的交互画刷集合并写入共享交互状态。
    fn refresh_interaction_brushes(&self) -> windows_core::Result<()> {
        let palette = self.current_palette();
        let indicator_rest_height = (self.config.font_size * INDICATOR_HEIGHT_RATIO)
            .clamp(INDICATOR_MIN_HEIGHT, INDICATOR_MAX_HEIGHT);
        let indicator_pressed_height = (indicator_rest_height * INDICATOR_PRESSED_RATIO)
            .round()
            .max(INDICATOR_PRESSED_MIN_HEIGHT);
        let brushes = InteractionBrushes {
            foreground: self.brush(palette.foreground)?,
            secondary_foreground: self.brush(palette.secondary_foreground())?,
            disabled_foreground: self
                .brush(scale_alpha(palette.foreground, DISABLED_TEXT_ALPHA))?,
            pressed_foreground: self.brush(scale_alpha(palette.foreground, PRESSED_TEXT_ALPHA))?,
            accent: self.brush(palette.accent)?,
            selection_background: self.brush(palette.selection_fill())?,
            hover_background: self.brush(palette.hover_fill())?,
            selected_hover_background: self.brush(palette.selected_hover_fill())?,
            pressed_background: self.brush(palette.pressed_fill())?,
            transparent: self.brush(TRANSPARENT)?,
            indicator_rest_height,
            indicator_pressed_height,
        };
        self.interaction
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .brushes = Some(brushes);
        Ok(())
    }

    /// 在主题初始化阶段一次性构建 3 个快捷操作按钮和分隔线，并注册持久化事件。
    pub fn init_quick_actions(
        &self,
        quick_actions: &StackPanel,
        revokers: &mut Vec<windows_core::EventRevoker>,
    ) -> windows_core::Result<()> {
        if self.quick_actions.borrow().is_some() {
            return Ok(());
        }
        self.refresh_interaction_brushes()?;
        let palette = self.current_palette();
        let divider_stroke = self.brush(palette.divider_stroke())?;
        let icon_font = self.cached_icon_font()?;
        let (foreground, disabled_foreground, transparent) = {
            let interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            let brushes = interaction
                .brushes
                .as_ref()
                .expect("interaction brushes initialized");
            (
                brushes.foreground.clone(),
                brushes.disabled_foreground.clone(),
                brushes.transparent.clone(),
            )
        };

        let previous = create_quick_action(
            QUICK_ACTION_PREVIOUS,
            &icon_font,
            GLYPH_PAGE_PREVIOUS,
            PAGE_ICON_SIZE,
            PAGE_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            false,
            UiAction::NavigatePrevious,
            &self.interaction,
            &foreground,
            &disabled_foreground,
            &transparent,
            revokers,
        )?;
        let next = create_quick_action(
            QUICK_ACTION_NEXT,
            &icon_font,
            GLYPH_PAGE_NEXT,
            PAGE_ICON_SIZE,
            PAGE_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            false,
            UiAction::NavigateNext,
            &self.interaction,
            &foreground,
            &disabled_foreground,
            &transparent,
            revokers,
        )?;
        let divider = Border::new()?;
        divider.SetWidth(DIVIDER_WIDTH)?;
        divider.SetHeight(DIVIDER_HEIGHT)?;
        divider.SetMargin(thickness(DIVIDER_MARGIN_X, 0.0, DIVIDER_MARGIN_X, 0.0))?;
        divider.SetVerticalAlignment(VerticalAlignment::Center)?;
        divider.SetBackground(&divider_stroke)?;

        let emoji = create_quick_action(
            QUICK_ACTION_EMOJI,
            &icon_font,
            emoji_glyph(),
            EMOJI_ICON_SIZE,
            EMOJI_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            true,
            UiAction::OpenEmojiPanel,
            &self.interaction,
            &foreground,
            &disabled_foreground,
            &transparent,
            revokers,
        )?;

        let action_children = quick_actions.Children()?;
        action_children.Append(&previous.item)?;
        action_children.Append(&next.item)?;
        action_children.Append(&divider)?;
        action_children.Append(&emoji.item)?;

        {
            let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            interaction.quick_actions[QUICK_ACTION_PREVIOUS].enabled = false;
            interaction.quick_actions[QUICK_ACTION_NEXT].enabled = false;
            interaction.quick_actions[QUICK_ACTION_EMOJI].enabled = true;
        }
        *self.quick_actions.borrow_mut() = Some(QuickActionsVisual {
            buttons: [previous, next, emoji],
            divider,
        });
        Ok(())
    }

    /// 在候选面板容器上注册持久化滚轮翻页回调，不抢占焦点或中断组字。
    pub fn init_wheel_paging(
        &self,
        candidate_panel: &Grid,
        revokers: &mut Vec<windows_core::EventRevoker>,
    ) -> windows_core::Result<()> {
        let wheel_state = Arc::clone(&self.interaction);
        revokers.push(candidate_panel.PointerWheelChanged(move |_, args| {
            let Some(args) = args.as_ref() else {
                return;
            };
            let Ok(point) = args.GetCurrentPoint(None) else {
                return;
            };
            let Ok(props) = point.Properties() else {
                return;
            };
            if props.IsHorizontalMouseWheel().unwrap_or(false) {
                return;
            }
            let Ok(delta) = props.MouseWheelDelta() else {
                return;
            };
            let pending = {
                let mut state = wheel_state.lock().unwrap_or_else(|e| e.into_inner());
                let Some((action, steps)) = state.wheel.push(delta) else {
                    let _ = args.SetHandled(true);
                    return;
                };
                let slot = match action {
                    UiAction::NavigatePrevious => QUICK_ACTION_PREVIOUS,
                    UiAction::NavigateNext => QUICK_ACTION_NEXT,
                    _ => return,
                };
                if state.quick_actions[slot].enabled {
                    state.events.clone().map(|events| (events, action, steps))
                } else {
                    None
                }
            };
            let _ = args.SetHandled(true);
            if let Some((events, action, steps)) = pending {
                for _ in 0..steps {
                    events.send(action);
                }
            }
        })?);
        Ok(())
    }

    /// 在宿主初始化或外观变化时准备共享视觉属性并验证必需字体与画刷。
    ///
    /// 当宿主 `WindowBackdrop` 可用时，XAML 根面板保持全透明以透出下层亚克力材质；
    /// 否则直接由 XAML 根面板绘制不透明回退背景色。
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &self,
        root: &Border,
        candidate_panel: &Grid,
        rows: &StackPanel,
        quick_action_panel: &Border,
        quick_actions: &StackPanel,
        mode_indicator: &ModeIndicatorVisual,
        use_host_backdrop: bool,
    ) -> windows_core::Result<()> {
        let palette = self.current_palette();
        let panel_border = self.brush(palette.panel_border())?;
        let transparent = self.brush(TRANSPARENT)?;
        let panel_background = if use_host_backdrop {
            transparent
        } else {
            self.brush(self.backdrop_spec(false).fallback)?
        };
        let candidate_font = self.candidate_font()?;
        let icon_font = self.cached_icon_font()?;
        self.refresh_interaction_brushes()?;

        root.SetPadding(thickness(0.0, 0.0, 0.0, 0.0))?;
        root.SetMinWidth(PANEL_MIN_WIDTH)?;
        root.SetCornerRadius(corner_radius(PANEL_CORNER_RADIUS))?;
        root.SetBorderThickness(thickness(
            PANEL_BORDER_THICKNESS,
            PANEL_BORDER_THICKNESS,
            PANEL_BORDER_THICKNESS,
            PANEL_BORDER_THICKNESS,
        ))?;
        root.SetBorderBrush(&panel_border)?;
        root.SetRequestedTheme(if palette.dark {
            ElementTheme::Dark
        } else {
            ElementTheme::Light
        })?;
        root.SetBackground(&panel_background)?;

        candidate_panel.SetVisibility(Visibility::Visible)?;
        mode_indicator.panel.SetVisibility(Visibility::Collapsed)?;
        mode_indicator.label.SetFontFamily(&candidate_font)?;
        mode_indicator.label.SetFontSize(self.config.font_size)?;
        mode_indicator
            .label
            .SetTextAlignment(TextAlignment::Center)?;
        mode_indicator
            .label
            .SetHorizontalAlignment(HorizontalAlignment::Center)?;
        mode_indicator
            .label
            .SetVerticalAlignment(VerticalAlignment::Center)?;
        mode_indicator
            .label
            .SetForeground(&self.brush(palette.foreground)?)?;
        mode_indicator.accent.SetWidth(
            (self.config.font_size * MODE_ACCENT_WIDTH_RATIO).max(MODE_ACCENT_MIN_WIDTH),
        )?;
        mode_indicator.accent.SetHeight(MODE_ACCENT_HEIGHT)?;
        mode_indicator
            .accent
            .SetMargin(thickness(0.0, MODE_ACCENT_MARGIN_TOP, 0.0, 0.0))?;
        mode_indicator
            .accent
            .SetCornerRadius(corner_radius(MODE_ACCENT_CORNER_RADIUS))?;
        mode_indicator
            .accent
            .SetHorizontalAlignment(HorizontalAlignment::Center)?;
        mode_indicator
            .accent
            .SetBackground(&self.brush(palette.accent)?)?;

        rows.SetOrientation(Orientation::Horizontal)?;
        rows.SetPadding(thickness(3.0, 3.0, 2.0, 3.0))?;
        rows.SetSpacing(ROWS_SPACING)?;

        quick_action_panel.SetBorderThickness(thickness(0.0, 0.0, 0.0, 0.0))?;
        quick_action_panel.SetPadding(thickness(0.0, 3.0, 3.0, 3.0))?;
        quick_action_panel.SetVerticalAlignment(VerticalAlignment::Stretch)?;
        quick_actions.SetOrientation(Orientation::Horizontal)?;
        quick_actions.SetSpacing(ACTION_SPACING)?;
        quick_actions.SetVerticalAlignment(VerticalAlignment::Center)?;

        // 外观刷新后同步更新已保留快捷操作和候选行池的字体与基础画刷。
        if let Some(actions) = self.quick_actions.borrow().as_ref() {
            let divider_stroke = self.brush(palette.divider_stroke())?;
            actions.divider.SetBackground(&divider_stroke)?;
            for button in &actions.buttons {
                button.text.SetFontFamily(&icon_font)?;
            }
        }
        let secondary_font_size = (self.config.font_size * SECONDARY_FONT_RATIO)
            .round()
            .max(SECONDARY_MIN_FONT_SIZE);
        let indicator_rest_height = (self.config.font_size * INDICATOR_HEIGHT_RATIO)
            .clamp(INDICATOR_MIN_HEIGHT, INDICATOR_MAX_HEIGHT);
        for row in self.row_pool.borrow().iter() {
            row.ordinal.SetFontFamily(&candidate_font)?;
            row.ordinal.SetFontSize(secondary_font_size)?;
            row.text.SetFontFamily(&candidate_font)?;
            row.text.SetFontSize(self.config.font_size)?;
            row.comment.SetFontFamily(&candidate_font)?;
            row.comment.SetFontSize(secondary_font_size)?;
            row.indicator.SetHeight(indicator_rest_height)?;
        }
        Ok(())
    }

    /// 按快照原地差分更新候选项控件池与快捷操作，不清空视觉树也不重复注册事件。
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        root: &Border,
        candidate_panel: &Grid,
        rows: &StackPanel,
        quick_action_panel: &Border,
        quick_actions: &StackPanel,
        mode_indicator: &ModeIndicatorVisual,
        snapshot: &CandidateView,
        events: &EventSink,
        revokers: &mut Vec<windows_core::EventRevoker>,
        use_host_backdrop: bool,
        appearance_dirty: bool,
    ) -> windows_core::Result<()> {
        if appearance_dirty {
            self.prepare(
                root,
                candidate_panel,
                rows,
                quick_action_panel,
                quick_actions,
                mode_indicator,
                use_host_backdrop,
            )?;
        }
        if self.quick_actions.borrow().is_none() {
            self.init_quick_actions(quick_actions, revokers)?;
        }
        if self
            .interaction
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .brushes
            .is_none()
        {
            self.refresh_interaction_brushes()?;
        }
        self.set_events(events);

        if let Some(indicator) = &snapshot.mode_indicator {
            let text = if indicator.ascii_mode { "英" } else { "中" };
            if self.showing_mode_indicator.get() != Some(true) || appearance_dirty {
                let side = self.config.font_size * MODE_INDICATOR_SCALE + MODE_INDICATOR_PADDING;
                root.SetMinWidth(0.0)?;
                root.SetWidth(side)?;
                root.SetHeight(side)?;
                candidate_panel.SetVisibility(Visibility::Collapsed)?;
                mode_indicator.panel.SetVisibility(Visibility::Visible)?;
                self.showing_mode_indicator.set(Some(true));
            }
            if self.last_mode_text.get() != Some(text) || appearance_dirty {
                mode_indicator.label.SetText(&HSTRING::from(text))?;
                self.last_mode_text.set(Some(text));
            }
            return Ok(());
        }

        if self.showing_mode_indicator.get() != Some(false) || appearance_dirty {
            root.SetWidth(f64::NAN)?;
            root.SetHeight(f64::NAN)?;
            root.SetMinWidth(PANEL_MIN_WIDTH)?;
            candidate_panel.SetVisibility(Visibility::Visible)?;
            mode_indicator.panel.SetVisibility(Visibility::Collapsed)?;
            quick_action_panel.SetVisibility(Visibility::Visible)?;
            self.showing_mode_indicator.set(Some(false));
        }

        let (
            foreground,
            secondary_foreground,
            disabled_foreground,
            accent,
            selection_background,
            transparent,
            indicator_rest_height,
        ) = {
            let interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            let brushes = interaction
                .brushes
                .as_ref()
                .expect("interaction brushes initialized");
            (
                brushes.foreground.clone(),
                brushes.secondary_foreground.clone(),
                brushes.disabled_foreground.clone(),
                brushes.accent.clone(),
                brushes.selection_background.clone(),
                brushes.transparent.clone(),
                brushes.indicator_rest_height,
            )
        };

        // 原地更新 3 个快捷操作按钮的启用态和残余指针态。
        let desired_enabled = [snapshot.can_page_previous, snapshot.can_page_next, true];
        if let Some(actions) = self.quick_actions.borrow_mut().as_mut() {
            let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            for (slot, (&enabled, button)) in desired_enabled
                .iter()
                .zip(actions.buttons.iter_mut())
                .enumerate()
            {
                let pointer_stuck =
                    interaction.quick_actions[slot].pointer != PointerVisualState::Rest;
                if appearance_dirty || button.enabled != enabled || pointer_stuck {
                    button.enabled = enabled;
                    interaction.quick_actions[slot].enabled = enabled;
                    interaction.quick_actions[slot].pointer = PointerVisualState::Rest;
                    button.item.SetBackground(&transparent)?;
                    button.text.SetForeground(if enabled {
                        &foreground
                    } else {
                        &disabled_foreground
                    })?;
                }
            }
        }

        // 只在候选项数量超出当前容量时扩容池并注册一次事件。
        let needed = snapshot.items.len();
        let current_len = self.row_pool.borrow().len();
        if needed > current_len {
            let candidate_font = self.candidate_font()?;
            let secondary_font_size = (self.config.font_size * SECONDARY_FONT_RATIO)
                .round()
                .max(SECONDARY_MIN_FONT_SIZE);
            let children = rows.Children()?;
            let mut pool = self.row_pool.borrow_mut();
            let mut tracker = self.row_tracker.borrow_mut();
            let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            for index in current_len..needed {
                let visual = create_candidate_row(
                    index,
                    &candidate_font,
                    self.config.font_size,
                    secondary_font_size,
                    indicator_rest_height,
                    &foreground,
                    &secondary_foreground,
                    &transparent,
                    &self.interaction,
                    revokers,
                )?;
                children.Append(&visual.row)?;
                pool.push(visual);
                interaction.rows.push(RowSlotState::default());
                tracker.ensure_capacity(pool.len());
            }
        }

        // 折叠超出当前快照数量的尾部行。
        let collapsed = self.row_tracker.borrow_mut().collapse_trailing(needed);
        if !collapsed.is_empty() {
            let pool = self.row_pool.borrow();
            let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
            for index in collapsed {
                pool[index].row.SetVisibility(Visibility::Collapsed)?;
                interaction.rows[index].visible = false;
                interaction.rows[index].selected = false;
                interaction.rows[index].pointer = PointerVisualState::Rest;
            }
        }

        // 原地差分更新活跃候选行。
        let pool = self.row_pool.borrow();
        let mut tracker = self.row_tracker.borrow_mut();
        let mut interaction = self.interaction.lock().unwrap_or_else(|e| e.into_inner());
        for (index, candidate) in snapshot.items.iter().enumerate() {
            let selected = index as u32 == snapshot.selected_index;
            let pointer_stuck = interaction.rows[index].pointer != PointerVisualState::Rest;
            let diff = tracker.diff_active(
                index,
                &candidate.primary_text,
                &candidate.secondary_text,
                candidate.enabled,
                selected,
                appearance_dirty || pointer_stuck,
            );

            interaction.rows[index].visible = true;
            interaction.rows[index].enabled = candidate.enabled;
            interaction.rows[index].selected = selected;
            interaction.rows[index].pointer = PointerVisualState::Rest;

            let visual = &pool[index];
            if diff.visibility_changed {
                visual.row.SetVisibility(Visibility::Visible)?;
            }
            if diff.primary_changed {
                visual
                    .text
                    .SetText(&HSTRING::from(&candidate.primary_text))?;
            }
            if diff.comment_visibility_changed {
                visual
                    .comment
                    .SetVisibility(if candidate.secondary_text.is_empty() {
                        Visibility::Collapsed
                    } else {
                        Visibility::Visible
                    })?;
            }
            if diff.secondary_changed {
                visual
                    .comment
                    .SetText(&HSTRING::from(&candidate.secondary_text))?;
            }
            if diff.style_changed {
                visual.row.SetBackground(if selected {
                    &selection_background
                } else {
                    &transparent
                })?;
                visual
                    .indicator
                    .SetBackground(if selected { &accent } else { &transparent })?;
                visual.indicator.SetHeight(indicator_rest_height)?;
                visual.ordinal.SetForeground(if candidate.enabled {
                    &secondary_foreground
                } else {
                    &disabled_foreground
                })?;
                visual.text.SetForeground(if candidate.enabled {
                    &foreground
                } else {
                    &disabled_foreground
                })?;
                visual.comment.SetForeground(if candidate.enabled {
                    &secondary_foreground
                } else {
                    &disabled_foreground
                })?;
            }
        }
        Ok(())
    }
}

/// 创建一个可复用的候选行控件并为其注册生命周期内唯一的 5 个 WinRT 交互回调。
#[allow(clippy::too_many_arguments)]
fn create_candidate_row(
    index: usize,
    candidate_font: &FontFamily,
    font_size: f64,
    secondary_font_size: f64,
    indicator_rest_height: f64,
    foreground: &SolidColorBrush,
    secondary_foreground: &SolidColorBrush,
    transparent: &SolidColorBrush,
    interaction: &Arc<Mutex<InteractionState>>,
    revokers: &mut Vec<windows_core::EventRevoker>,
) -> windows_core::Result<CandidateRowVisual> {
    let row = Border::new()?;
    row.SetMinWidth(ITEM_MIN_WIDTH)?;
    row.SetMinHeight(ITEM_MIN_HEIGHT)?;
    row.SetMargin(thickness(
        ITEM_MARGIN,
        ITEM_MARGIN,
        ITEM_MARGIN,
        ITEM_MARGIN,
    ))?;
    row.SetPadding(thickness(0.0, ITEM_PADDING_Y, 0.0, ITEM_PADDING_Y))?;
    row.SetCornerRadius(corner_radius(ITEM_CORNER_RADIUS))?;
    row.SetBackground(transparent)?;
    row.SetVisibility(Visibility::Collapsed)?;

    let container = Grid::new()?;
    let container_children = container.Children()?;

    let indicator = Border::new()?;
    indicator.SetWidth(INDICATOR_WIDTH)?;
    indicator.SetHeight(indicator_rest_height)?;
    indicator.SetMargin(thickness(INDICATOR_MARGIN_LEFT, 0.0, 0.0, 0.0))?;
    indicator.SetCornerRadius(corner_radius(INDICATOR_CORNER_RADIUS))?;
    indicator.SetHorizontalAlignment(HorizontalAlignment::Left)?;
    indicator.SetVerticalAlignment(VerticalAlignment::Center)?;
    indicator.SetBackground(transparent)?;

    let line = StackPanel::new()?;
    line.SetOrientation(Orientation::Horizontal)?;
    line.SetVerticalAlignment(VerticalAlignment::Center)?;
    line.SetMargin(thickness(ITEM_CONTENT_LEFT, 0.0, ITEM_CONTENT_RIGHT, 0.0))?;
    line.SetSpacing(0.0)?;
    let line_children = line.Children()?;

    let ordinal = TextBlock::new()?;
    ordinal.SetFontFamily(candidate_font)?;
    ordinal.SetFontSize(secondary_font_size)?;
    ordinal.SetVerticalAlignment(VerticalAlignment::Center)?;
    ordinal.SetText(&HSTRING::from((index + 1).to_string()))?;
    ordinal.SetMargin(thickness(0.0, 0.0, ORDINAL_GAP, 0.0))?;
    ordinal.SetForeground(secondary_foreground)?;

    let text = TextBlock::new()?;
    text.SetFontFamily(candidate_font)?;
    text.SetFontSize(font_size)?;
    text.SetVerticalAlignment(VerticalAlignment::Center)?;
    text.SetForeground(foreground)?;

    let comment = TextBlock::new()?;
    comment.SetFontFamily(candidate_font)?;
    comment.SetFontSize(secondary_font_size)?;
    comment.SetVerticalAlignment(VerticalAlignment::Center)?;
    comment.SetMargin(thickness(COMMENT_GAP, 0.0, 0.0, 0.0))?;
    comment.SetForeground(secondary_foreground)?;
    comment.SetVisibility(Visibility::Collapsed)?;

    line_children.Append(&ordinal)?;
    line_children.Append(&text)?;
    line_children.Append(&comment)?;

    container_children.Append(&indicator)?;
    container_children.Append(&line)?;
    row.SetChild(&container)?;

    let item_index = index as u32;

    let hover_row = row.clone();
    let hover_state = Arc::clone(interaction);
    revokers.push(row.PointerEntered(move |_, _| {
        let mut state = hover_state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = state.rows.get_mut(index) else {
            return;
        };
        if !slot.visible || !slot.enabled {
            return;
        }
        slot.pointer = PointerVisualState::Hover;
        let selected = slot.selected;
        if let Some(brushes) = &state.brushes {
            let brush = if selected {
                &brushes.selected_hover_background
            } else {
                &brushes.hover_background
            };
            let _ = hover_row.SetBackground(brush);
        }
    })?);

    let restore_row = row.clone();
    let restore_text = text.clone();
    let restore_ordinal = ordinal.clone();
    let restore_comment = comment.clone();
    let restore_indicator = indicator.clone();
    let restore_state = Arc::clone(interaction);
    revokers.push(row.PointerExited(move |_, _| {
        let mut state = restore_state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = state.rows.get_mut(index) else {
            return;
        };
        if !slot.visible || !slot.enabled {
            return;
        }
        slot.pointer = PointerVisualState::Rest;
        let selected = slot.selected;
        if let Some(brushes) = &state.brushes {
            let _ = restore_row.SetBackground(if selected {
                &brushes.selection_background
            } else {
                &brushes.transparent
            });
            let _ = restore_text.SetForeground(&brushes.foreground);
            let _ = restore_ordinal.SetForeground(&brushes.secondary_foreground);
            let _ = restore_comment.SetForeground(&brushes.secondary_foreground);
            let _ = restore_indicator.SetHeight(brushes.indicator_rest_height);
        }
    })?);

    let pressed_row = row.clone();
    let pressed_text = text.clone();
    let pressed_ordinal = ordinal.clone();
    let pressed_comment = comment.clone();
    let pressed_indicator = indicator.clone();
    let pressed_state = Arc::clone(interaction);
    revokers.push(row.PointerPressed(move |_, _| {
        let mut state = pressed_state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = state.rows.get_mut(index) else {
            return;
        };
        if !slot.visible || !slot.enabled {
            return;
        }
        slot.pointer = PointerVisualState::Pressed;
        if let Some(brushes) = &state.brushes {
            let _ = pressed_row.SetBackground(&brushes.pressed_background);
            let _ = pressed_text.SetForeground(&brushes.pressed_foreground);
            let _ = pressed_ordinal.SetForeground(&brushes.pressed_foreground);
            let _ = pressed_comment.SetForeground(&brushes.pressed_foreground);
            let _ = pressed_indicator.SetHeight(brushes.indicator_pressed_height);
        }
    })?);

    let released_row = row.clone();
    let released_text = text.clone();
    let released_ordinal = ordinal.clone();
    let released_comment = comment.clone();
    let released_indicator = indicator.clone();
    let released_state = Arc::clone(interaction);
    revokers.push(row.PointerReleased(move |_, _| {
        let mut state = released_state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(slot) = state.rows.get_mut(index) else {
            return;
        };
        if !slot.visible || !slot.enabled {
            return;
        }
        slot.pointer = PointerVisualState::Rest;
        let selected = slot.selected;
        if let Some(brushes) = &state.brushes {
            let _ = released_row.SetBackground(if selected {
                &brushes.selection_background
            } else {
                &brushes.transparent
            });
            let _ = released_text.SetForeground(&brushes.foreground);
            let _ = released_ordinal.SetForeground(&brushes.secondary_foreground);
            let _ = released_comment.SetForeground(&brushes.secondary_foreground);
            let _ = released_indicator.SetHeight(brushes.indicator_rest_height);
        }
    })?);

    let tap_state = Arc::clone(interaction);
    revokers.push(row.Tapped(move |_, _| {
        let sink = {
            let state = tap_state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(slot) = state.rows.get(index) else {
                return;
            };
            if !slot.visible || !slot.enabled {
                return;
            }
            state.events.clone()
        };
        if let Some(sink) = sink {
            sink.send(UiAction::ItemInvoked(item_index));
        }
    })?);

    Ok(CandidateRowVisual {
        row,
        _container: container,
        indicator,
        _line: line,
        ordinal,
        text,
        comment,
    })
}

#[allow(clippy::too_many_arguments)]
/// 创建一个持久化快捷操作控件，并为其注册生命周期内唯一的悬停、按压、释放和点击回调。
fn create_quick_action(
    slot: usize,
    icon_font: &FontFamily,
    label: &str,
    font_size: f64,
    min_width: f64,
    min_height: f64,
    enabled: bool,
    action: UiAction,
    interaction: &Arc<Mutex<InteractionState>>,
    foreground: &SolidColorBrush,
    disabled_foreground: &SolidColorBrush,
    transparent: &SolidColorBrush,
    revokers: &mut Vec<windows_core::EventRevoker>,
) -> windows_core::Result<QuickActionVisual> {
    let item = Border::new()?;
    item.SetMinWidth(min_width)?;
    item.SetMinHeight(min_height)?;
    item.SetCornerRadius(corner_radius(ITEM_CORNER_RADIUS))?;
    item.SetBackground(transparent)?;
    let text = TextBlock::new()?;
    // 图标字体与字形须按系统版本成对选择。
    text.SetFontFamily(icon_font)?;
    text.SetText(&HSTRING::from(label))?;
    text.SetFontSize(font_size)?;
    text.SetHorizontalAlignment(HorizontalAlignment::Center)?;
    text.SetVerticalAlignment(VerticalAlignment::Center)?;
    text.SetForeground(if enabled {
        foreground
    } else {
        disabled_foreground
    })?;
    item.SetChild(&text)?;

    let hover_item = item.clone();
    let hover_state = Arc::clone(interaction);
    revokers.push(item.PointerEntered(move |_, _| {
        let mut state = hover_state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.quick_actions[slot].enabled {
            return;
        }
        state.quick_actions[slot].pointer = PointerVisualState::Hover;
        if let Some(brushes) = &state.brushes {
            let _ = hover_item.SetBackground(&brushes.hover_background);
        }
    })?);

    let leave_item = item.clone();
    let leave_text = text.clone();
    let leave_state = Arc::clone(interaction);
    revokers.push(item.PointerExited(move |_, _| {
        let mut state = leave_state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.quick_actions[slot].enabled {
            return;
        }
        state.quick_actions[slot].pointer = PointerVisualState::Rest;
        if let Some(brushes) = &state.brushes {
            let _ = leave_item.SetBackground(&brushes.transparent);
            let _ = leave_text.SetForeground(&brushes.foreground);
        }
    })?);

    let pressed_item = item.clone();
    let pressed_text = text.clone();
    let pressed_state = Arc::clone(interaction);
    revokers.push(item.PointerPressed(move |_, _| {
        let mut state = pressed_state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.quick_actions[slot].enabled {
            return;
        }
        state.quick_actions[slot].pointer = PointerVisualState::Pressed;
        if let Some(brushes) = &state.brushes {
            let _ = pressed_item.SetBackground(&brushes.pressed_background);
            let _ = pressed_text.SetForeground(&brushes.pressed_foreground);
        }
    })?);

    let released_item = item.clone();
    let released_text = text.clone();
    let released_state = Arc::clone(interaction);
    revokers.push(item.PointerReleased(move |_, _| {
        let mut state = released_state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.quick_actions[slot].enabled {
            return;
        }
        state.quick_actions[slot].pointer = PointerVisualState::Rest;
        if let Some(brushes) = &state.brushes {
            let _ = released_item.SetBackground(&brushes.transparent);
            let _ = released_text.SetForeground(&brushes.foreground);
        }
    })?);

    let tap_state = Arc::clone(interaction);
    revokers.push(item.Tapped(move |_, _| {
        let sink = {
            let state = tap_state.lock().unwrap_or_else(|e| e.into_inner());
            if !state.quick_actions[slot].enabled {
                return;
            }
            state.events.clone()
        };
        if let Some(sink) = sink {
            sink.send(action);
        }
    })?);

    Ok(QuickActionVisual {
        item,
        text,
        enabled,
    })
}

#[derive(Clone, Copy)]
/// 单次渲染使用的系统与用户配色快照。
struct Palette {
    /// 系统或用户指定的前景文字色。
    foreground: Color,
    /// 系统或用户指定的强调色。
    accent: Color,
    /// 由系统背景亮度推导的深色模式标记。
    dark: bool,
}

impl Palette {
    /// 按明暗模式选取 Fluent 默认主文字色（`TextFillColorPrimary`）。
    fn default_foreground(dark: bool) -> Color {
        if dark {
            Color {
                A: 0xFF,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: LIGHT_PRIMARY_TEXT_ALPHA,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 读取系统明暗模式和强调色；读取不完整时使用浅色回退方案。
    fn system() -> Self {
        let fallback = Self {
            foreground: Self::default_foreground(false),
            accent: FALLBACK_ACCENT,
            dark: false,
        };
        let Ok(settings) = UISettings::new() else {
            return fallback;
        };
        let Ok(background) = settings.GetColorValue(UIColorType::Background) else {
            return fallback;
        };
        let luminance = 299_u32 * background.R as u32
            + 587_u32 * background.G as u32
            + 114_u32 * background.B as u32;
        let dark = luminance < DARK_LUMINANCE_THRESHOLD;
        let accent = settings
            .GetColorValue(UIColorType::Accent)
            .unwrap_or(FALLBACK_ACCENT);
        Self {
            foreground: Self::default_foreground(dark),
            accent,
            dark,
        }
    }

    /// 次要文字色（`TextFillColorSecondary`）。
    fn secondary_foreground(self) -> Color {
        scale_alpha(
            self.foreground,
            if self.dark {
                DARK_SECONDARY_TEXT_ALPHA
            } else {
                LIGHT_SECONDARY_TEXT_ALPHA
            },
        )
    }

    /// 浮层内描边（`SurfaceStrokeColorFlyout`）。
    fn panel_border(self) -> Color {
        if self.dark {
            Color {
                A: 0x16,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x0F,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 快捷操作短分隔线（`DividerStrokeColorDefault`）。
    fn divider_stroke(self) -> Color {
        if self.dark {
            Color {
                A: 0x15,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x0F,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 选中项常态填充。
    fn selection_fill(self) -> Color {
        if self.dark {
            Color {
                A: 0x12,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x0A,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 未选中项悬停填充（`SubtleFillColorSecondary`）。
    fn hover_fill(self) -> Color {
        if self.dark {
            Color {
                A: 0x0F,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x09,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 选中项悬停填充。
    fn selected_hover_fill(self) -> Color {
        if self.dark {
            Color {
                A: 0x18,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x0F,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }

    /// 按压态填充（`SubtleFillColorTertiary`）。
    fn pressed_fill(self) -> Color {
        if self.dark {
            Color {
                A: 0x0A,
                R: 0xFF,
                G: 0xFF,
                B: 0xFF,
            }
        } else {
            Color {
                A: 0x06,
                R: 0x00,
                G: 0x00,
                B: 0x00,
            }
        }
    }
}

/// 创建未缓存的纯色 WinRT 画刷，并保留底层资源错误。
fn solid(color: Color) -> windows_core::Result<SolidColorBrush> {
    SolidColorBrush::CreateInstanceWithColor(color)
}

/// 按比例缩放颜色的 Alpha 通道，保留 RGB 通道。
fn scale_alpha(mut color: Color, factor: u8) -> Color {
    color.A = ((u16::from(color.A) * u16::from(factor) + 127) / 255) as u8;
    color
}

/// 按左、上、右、下顺序构造 XAML 边距/边框厚度值。
fn thickness(left: f64, top: f64, right: f64, bottom: f64) -> Thickness {
    Thickness {
        Left: left,
        Top: top,
        Right: right,
        Bottom: bottom,
    }
}

/// 为四个角设置相同半径。
fn corner_radius(value: f64) -> CornerRadius {
    CornerRadius {
        TopLeft: value,
        TopRight: value,
        BottomRight: value,
        BottomLeft: value,
    }
}

#[cfg(test)]
mod icon_font_tests {
    use super::*;

    #[test]
    fn windows_10_uses_mdl2() {
        for build in [18362, 19041, 19045, 21999] {
            assert_eq!(
                icon_font_for_version(OsVersion::new(10, 0, 0, build)),
                "Segoe MDL2 Assets"
            );
            assert_eq!(
                emoji_glyph_for_version(OsVersion::new(10, 0, 0, build)),
                "\u{E76E}"
            );
        }
    }

    #[test]
    fn windows_11_and_later_keep_fluent() {
        for build in [22000, 22621, 26100] {
            assert_eq!(
                icon_font_for_version(OsVersion::new(10, 0, 0, build)),
                "Segoe Fluent Icons"
            );
            assert_eq!(
                emoji_glyph_for_version(OsVersion::new(10, 0, 0, build)),
                "\u{F6B8}"
            );
        }
        assert_eq!(
            icon_font_for_version(OsVersion::new(11, 0, 0, 0)),
            "Segoe Fluent Icons"
        );
    }

    #[test]
    fn emoji_glyph_is_cached_consistently() {
        let expected = emoji_glyph_for_version(OsVersion::current());
        assert_eq!(emoji_glyph(), expected);
        assert!(std::ptr::eq(emoji_glyph(), emoji_glyph()));
    }
}

#[cfg(test)]
mod pool_diff_tests {
    use super::*;
    use crate::theme_api::{CandidateItem, ModeIndicator};

    fn make_view(items: &[(&str, &str, bool)], selected_index: u32) -> CandidateView {
        CandidateView {
            visible: true,
            active: true,
            selected_index,
            items: items
                .iter()
                .map(|(primary, secondary, enabled)| CandidateItem {
                    primary_text: (*primary).into(),
                    secondary_text: (*secondary).into(),
                    enabled: *enabled,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn steady_state_updates_do_not_reallocate_slots() {
        let mut tracker = RowPoolTracker::default();
        assert_eq!(tracker.ensure_capacity(5), 5);
        assert_eq!(tracker.allocations, 5);
        for i in 0..5 {
            let diff = tracker.diff_active(i, "候选", "", true, i == 0, false);
            assert!(diff.visibility_changed);
            assert!(diff.primary_changed);
            assert!(!diff.comment_visibility_changed);
            assert!(diff.style_changed);
        }

        // 稳态按键：5 项以内更新不分配新槽位；仅选中切换只改动旧/新两行样式。
        assert_eq!(tracker.ensure_capacity(5), 0);
        assert_eq!(tracker.allocations, 5);
        for i in 0..5 {
            let diff = tracker.diff_active(i, "候选", "", true, i == 1, false);
            assert!(!diff.visibility_changed);
            assert!(!diff.primary_changed);
            assert!(!diff.secondary_changed);
            assert!(!diff.comment_visibility_changed);
            assert_eq!(diff.style_changed, i == 0 || i == 1);
        }

        // 缩小到 3 项只折叠尾部，不释放池容量；再扩回 5 项仍零分配。
        assert_eq!(tracker.collapse_trailing(3), vec![3, 4]);
        assert_eq!(tracker.collapse_trailing(3), Vec::<usize>::new());
        assert_eq!(tracker.ensure_capacity(5), 0);
        assert_eq!(tracker.allocations, 5);

        // 超过当前容量时只增量分配差额。
        assert_eq!(tracker.ensure_capacity(8), 3);
        assert_eq!(tracker.allocations, 8);
    }

    #[test]
    fn comment_visibility_and_appearance_dirty_diff_accurately() {
        let mut tracker = RowPoolTracker::default();
        tracker.ensure_capacity(1);
        let first = tracker.diff_active(0, "词", "注释", true, true, false);
        assert!(first.comment_visibility_changed);
        assert!(first.secondary_changed);

        // 注释文本不变时不重复写入；外观脏标记强制刷新样式。
        let appearance = tracker.diff_active(0, "词", "注释", true, true, true);
        assert!(!appearance.primary_changed);
        assert!(!appearance.secondary_changed);
        assert!(!appearance.comment_visibility_changed);
        assert!(appearance.style_changed);

        // 注释消失只切换可见性。
        let cleared = tracker.diff_active(0, "词", "", true, true, false);
        assert!(cleared.comment_visibility_changed);
        assert!(!cleared.secondary_changed);
    }

    #[test]
    fn needs_remeasure_skips_selection_only_changes() {
        let a = make_view(&[("一", "", true), ("二", "2", true)], 0);
        let mut b = a.clone();
        b.selected_index = 1;
        b.can_page_next = true;
        assert!(!needs_remeasure(Some(&a), &b, false));
        assert!(needs_remeasure(Some(&a), &b, true));
        assert!(needs_remeasure(None, &b, false));

        // 文本或条目数变化必须重新测量。
        let mut text_changed = a.clone();
        text_changed.items[0].primary_text = "壹".into();
        assert!(needs_remeasure(Some(&a), &text_changed, false));

        let mut count_changed = a.clone();
        count_changed.items.pop();
        assert!(needs_remeasure(Some(&a), &count_changed, false));

        // 切换到模式提示需要重新测量，同模式提示再次渲染无需重新测量。
        let mode = CandidateView {
            mode_indicator: Some(ModeIndicator {
                id: 1,
                ascii_mode: false,
                reason: crate::theme_api::ModeIndicatorReason::UserSwitch,
            }),
            ..Default::default()
        };
        assert!(needs_remeasure(Some(&a), &mode, false));
        assert!(!needs_remeasure(Some(&mode), &mode, false));
    }
}
