//! 候选窗滚轮翻页的增量累加与方向转换工具。
//!
//! 支持标准刻度滚轮与高精度触控板/滚轮的亚刻度累加：向上滚（正增量）映射为
//! [`UiAction::NavigatePrevious`]，向下滚（负增量）映射为 [`UiAction::NavigateNext`]。

use crate::theme_api::UiAction;

/// Windows 标准滚轮单刻度增量（等同于 Win32 `WHEEL_DELTA`）。
pub const WHEEL_DELTA: i32 = 120;

/// 滚轮增量累加器，用于将连续滚轮事件折叠为离散翻页步数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WheelAccumulator {
    remainder: i32,
}

impl WheelAccumulator {
    /// 累加一次垂直滚轮增量，返回本次触发的翻页动作与步数。
    ///
    /// 正增量对应向上滚（上一页），负增量对应向下滚（下一页）。
    /// 当滚动方向反转时清空未满一刻度的残留余量，避免反向滚动产生迟滞。
    pub fn push(&mut self, delta: i32) -> Option<(UiAction, usize)> {
        if delta == 0 {
            return None;
        }
        if (self.remainder > 0 && delta < 0) || (self.remainder < 0 && delta > 0) {
            self.remainder = 0;
        }
        let total = self.remainder.saturating_add(delta);
        let steps = total / WHEEL_DELTA;
        self.remainder = total % WHEEL_DELTA;
        if steps > 0 {
            Some((UiAction::NavigatePrevious, steps as usize))
        } else if steps < 0 {
            Some((UiAction::NavigateNext, steps.unsigned_abs() as usize))
        } else {
            None
        }
    }

    /// 重置未满一刻度的残留余量，通常在候选窗隐藏或内容清空时调用。
    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}

/// 从 Win32 `WM_MOUSEWHEEL` 的 `WPARAM` 高 16 位提取有符号滚轮增量。
pub fn wparam_wheel_delta(wparam: usize) -> i32 {
    ((wparam >> 16) as u16 as i16) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_notches_map_up_to_previous_and_down_to_next() {
        let mut acc = WheelAccumulator::default();
        assert_eq!(acc.push(WHEEL_DELTA), Some((UiAction::NavigatePrevious, 1)));
        assert_eq!(acc.push(-WHEEL_DELTA), Some((UiAction::NavigateNext, 1)));
        assert_eq!(acc.push(0), None);
    }

    #[test]
    fn high_resolution_deltas_accumulate_across_events() {
        let mut acc = WheelAccumulator::default();
        assert_eq!(acc.push(40), None);
        assert_eq!(acc.push(40), None);
        assert_eq!(acc.push(40), Some((UiAction::NavigatePrevious, 1)));
        assert_eq!(acc.push(-50), None);
        assert_eq!(acc.push(-70), Some((UiAction::NavigateNext, 1)));
    }

    #[test]
    fn multi_notch_delta_reports_multiple_steps_and_keeps_remainder() {
        let mut acc = WheelAccumulator::default();
        assert_eq!(acc.push(280), Some((UiAction::NavigatePrevious, 2)));
        assert_eq!(acc.push(80), Some((UiAction::NavigatePrevious, 1)));
    }

    #[test]
    fn direction_reversal_discards_partial_remainder() {
        let mut acc = WheelAccumulator::default();
        assert_eq!(acc.push(90), None);
        assert_eq!(acc.push(-120), Some((UiAction::NavigateNext, 1)));
        assert_eq!(acc.push(-60), None);
        assert_eq!(acc.push(60), None);
        assert_eq!(acc.push(60), Some((UiAction::NavigatePrevious, 1)));
    }

    #[test]
    fn reset_clears_accumulated_remainder() {
        let mut acc = WheelAccumulator::default();
        assert_eq!(acc.push(100), None);
        acc.reset();
        assert_eq!(acc.push(40), None);
    }

    #[test]
    fn wparam_wheel_delta_decodes_signed_high_word() {
        let up = ((120i16 as u16) as usize) << 16 | 0x0008;
        let down = ((-120i16 as u16) as usize) << 16 | 0x0001;
        assert_eq!(wparam_wheel_delta(up), 120);
        assert_eq!(wparam_wheel_delta(down), -120);
    }
}
