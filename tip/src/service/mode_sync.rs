//! Session 模式与标准 compartment 的纯状态机同步逻辑，由 `input_mode` 执行 I/O。
//!
//! 记录预期写入值以区分宿主修改与自身写入；读回值不符时以宿主为准。
use crate::bindings::TF_CONVERSIONMODE_NATIVE;
use weasel_common::input::Mode;

const NATIVE: i32 = TF_CONVERSIONMODE_NATIVE;

/// 标准 compartment 的值，`None` 表示未设置。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct HostMode {
    pub open: Option<bool>,
    /// 键盘关闭且不影响判断时可以不读取。
    pub conversion: Option<i32>,
}

impl HostMode {
    fn is_closed(self) -> bool {
        self.open == Some(false)
    }

    fn is_native(self) -> Option<bool> {
        self.conversion.map(|flags| flags & NATIVE != 0)
    }

    fn mode(self) -> Option<Mode> {
        if self.is_closed() {
            return Some(Mode::Ascii);
        }
        self.is_native()
            .map(|is_native| Mode::from_ascii(!is_native))
    }

    /// 仅比较 `open` 与 `NATIVE` 位，忽略全角等其他标志。
    fn agrees(self, other: Self) -> bool {
        self.open == other.open && self.is_native() == other.is_native()
    }

    fn after(self, write: Write) -> Self {
        match write {
            Write::Open => Self {
                open: Some(true),
                ..self
            },
            Write::Conversion(flags) => Self {
                conversion: Some(flags),
                ..self
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Write {
    Open,
    Conversion(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    /// 将模式保存到私有 compartment。
    Save(Mode),
    /// 读取标准 compartment（键盘关闭时配合 [`ModeSync::needs_conversion`] 决定是否读 conversion）。
    Read,
    Write(Write),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Task {
    /// 跟随宿主模式。
    Follow,
    Publish(Publish),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Publish {
    /// 激活时可能尚无已知的模式，此时只打开键盘。
    target: Option<Mode>,
    /// 激活时无论目标模式为何都要打开键盘。
    opens: bool,
    is_saved: bool,
    /// 宿主应有的值；首次读取前为 `None`。
    expected: Option<HostMode>,
    step: Step,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Look,
    Ready(Write),
    /// 正在写入，期间的 `OnChange` 可能来自 TIP 自己。
    Writing(Write),
    /// 写入返回失败，但可能已经生效。
    Unsure(Write),
}

#[derive(Debug, Default)]
pub(super) struct ModeSync {
    /// 已与宿主同步的模式。
    synced: Option<Mode>,
    /// 已按宿主修改向 Server 请求、尚未完成同步的模式。
    requested: Option<Mode>,
    task: Option<Task>,
}

impl ModeSync {
    pub fn activated(saved: Option<Mode>) -> Self {
        Self {
            synced: saved,
            requested: None,
            task: Some(Task::Publish(Publish {
                target: saved,
                opens: true,
                is_saved: true,
                expected: None,
                step: Step::Look,
            })),
        }
    }

    pub fn task(&self) -> Option<Task> {
        self.task
    }

    /// 未设置 conversion 时需补写 `NATIVE`，避免宿主重开键盘后无法恢复 [`Mode::Native`]。
    fn seeds_native(&self) -> bool {
        self.requested.is_some()
    }

    /// 处理 `OnChange`；返回 `false` 表示当前正由 TIP 自身写入。
    pub fn host_changed(&mut self) -> bool {
        if let Some(Task::Publish(publish)) = self.task
            && matches!(publish.step, Step::Writing(_))
        {
            return false;
        }
        self.synced = None;
        self.task = Some(Task::Follow);
        true
    }

    /// 返回下一步操作。`settled` 为已落定的 Session 模式；`OnChange` 内传 `may_write = false` 跳过写入。
    pub fn next(&mut self, settled: Option<Mode>, may_write: bool) -> Option<Action> {
        if self.task.is_none() {
            let mode = settled?;
            if self.synced == Some(mode) && self.requested.is_none_or(|wanted| wanted == mode) {
                self.requested = None;
                return None;
            }
            self.task = Some(Task::Publish(Publish {
                target: Some(mode),
                opens: false,
                is_saved: false,
                expected: None,
                step: Step::Look,
            }));
        }
        let Some(Task::Publish(publish)) = &mut self.task else {
            return Some(Action::Read);
        };
        if matches!(publish.step, Step::Writing(_)) {
            return None;
        }
        match (publish.step, publish.target) {
            _ if !may_write => {
                if let Step::Ready(_) = publish.step {
                    publish.step = Step::Look;
                }
                None
            }
            (_, Some(mode)) if !publish.is_saved => Some(Action::Save(mode)),
            (Step::Ready(write), _) => {
                publish.step = Step::Writing(write);
                Some(Action::Write(write))
            }
            _ => Some(Action::Read),
        }
    }

    pub fn saved(&mut self) {
        if let Some(Task::Publish(publish)) = &mut self.task {
            publish.is_saved = true;
        }
    }

    pub fn written(&mut self, is_ok: bool) {
        if let Some(Task::Publish(publish)) = &mut self.task
            && let Step::Writing(write) = publish.step
        {
            if is_ok {
                publish.expected = publish.expected.map(|host| host.after(write));
                publish.step = Step::Look;
            } else {
                publish.step = Step::Unsure(write);
            }
        }
    }

    /// 读到 `open` 后判断是否还需读 conversion，避免非必要读取失败。
    pub fn needs_conversion(&self, open: Option<bool>) -> bool {
        if open != Some(false) {
            return true;
        }
        match self.task {
            Some(Task::Publish(publish)) => match publish.expected {
                _ if self.seeds_native() => true,
                Some(expected) => expected.is_closed(),
                None => publish.opens || publish.target == Some(Mode::Native),
            },
            _ => false,
        }
    }

    /// 消费读取结果，返回需向 Server 请求的新模式。
    pub fn observed(&mut self, host: HostMode, session: Option<Mode>) -> Option<Mode> {
        let seeds_native = self.seeds_native();
        match &mut self.task {
            Some(Task::Publish(publish)) => {
                let is_expected = publish.expected.is_none_or(|expected| {
                    let may_be_written = matches!(publish.step, Step::Unsure(write) if host.agrees(expected.after(write)));
                    host.agrees(expected) || may_be_written
                });
                if is_expected {
                    if host.open == Some(true) {
                        publish.opens = false;
                    }
                    if let Some(write) = publish.plan(host, seeds_native) {
                        publish.expected = Some(host);
                        publish.step = Step::Ready(write);
                        return None;
                    }
                    if publish.target.is_some() {
                        self.synced = publish.target;
                        self.requested = None;
                    }
                    self.task = None;
                    return None;
                }
                self.synced = None;
            }
            Some(Task::Follow) => {}
            None => return None,
        }
        self.task = None;
        self.follow(host, session)
    }

    fn follow(&mut self, host: HostMode, session: Option<Mode>) -> Option<Mode> {
        // 宿主从未设置转换模式时，关闭后又打开键盘表示恢复 `Native`
        let reopened = self.requested.map(|_| Mode::Native);
        let wanted = host.mode().or(reopened)?;
        // Server 确认前宿主可能连续修改多次，因此还需与尚未完成的要求比较
        if session.or(self.requested) == Some(wanted)
            && self.requested.is_none_or(|requested| requested == wanted)
        {
            return None;
        }
        self.requested = Some(wanted);
        Some(wanted)
    }
}

impl Publish {
    /// 计算下一次写入。切到英文时只清除 `NATIVE` 不关闭键盘，以保留宿主开关键盘时的恢复行为。
    fn plan(&self, host: HostMode, seeds_native: bool) -> Option<Write> {
        let flags = host.conversion.unwrap_or_default();
        let conversion = match self.target {
            Some(Mode::Native) => Some(flags | NATIVE),
            Some(Mode::Ascii) if host.is_closed() && !self.opens => {
                (seeds_native && host.conversion.is_none()).then_some(NATIVE)
            }
            Some(Mode::Ascii) => Some(flags & !NATIVE),
            None => None,
        };
        if conversion.is_some() && conversion != host.conversion {
            return conversion.map(Write::Conversion);
        }
        let opens = self.opens || self.target == Some(Mode::Native);
        (opens && host.open != Some(true)).then_some(Write::Open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug)]
    enum Change {
        Open(bool),
        Native(bool),
    }

    #[derive(Clone, Copy, Debug)]
    enum Fault {
        None,
        Fails,
        FailsAfterWriting,
        Interferes(Change),
    }

    #[derive(Clone, Copy, Debug)]
    enum Event {
        HostChanges(Change),
        UserSwitches(Mode),
        ServerReplies,
        Callback,
    }

    struct World {
        sync: ModeSync,
        host: HostMode,
        saved: Option<Mode>,
        session: Option<Mode>,
        in_flight: Option<Mode>,
        faults: std::vec::IntoIter<Fault>,
        /// 最后一次修改期望的目标模式。
        intent: Option<Mode>,
        is_unread: bool,
    }

    impl World {
        fn new(saved: Option<Mode>, host: HostMode, faults: Vec<Fault>) -> Self {
            Self {
                sync: ModeSync::activated(saved),
                host,
                saved,
                session: saved,
                in_flight: None,
                faults: faults.into_iter(),
                intent: saved,
                is_unread: false,
            }
        }

        fn change(&mut self, change: Change) -> bool {
            let before = self.host;
            match change {
                Change::Open(open) => self.host.open = Some(open),
                Change::Native(is_native) => {
                    let flags = self.host.conversion.unwrap_or_default() & !NATIVE;
                    self.host.conversion = Some(flags | if is_native { NATIVE } else { 0 });
                }
            }
            if self.host.agrees(before) {
                return false;
            }
            let reopened = self.sync.requested.map(|_| Mode::Native);
            // 键盘打开而从未设置转换模式时，宿主没有要求任何模式
            self.intent = self.host.mode().or(reopened).or(self.session);
            self.is_unread = true;
            true
        }

        fn run(&mut self, may_write: bool) {
            for _ in 0..32 {
                let settled = self.session.filter(|_| self.in_flight.is_none());
                let Some(action) = self.sync.next(settled, may_write) else {
                    return;
                };
                let fault = self.faults.next().unwrap_or(Fault::None);
                let fails = matches!(fault, Fault::Fails | Fault::FailsAfterWriting);
                match action {
                    Action::Save(_) | Action::Read if fails => return,
                    Action::Save(mode) => {
                        self.saved = Some(mode);
                        self.sync.saved();
                    }
                    Action::Read => {
                        let mut seen = self.host;
                        if !self.sync.needs_conversion(seen.open) {
                            seen.conversion = None;
                        }
                        self.is_unread = false;
                        if let Some(wanted) = self.sync.observed(seen, self.session) {
                            self.in_flight = Some(wanted);
                        }
                    }
                    Action::Write(write) => {
                        if !matches!(fault, Fault::Fails) {
                            self.host = self.host.after(write);
                        }
                        if let Fault::Interferes(change) = fault
                            && self.change(change)
                        {
                            assert!(!self.sync.host_changed());
                        }
                        self.sync.written(!fails);
                        if fails {
                            return;
                        }
                    }
                }
            }
            panic!("没有停止");
        }

        fn handle(&mut self, event: Event) {
            match event {
                Event::HostChanges(change) => {
                    if self.change(change) {
                        assert!(self.sync.host_changed());
                        self.run(false);
                    }
                }
                // 宿主的修改因读取失败而未知时，无法与用户随后的切换比较先后，以宿主为准
                Event::UserSwitches(mode) if !self.is_unread && self.session.is_some() => {
                    self.session = Some(mode);
                    self.in_flight = None;
                    self.intent = Some(mode);
                    self.run(true);
                }
                Event::ServerReplies => {
                    let replied = self.in_flight.take().or(self.session);
                    self.session = replied.or(Some(Mode::Native));
                    self.intent = self.intent.or(self.session);
                    self.run(true);
                }
                Event::UserSwitches(_) | Event::Callback => self.run(true),
            }
        }

        fn settle(&mut self) {
            self.faults = Vec::new().into_iter();
            for _ in 0..4 {
                self.handle(Event::ServerReplies);
            }
        }
    }

    fn change() -> impl Strategy<Value = Change> {
        prop_oneof![
            any::<bool>().prop_map(Change::Open),
            any::<bool>().prop_map(Change::Native),
        ]
    }

    fn fault() -> impl Strategy<Value = Fault> {
        prop_oneof![
            3 => Just(Fault::None),
            2 => Just(Fault::Fails),
            1 => Just(Fault::FailsAfterWriting),
            2 => change().prop_map(Fault::Interferes),
        ]
    }

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            change().prop_map(Event::HostChanges),
            mode().prop_map(Event::UserSwitches),
            Just(Event::ServerReplies),
            Just(Event::Callback),
        ]
    }

    fn mode() -> impl Strategy<Value = Mode> {
        prop_oneof![Just(Mode::Native), Just(Mode::Ascii)]
    }

    fn host() -> impl Strategy<Value = HostMode> {
        // 1 << 3 为全角标志，与输入模式无关，不应改变
        let flags = prop_oneof![Just(0), Just(NATIVE), Just(NATIVE | 1 << 3)];
        (any::<Option<bool>>(), prop::option::of(flags))
            .prop_map(|(open, conversion)| HostMode { open, conversion })
    }

    proptest! {
        #[test]
        fn the_last_change_wins(
            saved in prop::option::of(mode()),
            host in host(),
            faults in prop::collection::vec(fault(), 0..24),
            events in prop::collection::vec(event(), 0..12),
        ) {
            let mut world = World::new(saved, host, faults);
            world.run(true);
            for event in events {
                world.handle(event);
            }
            world.settle();
            prop_assert_eq!(world.session, world.intent);
            prop_assert_eq!(world.host.mode(), world.session);
            prop_assert_eq!(world.saved, world.session);
            prop_assert_eq!(world.sync.task(), None);
        }
    }

    /// 写入 `NATIVE` 后读回失败，之后两种情形都读到 `OPEN = 0`、`NATIVE = 1`，但只有前者应打开键盘。
    #[test]
    fn a_closed_keyboard_is_opened_only_if_it_was_closed_before_the_write() {
        for (was_open, closes) in [(false, false), (true, true)] {
            let fault = if closes {
                Fault::Interferes(Change::Open(false))
            } else {
                Fault::None
            };
            let host = HostMode {
                open: Some(was_open),
                conversion: Some(0),
            };
            let mut world = World::new(Some(Mode::Ascii), host, Vec::new());
            world.sync.task = None;
            // 依次为保存、读取、写入和读回
            world.faults = vec![Fault::None, Fault::None, fault, Fault::Fails].into_iter();
            world.handle(Event::UserSwitches(Mode::Native));
            assert_eq!(world.host.open, Some(false));
            assert_eq!(world.host.is_native(), Some(true));
            world.settle();
            assert_eq!(world.host.open, Some(!closes));
            assert_eq!(world.session, Some(Mode::from_ascii(closes)));
        }
    }

    #[test]
    fn reopening_restores_native_after_a_failure_to_write_the_missing_conversion() {
        for failures in 0..6 {
            let mut world = World::new(None, HostMode::default(), Vec::new());
            world.run(true);
            world.handle(Event::HostChanges(Change::Open(false)));
            world.faults = vec![Fault::Fails; failures].into_iter();
            for _ in 0..8 {
                world.handle(Event::ServerReplies);
            }
            assert_eq!(world.session, Some(Mode::Ascii));
            world.handle(Event::HostChanges(Change::Open(true)));
            world.settle();
            assert_eq!(world.session, Some(Mode::Native));
        }
    }
}
