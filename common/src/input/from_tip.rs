//! TIP 发送给 Server 的 v2 输入协议消息转换。

use weasel_ipc_core::message::{Attach, Input, ProbeId, Progress, Seq};

use super::{
    Action, Mode, SessionId, TipId, ToServer, VERSION,
    proto::{self, ClientFrame, client_frame::Body, input::Event},
};

/// Server 从 TIP 接收并解码后的消息。
#[derive(Clone, Debug, PartialEq)]
pub enum FromTip {
    Protocol {
        message: ToServer,
        /// 仅在 Attach 消息中携带的 TIP 标识；非 Attach 消息或对端未提供有效标识时为 `None`。
        tip: Option<TipId>,
        /// 仅在 Sync 消息中携带的焦点状态；非 Sync 消息中为 `None`。
        focused: Option<bool>,
    },
    /// Attach 请求声明的版本范围不包含当前 Server 支持的协议版本。
    UnsupportedVersion,
    Layout(proto::Layout),
    Detach,
    Diagnostic(proto::Diagnostic),
    /// 无法识别的帧体（通常来自更高版本的 TIP），Server 应忽略该消息。
    Unknown,
}

/// 编码 `ClientFrame` 时附带的 TIP 侧元数据（如 Attach 时的 `TipId`、Sync 时的焦点状态）。
#[derive(Clone, Copy, Debug, Default)]
pub struct Sender {
    pub tip: Option<TipId>,
    pub focused: bool,
}

impl ClientFrame {
    pub fn new(message: ToServer, sender: Sender) -> Self {
        frame(match message {
            ToServer::Attach(attach) => Body::Attach(proto::Attach {
                min_version: VERSION,
                max_version: VERSION,
                session_id: attach.session.map_or_else(Vec::new, |id| id.0.to_vec()),
                progress: Some(attach.progress.into()),
                ascii_mode: attach.mode.map(Mode::is_ascii),
                tip_id: sender.tip.map_or_else(Vec::new, |id| id.0.to_vec()),
            }),
            ToServer::Input(input) => Body::Input(proto::Input {
                seq: input.seq.0,
                progress: Some(input.progress.into()),
                event: match input.action {
                    Action::Key(key) => Some(Event::Key(key)),
                    Action::Candidate(action) => Some(Event::CandidateAction(action)),
                    Action::SetMode(mode) => Some(Event::SetMode(proto::SetMode {
                        ascii_mode: mode.is_ascii(),
                    })),
                    Action::Unknown => None,
                },
            }),
            ToServer::Probe(ProbeId(id)) => Body::Probe(proto::Probe { id }),
            ToServer::Sync(progress) => Body::Sync(proto::Sync {
                progress: Some(progress.into()),
                focused: sender.focused,
            }),
        })
    }
}

pub fn layout(layout: proto::Layout) -> ClientFrame {
    frame(Body::Layout(layout))
}

pub fn detach() -> ClientFrame {
    frame(Body::Detach(proto::Detach {}))
}

pub fn diagnostic(diagnostic: proto::Diagnostic) -> ClientFrame {
    frame(Body::Diagnostic(diagnostic))
}

fn frame(body: Body) -> ClientFrame {
    ClientFrame { body: Some(body) }
}

impl From<ClientFrame> for FromTip {
    fn from(frame: ClientFrame) -> Self {
        match frame.body {
            Some(Body::Attach(attach)) => {
                if !(attach.min_version..=attach.max_version).contains(&VERSION) {
                    return Self::UnsupportedVersion;
                }
                Self::Protocol {
                    message: ToServer::Attach(Attach {
                        // 无效或空的 session_id 视为未指定会话，由 Server 创建新会话。
                        session: SessionId::from_wire(&attach.session_id),
                        progress: read_progress(attach.progress),
                        mode: attach.ascii_mode.map(Mode::from_ascii),
                    }),
                    tip: TipId::from_wire(&attach.tip_id),
                    focused: None,
                }
            }
            Some(Body::Input(input)) => Self::Protocol {
                message: ToServer::Input(Input {
                    seq: Seq(input.seq),
                    progress: read_progress(input.progress),
                    action: action(input.event),
                }),
                tip: None,
                focused: None,
            },
            Some(Body::Sync(sync)) => Self::Protocol {
                message: ToServer::Sync(read_progress(sync.progress)),
                tip: None,
                focused: Some(sync.focused),
            },
            Some(Body::Probe(probe)) => Self::Protocol {
                message: ToServer::Probe(ProbeId(probe.id)),
                tip: None,
                focused: None,
            },
            Some(Body::Layout(layout)) => Self::Layout(layout),
            Some(Body::Detach(_)) => Self::Detach,
            Some(Body::Diagnostic(diagnostic)) => Self::Diagnostic(diagnostic),
            None => Self::Unknown,
        }
    }
}

fn action(event: Option<Event>) -> Action {
    match event {
        Some(Event::Key(key)) => Action::Key(key),
        Some(Event::SetMode(set_mode)) => Action::SetMode(Mode::from_ascii(set_mode.ascii_mode)),
        Some(Event::CandidateAction(action)) if action.action.is_some() => {
            Action::Candidate(action)
        }
        Some(Event::CandidateAction(_)) | None => Action::Unknown,
    }
}

impl From<Progress> for proto::Progress {
    fn from(progress: Progress) -> Self {
        Self {
            cancel_seq: progress.cancel.0,
            applied_seq: progress.applied.0,
        }
    }
}

fn read_progress(progress: Option<proto::Progress>) -> Progress {
    let progress = progress.unwrap_or_default();
    Progress {
        cancel: Seq(progress.cancel_seq),
        applied: Seq(progress.applied_seq),
    }
}
