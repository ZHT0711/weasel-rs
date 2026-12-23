//! 管理待写入宿主的文本、待补发按键以及当前显示的 `preedit` 顺序，对应 `HostText.tla`。

use alloc::collections::VecDeque;
use core::time::Duration;

use super::{Preedit, Text, Time};

/// 单条待输出项等待宿主接受的超时上限。
pub const OUTPUT_TIMEOUT: Duration = Duration::from_secs(1);

/// 供宿主在单次编辑事务中执行的文本替换：存在 `composition` 时整体替换组合范围，否则在光标处插入。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit<Text, Preedit> {
    /// 写入正文的提交文本，可能为空。
    pub text: Text,
    /// 紧随 `text` 之后显示的预编辑（preedit）内容；`None` 表示结束组合状态。
    pub preedit: Option<Preedit>,
}

#[derive(Clone, Debug)]
pub(super) enum Item<Key, Text> {
    /// `keeps_shown` 为 `true` 表示该文本包含宿主中已显示的 `preedit` 原始输入；若超时被丢弃，仍应保留已显示内容。
    Text {
        text: Text,
        keeps_shown: bool,
    },
    Key(Key),
    /// 已补发给系统、尚未回流到 TIP 的按键。它会阻塞队列中后续的输出项，以保证输入顺序不乱。
    Sent {
        id: u16,
    },
}

#[derive(Clone, Debug)]
struct Waiting<Key, Text> {
    item: Item<Key, Text>,
    since: Time,
}

/// 记录宿主中已显示的 `preedit` 在组合状态结束后的处置方式，不受后续新组合状态影响。
#[derive(Clone, Copy, Debug, PartialEq)]
enum Residue {
    /// 原始输入已合并进待写入队列的文本中。
    Queued,
    Leave,
    Clear,
}

#[derive(Clone, Debug)]
pub(super) struct Outputs<Key, Text, Preedit> {
    waiting: VecDeque<Waiting<Key, Text>>,
    /// 宿主当前正在显示的 `preedit`。
    shown: Option<Preedit>,
    residue: Option<Residue>,
    last_sent: u16,
}

impl<Key, Text, Preedit> Default for Outputs<Key, Text, Preedit> {
    fn default() -> Self {
        Self {
            waiting: VecDeque::new(),
            shown: None,
            residue: None,
            last_sent: 0,
        }
    }
}

impl<Key, Content, Shown> Outputs<Key, Content, Shown>
where
    Content: Text,
    Shown: Preedit<Text = Content>,
{
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn push(&mut self, item: Item<Key, Content>, now: Time) {
        self.waiting.push_back(Waiting { item, since: now });
    }

    /// 判断宿主中当前显示的内容是否需要通过编辑事务更新；`preedit` 为状态机期望显示的最新预编辑。
    pub fn needs_edit(&self, preedit: Option<&Shown>) -> bool {
        if self.residue.is_some() {
            return true;
        }
        match self.waiting.front().map(|front| &front.item) {
            Some(Item::Text { .. }) => true,
            // 新的 preedit 必须等队首按键补发完成后再显示，但旧的 preedit 需要先清除
            Some(Item::Key(_) | Item::Sent { .. }) => {
                self.shown.is_some() && self.shown.as_ref() != preedit
            }
            None => self.shown.as_ref() != preedit,
        }
    }

    /// 组合状态结束，且已显示的 `preedit` 已被上屏或取消，后续编辑时应清除。
    pub fn discard_shown(&mut self) {
        self.settle_shown(Residue::Clear);
    }

    /// 组合状态结束，需要将已显示的 `preedit` 转为原始输入保留下来；`text` 中已包含这部分原始输入。
    pub fn keep_shown(&mut self, text: Content, now: Time) {
        self.settle_shown(Residue::Queued);
        self.push(
            Item::Text {
                text,
                keeps_shown: true,
            },
            now,
        );
    }

    fn settle_shown(&mut self, residue: Residue) {
        if self.shown.is_some() {
            self.residue.get_or_insert(residue);
        }
    }

    /// 宿主批准编辑事务后调用，取出当前可连续写入的文本与目标 `preedit`，并视为已写入。
    pub fn edit(&mut self, preedit: Option<&Shown>) -> Option<Edit<Content, Shown>> {
        if !self.needs_edit(preedit) {
            return None;
        }
        let text = self.take_text();
        self.shown = preedit.filter(|_| self.waiting.is_empty()).cloned();
        Some(Edit {
            text,
            preedit: self.shown.clone(),
        })
    }

    /// 离开当前输入位置时调用，返回应留在原组合范围内的文本；若宿主当前没有 `composition`，未写入的文本直接丢弃。
    pub fn finish(&mut self, stay: Option<Content>) -> Option<Content> {
        let mut text = self.take_text();
        // 队列前部还有未送达的按键时，不能把后续文本提前保留到原位置
        if self.waiting.is_empty() {
            text.extend(stay);
        }
        self.waiting.clear();
        self.shown.take().map(|_| text)
    }

    /// 当无需先执行文本编辑且队首为待补发按键时，为其分配跟踪 ID 并返回给调用方补发。
    pub fn send(&mut self, preedit: Option<&Shown>) -> Option<(u16, Key)>
    where
        Key: Clone,
    {
        if self.needs_edit(preedit) {
            return None;
        }
        let front = self.waiting.front_mut()?;
        let Item::Key(key) = &front.item else {
            return None;
        };
        let key = key.clone();
        self.last_sent = self.last_sent.checked_add(1).unwrap_or(1);
        let id = self.last_sent;
        front.item = Item::Sent { id };
        Some((id, key))
    }

    /// 补发出去的按键回流到 TIP 时调用；返回该 `id` 是否与当前队首等待的按键匹配。
    pub fn returned(&mut self, id: u16) -> bool {
        self.waiting
            .pop_front_if(|front| matches!(front.item, Item::Sent { id: sent } if sent == id))
            .is_some()
    }

    /// 队列中仅剩最后一个刚入队的待补发按键时将其取出，改由宿主原生处理。
    pub fn take_back_key(&mut self) -> Option<Key> {
        if self.waiting.len() != 1 {
            return None;
        }
        match self
            .waiting
            .pop_front_if(|front| matches!(front.item, Item::Key(_)))?
            .item
        {
            Item::Key(key) => Some(key),
            Item::Text { .. } | Item::Sent { .. } => None,
        }
    }

    pub fn retain_keys(&mut self, mut keep: impl FnMut(&Key) -> bool) {
        self.waiting.retain(|waiting| match &waiting.item {
            Item::Key(key) => keep(key),
            Item::Text { .. } | Item::Sent { .. } => true,
        });
    }

    pub fn deadline(&self) -> Option<Time> {
        self.waiting
            .front()
            .map(|front| front.since.saturating_add(OUTPUT_TIMEOUT))
    }

    /// 丢弃所有已超过 [`OUTPUT_TIMEOUT`] 的队首输出项，返回其中是否包含被丢弃的文本。
    pub fn expire(&mut self, now: Time) -> bool {
        let mut refused = false;
        while self.deadline().is_some_and(|deadline| deadline <= now) {
            let Some(expired) = self.waiting.pop_front() else {
                break;
            };
            let Item::Text { keeps_shown, .. } = expired.item else {
                continue;
            };
            refused = true;
            // 超时文本不再提交，也不能改写为其他内容；后续仅处理宿主中原本已显示的 preedit
            if keeps_shown && self.residue == Some(Residue::Queued) {
                self.residue = Some(Residue::Leave);
            }
        }
        refused
    }

    fn take_text(&mut self) -> Content {
        let mut text = match (self.residue.take(), &self.shown) {
            (Some(Residue::Leave), Some(shown)) => shown.raw(),
            _ => Content::default(),
        };
        while let Some(Waiting {
            item: Item::Text { text: next, .. },
            ..
        }) = self
            .waiting
            .pop_front_if(|front| matches!(front.item, Item::Text { .. }))
        {
            text.extend(Some(next));
        }
        text
    }
}
