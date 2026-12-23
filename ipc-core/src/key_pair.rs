//! 宿主侧按键按下与释放的配对状态机，对应 `KeyPair.tla`。
//!
//! 用于保证只有宿主收到过按下事件（KeyDown）的按键，才会在释放（KeyUp）时放行给宿主，
//! 避免宿主出现卡键或孤立的释放事件。

use alloc::collections::BTreeMap;

/// 跟踪当前处于按下状态的按键是否曾放行给宿主，用于决定释放时是否同步放行。
#[derive(Clone, Debug)]
pub struct KeyPair<Key> {
    /// 记录各按键在本轮按下期间是否曾放行给宿主。
    held: BTreeMap<Key, bool>,
}

impl<Key> Default for KeyPair<Key> {
    fn default() -> Self {
        Self {
            held: BTreeMap::new(),
        }
    }
}

impl<Key: Ord> KeyPair<Key> {
    /// 记录一次按键按下或长按自动重复事件，以及本次事件是否已放行给宿主。
    pub fn down(&mut self, key: Key, passed: bool) {
        *self.held.entry(key).or_default() |= passed;
    }

    /// 结束该按键的按下状态，并返回是否应将释放事件放行给宿主。
    /// 如果未记录过对应的按下事件，宿主可能已经自行收到了按下事件，因此默认放行。
    #[must_use]
    pub fn up(&mut self, key: &Key) -> bool {
        self.held.remove(key).unwrap_or(true)
    }

    /// 清空所有按下记录。焦点离开当前输入框后，后续释放事件可能发生在其他窗口，不再配对。
    pub fn clear(&mut self) {
        self.held.clear();
    }
}
