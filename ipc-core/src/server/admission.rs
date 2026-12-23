//! Server 端的连接接入与槽位回收状态机，对应 `Admission.tla`：并发连接达到上限时，
//! 回收已失去焦点的空闲 TIP 连接以腾出槽位。
//!
//! 握手超时、等待槽位超时以及关闭连接的超时均由调用方计时。

use alloc::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// 正式连接槽位上限（包含正在关闭但尚未释放的连接）。
    pub open: usize,
    /// 处于握手、等待准入或丢弃中状态的连接槽位上限。
    pub pending: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision<Connection> {
    /// 准许该连接正式接入并开始收发消息。
    Admit(Connection),
    /// 立即关闭该连接；彻底关闭后必须调用 [`Admission::released`] 归还连接槽位。
    Close(Connection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Handshake,
    Waiting,
    Open,
    Closing,
    /// 未准入即被关闭，在彻底释放前仍占用待准入（`pending`）连接槽位。
    Dropping,
}

#[derive(Debug)]
struct Entry<TipId> {
    stage: Stage,
    tip: Option<TipId>,
    /// 最近一次活跃的逻辑序号，作为 LRU 回收的依据。
    used: u64,
}

/// `Connection` 必须按连接建立顺序单调递增分配，不能复用。
#[derive(Debug)]
pub struct Admission<Connection, TipId> {
    limits: Limits,
    entries: BTreeMap<Connection, Entry<TipId>>,
    uses: u64,
}

impl<Connection, TipId> Admission<Connection, TipId>
where
    Connection: Copy + Ord,
    TipId: PartialEq,
{
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            entries: BTreeMap::new(),
            uses: 0,
        }
    }

    /// 判断当前是否还有空闲的待准入（`pending`）连接槽位以接受新连接。
    pub fn has_room(&self) -> bool {
        self.count(|stage| matches!(stage, Stage::Handshake | Stage::Waiting | Stage::Dropping))
            < self.limits.pending
    }

    /// 登记一条刚建立的新连接，等待其发送 `Attach`。若没有空闲槽位则返回 `false`，调用方应直接关闭该连接。
    #[must_use]
    pub fn accept(&mut self, connection: Connection) -> bool {
        let has_room = self.has_room();
        if has_room {
            let entry = Entry {
                stage: Stage::Handshake,
                tip: None,
                used: 0,
            };
            self.entries.insert(connection, entry);
        }
        has_room
    }

    /// 收到合法的 `Attach` 后将连接转入等待准入状态。同一 `tip` 的旧连接将被淘汰；`None` 表示无法识别对端身份。
    pub fn request(&mut self, connection: Connection, tip: Option<TipId>) {
        if let Some(entry) = self.entries.get_mut(&connection)
            && entry.stage == Stage::Handshake
        {
            entry.stage = Stage::Waiting;
            entry.tip = tip;
        }
    }

    /// 刷新连接的最近活跃序号，使其在槽位回收时最后被选中。
    pub fn touch(&mut self, connection: Connection) {
        self.uses += 1;
        if let Some(entry) = self.entries.get_mut(&connection) {
            entry.used = self.uses;
        }
    }

    /// 标记连接进入关闭流程（对端断开或服务端主动断开）；其占用的连接槽位需待 [`Self::released`] 调用后才归还。
    pub fn close(&mut self, connection: Connection) {
        if let Some(entry) = self.entries.get_mut(&connection) {
            entry.stage = match entry.stage {
                Stage::Open | Stage::Closing => Stage::Closing,
                Stage::Handshake | Stage::Waiting | Stage::Dropping => Stage::Dropping,
            };
        }
    }

    /// 通知连接已彻底关闭并释放其占用的连接槽位。
    pub fn released(&mut self, connection: Connection) {
        self.entries.remove(&connection);
    }

    /// 推进并产出下一条接入或回收决策。每次状态变更后调用方都应循环调用，直到返回 `None`。
    ///
    /// `is_idle` 用于判断一条正式连接是否已失去焦点、不处于组合状态且没有未完成工作；
    /// 从查询状态到执行返回决策的过程必须在同一把锁内完成。
    pub fn next(&mut self, is_idle: impl Fn(Connection) -> bool) -> Option<Decision<Connection>> {
        if let Some(outdated) = self.outdated() {
            self.close(outdated);
            return Some(Decision::Close(outdated));
        }
        let applicant = self
            .at(Stage::Waiting)
            .map(|(connection, _)| connection)
            .next()?;
        let occupied = self.count(|stage| matches!(stage, Stage::Open | Stage::Closing));
        if occupied < self.limits.open {
            self.touch(applicant);
            self.entries.get_mut(&applicant)?.stage = Stage::Open;
            return Some(Decision::Admit(applicant));
        }
        // 已有连接正在关闭，等待其释放即可腾出正式槽位，暂不额外回收其他连接
        if self.at(Stage::Closing).next().is_some() {
            return None;
        }
        let (victim, _) = self
            .at(Stage::Open)
            .filter(|&(connection, _)| is_idle(connection))
            .min_by_key(|(_, entry)| entry.used)?;
        self.close(victim);
        Some(Decision::Close(victim))
    }

    /// 查找因同一 TIP 发起新连接而过时的连接（编号较小者）。
    fn outdated(&self) -> Option<Connection> {
        let holds = |stage| self.at(stage).filter(|(_, entry)| entry.tip.is_some());
        holds(Stage::Waiting).find_map(|(waiting, applicant)| {
            holds(Stage::Open)
                .find(|(_, open)| open.tip == applicant.tip)
                .map(|(open, _)| open.min(waiting))
        })
    }

    fn at(&self, stage: Stage) -> impl Iterator<Item = (Connection, &Entry<TipId>)> {
        self.entries
            .iter()
            .filter(move |(_, entry)| entry.stage == stage)
            .map(|(&connection, entry)| (connection, entry))
    }

    fn count(&self, which: impl Fn(Stage) -> bool) -> usize {
        self.entries
            .values()
            .filter(|entry| which(entry.stage))
            .count()
    }
}
