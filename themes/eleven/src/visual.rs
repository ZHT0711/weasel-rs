//! eleven 主题的候选项、快捷操作视觉树及 Windows 11 Fluent 配色资源。
//!
//! 所有 XAML 对象在所属 UI STA 使用；画刷、字体和系统调色板按主题实例缓存，
//! 外观刷新时统一失效。事件撤销句柄由渲染调用方持有，以便销毁或替换视觉树。

use crate::theme_api::{CandidateView, UiAction};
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
}

/// eleven 候选窗的视觉配置和 UI 资源缓存。
///
/// 内部 `RefCell`/`Cell` 缓存允许渲染辅助方法通过共享引用复用 COM 对象；因此
/// 实例只应在创建它的 UI STA 上串行访问。`refresh` 会使外观相关缓存失效，
/// 不销毁由调用方持有的 XAML 控件或事件撤销句柄。
pub struct CandidateTheme {
    /// 当前主题的字体、颜色配置及共享告警缓冲区。
    config: super::config::ThemeConfig,
    /// 按 RGBA 键缓存的纯色画刷，避免重复创建 WinRT 画刷对象。
    brushes: std::cell::RefCell<Vec<([u8; 4], SolidColorBrush)>>,
    /// 当前系统/配置合成的调色板；外观刷新后清空。
    palette: std::cell::Cell<Option<Palette>>,
    /// 已创建的候选字体族对象；外观刷新后清空。
    font: std::cell::RefCell<Option<FontFamily>>,
    /// 已创建的图标字体族对象；外观刷新后清空。
    icon_font: std::cell::RefCell<Option<FontFamily>>,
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

    /// 创建具有空 UI 资源缓存的主题状态。
    pub fn new(config: super::config::ThemeConfig) -> Self {
        Self {
            config,
            brushes: Default::default(),
            palette: Default::default(),
            font: Default::default(),
            icon_font: Default::default(),
        }
    }

    /// 使画刷、配色和字体缓存失效，供系统外观变化后重新读取并建立资源。
    pub fn refresh(&mut self) {
        self.brushes.get_mut().clear();
        self.palette.set(None);
        *self.font.get_mut() = None;
        *self.icon_font.get_mut() = None;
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

    /// 在宿主仍隐藏时准备共享视觉属性并验证必需字体与画刷。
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
        self.candidate_font()?;
        self.cached_icon_font()?;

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
        mode_indicator
            .label
            .SetFontFamily(&self.candidate_font()?)?;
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
        Ok(())
    }

    /// 根据快照重建候选项与快捷操作，并将交互事件登记到调用方的撤销列表。
    ///
    /// 调用前应先撤销该列表中旧视觉树的回调；上层应仅在内容或透明设置变化时调用。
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
        events: &crate::theme_api::EventSink,
        revokers: &mut Vec<windows_core::EventRevoker>,
        use_host_backdrop: bool,
    ) -> windows_core::Result<()> {
        self.prepare(
            root,
            candidate_panel,
            rows,
            quick_action_panel,
            quick_actions,
            mode_indicator,
            use_host_backdrop,
        )?;
        let palette = self.current_palette();
        let foreground = self.brush(palette.foreground)?;
        let secondary_foreground = self.brush(palette.secondary_foreground())?;
        let disabled_foreground =
            self.brush(scale_alpha(palette.foreground, DISABLED_TEXT_ALPHA))?;
        let pressed_foreground = self.brush(scale_alpha(palette.foreground, PRESSED_TEXT_ALPHA))?;
        let accent = self.brush(palette.accent)?;
        let divider_stroke = self.brush(palette.divider_stroke())?;
        let selection_background = self.brush(palette.selection_fill())?;
        let hover_background = self.brush(palette.hover_fill())?;
        let selected_hover_background = self.brush(palette.selected_hover_fill())?;
        let pressed_background = self.brush(palette.pressed_fill())?;
        let transparent = self.brush(TRANSPARENT)?;
        let icon_font = self.cached_icon_font()?;

        let children = rows.Children()?;
        children.Clear()?;
        let action_children = quick_actions.Children()?;
        action_children.Clear()?;
        if let Some(indicator) = &snapshot.mode_indicator {
            let side = self.config.font_size * MODE_INDICATOR_SCALE + MODE_INDICATOR_PADDING;
            root.SetMinWidth(0.0)?;
            root.SetWidth(side)?;
            root.SetHeight(side)?;
            candidate_panel.SetVisibility(Visibility::Collapsed)?;
            mode_indicator.panel.SetVisibility(Visibility::Visible)?;
            mode_indicator
                .label
                .SetText(&HSTRING::from(if indicator.ascii_mode {
                    "英"
                } else {
                    "中"
                }))?;
            return Ok(());
        }
        root.SetWidth(f64::NAN)?;
        root.SetHeight(f64::NAN)?;
        root.SetMinWidth(PANEL_MIN_WIDTH)?;
        candidate_panel.SetVisibility(Visibility::Visible)?;
        mode_indicator.panel.SetVisibility(Visibility::Collapsed)?;
        quick_action_panel.SetVisibility(Visibility::Visible)?;

        append_action(
            quick_actions,
            &icon_font,
            GLYPH_PAGE_PREVIOUS,
            PAGE_ICON_SIZE,
            PAGE_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            snapshot.can_page_previous,
            UiAction::NavigatePrevious,
            events,
            &foreground,
            &disabled_foreground,
            &hover_background,
            &pressed_background,
            &pressed_foreground,
            &transparent,
            revokers,
        )?;
        append_action(
            quick_actions,
            &icon_font,
            GLYPH_PAGE_NEXT,
            PAGE_ICON_SIZE,
            PAGE_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            snapshot.can_page_next,
            UiAction::NavigateNext,
            events,
            &foreground,
            &disabled_foreground,
            &hover_background,
            &pressed_background,
            &pressed_foreground,
            &transparent,
            revokers,
        )?;
        let divider = Border::new()?;
        divider.SetWidth(DIVIDER_WIDTH)?;
        divider.SetHeight(DIVIDER_HEIGHT)?;
        divider.SetMargin(thickness(DIVIDER_MARGIN_X, 0.0, DIVIDER_MARGIN_X, 0.0))?;
        divider.SetVerticalAlignment(VerticalAlignment::Center)?;
        divider.SetBackground(&divider_stroke)?;
        action_children.Append(&divider)?;
        append_action(
            quick_actions,
            &icon_font,
            emoji_glyph_for_version(OsVersion::current()),
            EMOJI_ICON_SIZE,
            EMOJI_BUTTON_WIDTH,
            ACTION_BUTTON_HEIGHT,
            true,
            UiAction::OpenEmojiPanel,
            events,
            &foreground,
            &disabled_foreground,
            &hover_background,
            &pressed_background,
            &pressed_foreground,
            &transparent,
            revokers,
        )?;

        let candidate_font = self.candidate_font()?;
        let secondary_font_size = (self.config.font_size * SECONDARY_FONT_RATIO)
            .round()
            .max(SECONDARY_MIN_FONT_SIZE);
        let indicator_rest_height = (self.config.font_size * INDICATOR_HEIGHT_RATIO)
            .clamp(INDICATOR_MIN_HEIGHT, INDICATOR_MAX_HEIGHT);
        let indicator_pressed_height = (indicator_rest_height * INDICATOR_PRESSED_RATIO)
            .round()
            .max(INDICATOR_PRESSED_MIN_HEIGHT);

        for (index, candidate) in snapshot.items.iter().enumerate() {
            let item_index = index as u32;
            let selected = item_index == snapshot.selected_index;
            let base_background = if selected {
                &selection_background
            } else {
                &transparent
            };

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
            row.SetBackground(base_background)?;

            let container = Grid::new()?;
            let container_children = container.Children()?;

            let indicator = Border::new()?;
            indicator.SetWidth(INDICATOR_WIDTH)?;
            indicator.SetHeight(indicator_rest_height)?;
            indicator.SetMargin(thickness(INDICATOR_MARGIN_LEFT, 0.0, 0.0, 0.0))?;
            indicator.SetCornerRadius(corner_radius(INDICATOR_CORNER_RADIUS))?;
            indicator.SetHorizontalAlignment(HorizontalAlignment::Left)?;
            indicator.SetVerticalAlignment(VerticalAlignment::Center)?;
            indicator.SetBackground(if selected { &accent } else { &transparent })?;

            let line = StackPanel::new()?;
            line.SetOrientation(Orientation::Horizontal)?;
            line.SetVerticalAlignment(VerticalAlignment::Center)?;
            line.SetMargin(thickness(ITEM_CONTENT_LEFT, 0.0, ITEM_CONTENT_RIGHT, 0.0))?;
            line.SetSpacing(0.0)?;
            let line_children = line.Children()?;

            let ordinal = TextBlock::new()?;
            ordinal.SetFontFamily(&candidate_font)?;
            ordinal.SetFontSize(secondary_font_size)?;
            ordinal.SetVerticalAlignment(VerticalAlignment::Center)?;
            ordinal.SetText(&HSTRING::from((index + 1).to_string()))?;
            ordinal.SetMargin(thickness(0.0, 0.0, ORDINAL_GAP, 0.0))?;
            ordinal.SetForeground(if candidate.enabled {
                &secondary_foreground
            } else {
                &disabled_foreground
            })?;

            let text = TextBlock::new()?;
            text.SetFontFamily(&candidate_font)?;
            text.SetFontSize(self.config.font_size)?;
            text.SetVerticalAlignment(VerticalAlignment::Center)?;
            text.SetText(&HSTRING::from(&candidate.primary_text))?;
            text.SetForeground(if candidate.enabled {
                &foreground
            } else {
                &disabled_foreground
            })?;

            line_children.Append(&ordinal)?;
            line_children.Append(&text)?;

            let comment = if !candidate.secondary_text.is_empty() {
                let block = TextBlock::new()?;
                block.SetFontFamily(&candidate_font)?;
                block.SetFontSize(secondary_font_size)?;
                block.SetVerticalAlignment(VerticalAlignment::Center)?;
                block.SetText(&HSTRING::from(&candidate.secondary_text))?;
                block.SetMargin(thickness(COMMENT_GAP, 0.0, 0.0, 0.0))?;
                block.SetForeground(if candidate.enabled {
                    &secondary_foreground
                } else {
                    &disabled_foreground
                })?;
                line_children.Append(&block)?;
                Some(block)
            } else {
                None
            };

            container_children.Append(&indicator)?;
            container_children.Append(&line)?;
            row.SetChild(&container)?;

            if candidate.enabled {
                let hover_row = row.clone();
                let hover_brush = if selected {
                    selected_hover_background.clone()
                } else {
                    hover_background.clone()
                };
                revokers.push(row.PointerEntered(move |_, _| {
                    let _ = hover_row.SetBackground(&hover_brush);
                })?);

                let restore_row = row.clone();
                let restore_brush = base_background.clone();
                let restore_text = text.clone();
                let restore_ordinal = ordinal.clone();
                let restore_comment = comment.clone();
                let restore_indicator = indicator.clone();
                let restore_text_brush = foreground.clone();
                let restore_secondary_brush = secondary_foreground.clone();
                revokers.push(row.PointerExited(move |_, _| {
                    let _ = restore_row.SetBackground(&restore_brush);
                    let _ = restore_text.SetForeground(&restore_text_brush);
                    let _ = restore_ordinal.SetForeground(&restore_secondary_brush);
                    if let Some(block) = &restore_comment {
                        let _ = block.SetForeground(&restore_secondary_brush);
                    }
                    let _ = restore_indicator.SetHeight(indicator_rest_height);
                })?);

                let pressed_row = row.clone();
                let pressed_text = text.clone();
                let pressed_ordinal = ordinal.clone();
                let pressed_comment = comment.clone();
                let pressed_indicator = indicator.clone();
                let pressed_brush = pressed_background.clone();
                let pressed_text_brush = pressed_foreground.clone();
                revokers.push(row.PointerPressed(move |_, _| {
                    let _ = pressed_row.SetBackground(&pressed_brush);
                    let _ = pressed_text.SetForeground(&pressed_text_brush);
                    let _ = pressed_ordinal.SetForeground(&pressed_text_brush);
                    if let Some(block) = &pressed_comment {
                        let _ = block.SetForeground(&pressed_text_brush);
                    }
                    let _ = pressed_indicator.SetHeight(indicator_pressed_height);
                })?);

                let released_row = row.clone();
                let released_text = text.clone();
                let released_ordinal = ordinal.clone();
                let released_comment = comment.clone();
                let released_indicator = indicator.clone();
                let released_row_brush = base_background.clone();
                let released_text_brush = foreground.clone();
                let released_secondary_brush = secondary_foreground.clone();
                revokers.push(row.PointerReleased(move |_, _| {
                    let _ = released_row.SetBackground(&released_row_brush);
                    let _ = released_text.SetForeground(&released_text_brush);
                    let _ = released_ordinal.SetForeground(&released_secondary_brush);
                    if let Some(block) = &released_comment {
                        let _ = block.SetForeground(&released_secondary_brush);
                    }
                    let _ = released_indicator.SetHeight(indicator_rest_height);
                })?);

                let event_sender = events.clone();
                revokers.push(row.Tapped(move |_, _| {
                    event_sender.send(UiAction::ItemInvoked(item_index));
                })?);
            }
            children.Append(&row)?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
/// 创建一个快捷操作控件，并仅在启用时注册悬停、按压、释放和点击回调。
fn append_action(
    actions: &StackPanel,
    icon_font: &FontFamily,
    label: &str,
    font_size: f64,
    min_width: f64,
    min_height: f64,
    enabled: bool,
    action: UiAction,
    events: &crate::theme_api::EventSink,
    foreground: &SolidColorBrush,
    disabled_foreground: &SolidColorBrush,
    hover_background: &SolidColorBrush,
    pressed_background: &SolidColorBrush,
    pressed_foreground: &SolidColorBrush,
    transparent: &SolidColorBrush,
    revokers: &mut Vec<windows_core::EventRevoker>,
) -> windows_core::Result<()> {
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
    if enabled {
        let hover_item = item.clone();
        let hover_brush = hover_background.clone();
        revokers.push(item.PointerEntered(move |_, _| {
            let _ = hover_item.SetBackground(&hover_brush);
        })?);
        let leave_item = item.clone();
        let leave_text = text.clone();
        let leave_foreground = foreground.clone();
        let leave_background = transparent.clone();
        revokers.push(item.PointerExited(move |_, _| {
            let _ = leave_item.SetBackground(&leave_background);
            let _ = leave_text.SetForeground(&leave_foreground);
        })?);
        let pressed_item = item.clone();
        let pressed_text = text.clone();
        let pressed_background = pressed_background.clone();
        let pressed_foreground = pressed_foreground.clone();
        revokers.push(item.PointerPressed(move |_, _| {
            let _ = pressed_item.SetBackground(&pressed_background);
            let _ = pressed_text.SetForeground(&pressed_foreground);
        })?);
        let released_item = item.clone();
        let released_text = text.clone();
        let released_foreground = foreground.clone();
        let released_background = transparent.clone();
        revokers.push(item.PointerReleased(move |_, _| {
            let _ = released_item.SetBackground(&released_background);
            let _ = released_text.SetForeground(&released_foreground);
        })?);
        let event_sender = events.clone();
        revokers.push(item.Tapped(move |_, _| {
            event_sender.send(action);
        })?);
    }
    actions.Children()?.Append(&item)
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
