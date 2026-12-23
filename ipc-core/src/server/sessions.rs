//! Server 端会话集合：管理会话与连接的归属关系、断线后的租约保留以及会话数量上限。

use alloc::{vec, vec::Vec};
use core::{iter, time::Duration};

use super::{Engine, Session, Work};
use crate::message::{Attach, Snapshot, ToServer, ToTip};

/// 连接断开后，会话在 Server 端继续保留以等待 TIP 重连的租约时长。
pub const LEASE: Duration = Duration::from_secs(60);
pub const MAX_SESSIONS: usize = 256;

/// 以调用方选定起点为准的单调时间戳。
type Time = Duration;

type Replies<SessionId, Ime> = Vec<ToTipFrom<SessionId, Ime>>;

type ToTipFrom<SessionId, Ime> =
    ToTip<SessionId, <Ime as Engine>::Output, <Ime as Engine>::Composition, <Ime as Engine>::Mode>;

/// `Connection` 为调用方按连接建立顺序单调递增分配的 ID，不能复用。
pub struct Sessions<Connection, SessionId, Ime: Engine> {
    entries: Vec<Entry<Connection, SessionId, Ime>>,
}

struct Entry<Connection, SessionId, Ime: Engine> {
    id: SessionId,
    session: Session<Ime::Output>,
    engine: Ime,
    /// 最近一次持有该会话的连接 ID（该连接可能已断开）。
    connection: Connection,
    /// 连接断开的时刻，租约从此时刻起开始计时。
    disconnected: Option<Time>,
}

impl<Connection, SessionId, Ime: Engine> Default for Sessions<Connection, SessionId, Ime> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<Connection, SessionId, Ime> Sessions<Connection, SessionId, Ime>
where
    Connection: Ord,
    SessionId: Clone + Eq,
    Ime: Engine<Output: Clone>,
{
    /// 处理单条调度工作项，并返回需要发回同一连接的回复列表。
    ///
    /// `open` 用于在新建会话时分配随机的会话 ID 和引擎实例；返回 `None` 表示当前无法创建会话。
    /// 如果连接尚未绑定会话，或原会话已被更新的连接接管，非 `Attach` 消息一律忽略。
    pub fn receive(
        &mut self,
        connection: Connection,
        work: Work<SessionId, Ime::Action, Ime::Mode>,
        now: Time,
        open: impl FnOnce() -> Option<(SessionId, Ime)>,
    ) -> Replies<SessionId, Ime> {
        match work {
            Work::Message(message) => match (self.owned_by(&connection), message) {
                (Some(entry), message) => entry.receive(message),
                (None, ToServer::Attach(attach)) => self.attach(connection, attach, open),
                (None, _) => Vec::new(),
            },
            Work::Disconnected => {
                if let Some(entry) = self.owned_by(&connection) {
                    entry.disconnected = Some(now);
                }
                Vec::new()
            }
            Work::Detached => {
                self.entries.retain(|entry| !entry.is_owned_by(&connection));
                Vec::new()
            }
        }
    }

    /// 获取指定连接当前持有的会话及其引擎实例。
    pub fn get_mut(
        &mut self,
        connection: &Connection,
    ) -> Option<(&Session<Ime::Output>, &mut Ime)> {
        self.owned_by(connection)
            .map(|entry| (&entry.session, &mut entry.engine))
    }

    /// 清理所有租约已到期的离线会话，返回下一次需要检查过期的最早时刻。
    pub fn expire(&mut self, now: Time) -> Option<Time> {
        self.entries
            .retain(|entry| entry.lease_end().is_none_or(|end| end > now));
        self.lease_ends().min()
    }

    fn attach(
        &mut self,
        connection: Connection,
        attach: Attach<SessionId, Ime::Mode>,
        open: impl FnOnce() -> Option<(SessionId, Ime)>,
    ) -> Replies<SessionId, Ime> {
        let known = self
            .entries
            .iter_mut()
            .find(|entry| attach.session.as_ref() == Some(&entry.id));
        if let Some(entry) = known {
            if connection < entry.connection {
                return Vec::new();
            }
            entry.connection = connection;
            entry.disconnected = None;
            let updates = entry.session.resume(&mut entry.engine, attach.progress);
            return iter::once(entry.attached())
                .chain(updates.into_iter().map(ToTip::Update))
                .collect();
        }

        if self.entries.len() >= MAX_SESSIONS && !self.evict() {
            return vec![ToTip::Refused];
        }
        let Some((id, mut engine)) = open() else {
            return vec![ToTip::Refused];
        };
        let entry = Entry {
            id,
            session: Session::new(&mut engine, attach.progress, attach.mode),
            engine,
            connection,
            disconnected: None,
        };
        let attached = entry.attached();
        self.entries.push(entry);
        vec![attached]
    }

    /// 淘汰断线时间最久的一个会话以腾出容量；若所有会话都处于在线状态则返回 `false`。
    fn evict(&mut self) -> bool {
        let Some(oldest) = self.lease_ends().min() else {
            return false;
        };
        let index = self
            .entries
            .iter()
            .position(|entry| entry.lease_end() == Some(oldest));
        index.map(|index| self.entries.swap_remove(index)).is_some()
    }

    fn owned_by(
        &mut self,
        connection: &Connection,
    ) -> Option<&mut Entry<Connection, SessionId, Ime>> {
        self.entries
            .iter_mut()
            .find(|entry| entry.is_owned_by(connection))
    }

    fn lease_ends(&self) -> impl Iterator<Item = Time> {
        self.entries.iter().filter_map(Entry::lease_end)
    }
}

impl<Connection, SessionId, Ime: Engine> Entry<Connection, SessionId, Ime> {
    fn is_owned_by(&self, connection: &Connection) -> bool
    where
        Connection: Eq,
    {
        self.disconnected.is_none() && self.connection == *connection
    }

    fn lease_end(&self) -> Option<Time> {
        self.disconnected.map(|since| since.saturating_add(LEASE))
    }
}

impl<Connection, SessionId, Ime> Entry<Connection, SessionId, Ime>
where
    SessionId: Clone,
    Ime: Engine<Output: Clone>,
{
    fn receive(
        &mut self,
        message: ToServer<SessionId, Ime::Action, Ime::Mode>,
    ) -> Replies<SessionId, Ime> {
        match message {
            ToServer::Attach(_) => Vec::new(), // 每条连接只允许 Attach 一次，重复 Attach 直接忽略
            ToServer::Input(input) => self
                .session
                .input(&mut self.engine, input)
                .map(ToTip::Update)
                .into_iter()
                .collect(),
            ToServer::Sync(progress) => {
                vec![ToTip::Synced(self.session.sync(&mut self.engine, progress))]
            }
            ToServer::Probe(probe) => vec![ToTip::Probed(Snapshot {
                probe,
                session: self.id.clone(),
                position: self.session.position(&self.engine),
                composition: self.engine.composition(),
                candidates: self.session.candidates(),
            })],
        }
    }

    fn attached(&self) -> ToTipFrom<SessionId, Ime> {
        ToTip::Attached {
            session: self.id.clone(),
            position: self.session.position(&self.engine),
            probes: true,
        }
    }
}
