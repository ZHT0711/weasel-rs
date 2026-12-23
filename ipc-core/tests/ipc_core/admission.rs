//! 与 `Admission.tla` 对应的接入控制测试：多个 TIP 并发建连、切换焦点并静默断开；断言性质名沿用规约。

use std::collections::BTreeMap;

use proptest::{prelude::*, test_runner::TestCaseResult};
use weasel_ipc_core::server::{Admission, Decision, Limits};

use crate::support::config;

type Connection = usize;
type Tip = usize;

const TIPS: usize = 5;
const LIMITS: Limits = Limits {
    open: 3,
    pending: 3,
};
const PENDING: [Stage; 3] = [Stage::Handshake, Stage::Waiting, Stage::Dropping];
/// 收敛阶段的推进轮数上限；每轮推进所有 TIP 的待执行动作，足以保证聚焦 TIP 完成接入。
const ENOUGH: usize = 20;

#[derive(Clone, Copy, Debug)]
enum Step {
    Focus(Tip),
    /// 当前聚焦的 TIP 发起新连接。
    Connect,
    SendAttach(Tip),
    /// 已被替换的旧连接此时才送达迟到的 `Attach`。
    LateAttach,
    /// TIP 发送输入或仅同步当前焦点状态。
    Send {
        tip: Tip,
        composing: bool,
    },
    /// TIP 正常断开连接，Server 立即感知。
    Leave(Tip),
    /// TIP 静默放弃当前连接以准备重建，但 Server 尚未感知断线。
    Abandon(Tip),
    /// 引擎完成某条连接的全部待处理工作。以下三项均按 `nth` 从候选连接中取模选取。
    Work(usize),
    /// Server 检测到某条已被 TIP 放弃的旧连接已断开。
    Notice(usize),
    /// 连接彻底关闭释放槽位，或握手与等待阶段超时结束。
    Release(usize),
}

fn step() -> impl Strategy<Value = Step> {
    let tip = 0..TIPS;
    let nth = 0..8usize;
    prop_oneof![
        3 => tip.clone().prop_map(Step::Focus),
        6 => Just(Step::Connect),
        1 => Just(Step::LateAttach),
        4 => tip.clone().prop_map(Step::SendAttach),
        6 => (tip.clone(), any::<bool>())
            .prop_map(|(tip, composing)| Step::Send { tip, composing }),
        1 => tip.clone().prop_map(Step::Leave),
        2 => tip.prop_map(Step::Abandon),
        6 => nth.clone().prop_map(Step::Work),
        1 => nth.clone().prop_map(Step::Notice),
        3 => nth.prop_map(Step::Release),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Handshake,
    Waiting,
    Open,
    Closing,
    Dropping,
}

#[derive(Debug)]
struct Conn {
    tip: Tip,
    stage: Stage,
    focused: Option<bool>,
    composing: bool,
    work: bool,
}

struct World {
    admission: Admission<Connection, Tip>,
    conns: BTreeMap<Connection, Conn>,
    last: Connection,
    focus: Tip,
    current: [Option<Connection>; TIPS],
}

impl World {
    fn new() -> Self {
        Self {
            admission: Admission::new(LIMITS),
            conns: BTreeMap::new(),
            last: 0,
            focus: 0,
            current: [None; TIPS],
        }
    }

    fn step(&mut self, step: Step) -> TestCaseResult {
        match step {
            Step::Focus(tip) => self.focus = tip,
            Step::Connect => {
                let tip = self.focus;
                if self.current[tip].is_none() {
                    self.last += 1;
                    let has_room = self.count(&PENDING) < LIMITS.pending;
                    prop_assert_eq!(self.admission.has_room(), has_room);
                    prop_assert_eq!(self.admission.accept(self.last), has_room);
                    if has_room {
                        self.current[tip] = Some(self.last);
                        let conn = Conn {
                            tip,
                            stage: Stage::Handshake,
                            focused: None,
                            composing: false,
                            work: false,
                        };
                        self.conns.insert(self.last, conn);
                    }
                }
            }
            Step::SendAttach(tip) => {
                if let Some((id, _)) = self.conn_at(tip, Stage::Handshake) {
                    self.send_attach(id);
                }
            }
            Step::LateAttach => {
                let current = self.current;
                let is_late = |id: &Connection, conn: &Conn| {
                    conn.stage == Stage::Handshake && current[conn.tip] != Some(*id)
                };
                let late = self.conns.iter().find(|(id, conn)| is_late(id, conn));
                if let Some((&id, _)) = late {
                    self.send_attach(id);
                }
            }
            Step::Send { tip, composing } => {
                let focused = self.focus == tip;
                if let Some((id, conn)) = self.conn_at(tip, Stage::Open) {
                    conn.focused = Some(focused);
                    conn.composing = focused && composing;
                    conn.work = true;
                    self.admission.touch(id);
                }
            }
            Step::Leave(tip) => {
                if let Some((id, conn)) = self.conn_at(tip, Stage::Open) {
                    conn.stage = Stage::Closing;
                    self.admission.close(id);
                    self.current[tip] = None;
                }
            }
            Step::Abandon(tip) => self.current[tip] = None,
            Step::Work(nth) => {
                if let Some(id) = self.nth(nth, |conn| conn.stage == Stage::Open && conn.work) {
                    let conn = self.conns.get_mut(&id).unwrap();
                    conn.work = false;
                }
            }
            Step::Notice(nth) => {
                let current = self.current;
                if let Some(id) = self.nth(nth, |conn| conn.stage == Stage::Open)
                    && current[self.conns[&id].tip] != Some(id)
                {
                    self.conns.get_mut(&id).unwrap().stage = Stage::Closing;
                    self.admission.close(id);
                }
            }
            Step::Release(nth) => {
                if let Some(id) = self.nth(nth, |conn| conn.stage != Stage::Open) {
                    self.release(id);
                }
            }
        }
        self.decide()
    }

    fn send_attach(&mut self, id: Connection) {
        let conn = self.conns.get_mut(&id).unwrap();
        conn.stage = Stage::Waiting;
        self.admission.request(id, Some(conn.tip));
    }

    fn release(&mut self, id: Connection) {
        let conn = self.conns.remove(&id).unwrap();
        self.admission.released(id);
        if self.current[conn.tip] == Some(id) {
            self.current[conn.tip] = None;
        }
    }

    fn decide(&mut self) -> TestCaseResult {
        loop {
            let conns = &self.conns;
            let decision = self.admission.next(|id| is_idle(&conns[&id]));
            match decision {
                None => break,
                Some(Decision::Admit(id)) => {
                    let conn = self.conns.get_mut(&id).unwrap();
                    prop_assert_eq!(conn.stage, Stage::Waiting);
                    conn.stage = Stage::Open;
                    conn.work = true;
                }
                Some(Decision::Close(id)) => {
                    let conn = &self.conns[&id];
                    let is_outdated = self.conns.range(id + 1..).any(|(_, newer)| {
                        newer.tip == conn.tip && matches!(newer.stage, Stage::Waiting | Stage::Open)
                    });
                    let reclaimed = conn.stage == Stage::Open && is_idle(conn);
                    prop_assert!(is_outdated || reclaimed, "ReclaimOnlyIdle");
                    let conn = self.conns.get_mut(&id).unwrap();
                    conn.stage = match conn.stage {
                        Stage::Open => Stage::Closing,
                        _ => Stage::Dropping,
                    };
                }
            }
            self.check_safety()?;
        }
        self.check_safety()?;
        let is_waiting = self.count(&[Stage::Waiting]) > 0;
        let is_full = self.count(&[Stage::Open, Stage::Closing]) == LIMITS.open;
        let can_reclaim = self.count(&[Stage::Closing]) == 0 && self.conns.values().any(is_idle);
        prop_assert!(!is_waiting || is_full && !can_reclaim, "EventuallyAdmitted");
        Ok(())
    }

    fn check_safety(&self) -> TestCaseResult {
        let used = self.count(&[Stage::Open, Stage::Closing]);
        prop_assert!(used <= LIMITS.open, "CapacityBounded");
        prop_assert!(self.count(&PENDING) <= LIMITS.pending, "CapacityBounded");
        let mut owned: Vec<_> = self
            .conns
            .values()
            .filter(|conn| conn.stage == Stage::Open)
            .map(|conn| conn.tip)
            .collect();
        owned.sort_unstable();
        prop_assert!(owned.is_sorted_by(|a, b| a < b), "OneSessionOwner");
        Ok(())
    }

    /// 固定焦点停留在当前 TIP 并持续推进其余连接的工作与关闭流程，验证聚焦 TIP 最终一定能接入。
    fn settle(mut self) -> TestCaseResult {
        let tip = self.focus;
        for _ in 0..ENOUGH {
            self.step(Step::Connect)?;
            for tip in 0..TIPS {
                self.step(Step::SendAttach(tip))?;
                self.step(Step::Send {
                    tip,
                    composing: true,
                })?;
            }
            for nth in 0..self.conns.len() {
                self.step(Step::Work(nth))?;
                self.step(Step::Notice(nth))?;
            }
            let ended = |world: &Self| {
                world.nth(0, |conn| {
                    matches!(
                        conn.stage,
                        Stage::Closing | Stage::Dropping | Stage::Handshake
                    )
                })
            };
            while let Some(id) = ended(&self) {
                self.release(id);
                self.decide()?;
            }
        }
        let is_open = self.conn_at(tip, Stage::Open).is_some();
        prop_assert!(is_open, "EventuallyAdmitted");
        Ok(())
    }

    fn conn_at(&mut self, tip: Tip, stage: Stage) -> Option<(Connection, &mut Conn)> {
        let id = self.current[tip]?;
        let conn = self.conns.get_mut(&id)?;
        (conn.stage == stage).then_some((id, conn))
    }

    fn nth(&self, nth: usize, which: impl Fn(&Conn) -> bool) -> Option<Connection> {
        let matching: Vec<_> = self
            .conns
            .iter()
            .filter(|(_, conn)| which(conn))
            .map(|(&id, _)| id)
            .collect();
        let index = nth.checked_rem(matching.len())?;
        Some(matching[index])
    }

    fn count(&self, stages: &[Stage]) -> usize {
        self.conns
            .values()
            .filter(|conn| stages.contains(&conn.stage))
            .count()
    }
}

fn is_idle(conn: &Conn) -> bool {
    conn.stage == Stage::Open && conn.focused == Some(false) && !conn.composing && !conn.work
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn the_focused_tip_is_admitted_without_disturbing_others(
        steps in prop::collection::vec(step(), 0..200),
    ) {
        let mut world = World::new();
        for step in steps {
            world.step(step)?;
        }
        world.settle()?;
    }
}

/// 定向覆盖随机序列难以命中的边界场景：同一 TIP 的新连接已准入后，旧连接的 `Attach` 才迟到。
#[test]
fn a_late_attach_does_not_take_a_place() {
    let limits = Limits {
        open: 1,
        pending: 2,
    };
    let mut admission = Admission::new(limits);
    let (old, new, tip) = (1, 2, "tip");
    assert!(admission.accept(old) && admission.accept(new));
    admission.request(new, Some(tip));
    assert_eq!(admission.next(|_| false), Some(Decision::Admit(new)));
    admission.request(old, Some(tip));
    assert_eq!(admission.next(|_| false), Some(Decision::Close(old)));

    // 待丢弃的旧连接在彻底释放前仅占用 pending 槽位，不占用正式 open 槽位
    let next = 3;
    assert!(admission.accept(next));
    assert!(!admission.has_room());
    admission.released(new);
    admission.request(next, None);
    assert_eq!(admission.next(|_| false), Some(Decision::Admit(next)));
}
