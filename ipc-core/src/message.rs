//! TIP 与 Server 之间交换的协议消息，各字段的线上格式定义见 `common/proto/input.proto`。
//!
//! 状态机只透传以下业务数据而不解析其内容，因此统一抽象为泛型参数：
//!
//! - `SessionId`：Server 分配的会话 ID。
//! - `Action`：发往输入法引擎的动作，如按键、点击候选、切换模式。
//! - `Mode`：输入法模式（如中英文状态），由引擎维护。
//! - `Output`：引擎处理输入后返回的结果，如 `commit` 文本与更新后的 `preedit`。
//! - `Composition`：当前的组合状态，仅在 `Probe` 核对时用于比较两端视图是否一致。

/// 允许同时处于未确认状态的输入数量上限，决定了两端各输入和回复队列的容量。
pub const WINDOW: usize = 32;

/// 输入序号（seq），由 TIP 实例单调递增分配；即使重建会话也不会重置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Seq(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToServer<SessionId, Action, Mode> {
    Attach(Attach<SessionId, Mode>),
    Input(Input<Action>),
    /// 没有输入消息可捎带 [`Progress`] 时，单独同步 TIP 的当前进度。
    Sync(Progress),
    /// 请求核对两端状态。与输入按同一顺序排队，因此返回的 [`Snapshot`] 反映处理到该位置时的状态。
    Probe(ProbeId),
}

/// 单个连接内递增分配的 `Probe` 请求 ID。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProbeId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToTip<SessionId, Output, Composition, Mode> {
    Attached {
        session: SessionId,
        position: Position<Mode>,
        /// 对端 Server 是否支持 [`ToServer::Probe`]（旧版 Server 不支持）。
        probes: bool,
    },
    /// Server 会话数已满或无法创建新会话，拒绝本次 `Attach`。
    Refused,
    Update(Update<Output, Mode>),
    /// 对 [`ToServer::Sync`] 的确认回复。
    Synced(Position<Mode>),
    /// 对 [`ToServer::Probe`] 的状态快照回复。
    Probed(Snapshot<SessionId, Composition, Mode>),
    /// 通知 TIP 当前连接上的请求仍在排队或执行，连接并未卡死。
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attach<SessionId, Mode> {
    /// 要恢复的会话 ID；为 `None` 时请求新建会话。
    pub session: Option<SessionId>,
    pub progress: Progress,
    /// 仅在新建会话时生效的初始模式；为 `None` 时沿用 Server 默认模式。
    pub mode: Option<Mode>,
}

/// TIP 的最新进度状态。每条上行消息都会携带，因此个别消息丢失或合并不会导致进度不一致。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// 取消水位：序号小于等于该值的输入一律视为已取消。
    pub cancel: Seq,
    /// TIP 已应用结果的最后一个输入序号。
    pub applied: Seq,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input<Action> {
    pub seq: Seq,
    pub progress: Progress,
    pub action: Action,
}

/// 引擎处理完单条输入后的完整结果，重连后 Server 可直接按此重发未确认的回复。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update<Output, Mode> {
    pub seq: Seq,
    pub cancel: Seq,
    /// 为 `None` 表示该输入已被取消，引擎仅同步了模式和按键状态，不产生输出。
    pub result: Option<Outcome<Output>>,
    /// 发送该回复时引擎的最新模式，可能晚于处理该输入时的模式。
    pub mode: Mode,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome<Output> {
    pub output: Output,
    /// 标识当前候选列表版本号的输入序号（即最近一次改变候选列表的输入 `seq`）。
    pub candidates: Seq,
}

/// Server 端会话的处理进度，用于回复 `Attach` 与 `Sync`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position<Mode> {
    pub cancel: Seq,
    pub last: Seq,
    pub mode: Mode,
}

/// Server 处理到对应 `Probe` 时的会话状态快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot<SessionId, Composition, Mode> {
    pub probe: ProbeId,
    pub session: SessionId,
    pub position: Position<Mode>,
    /// 最近一次回报给 TIP 且未被取消的 `composition` 内容。
    pub composition: Option<Composition>,
    pub candidates: Seq,
}
