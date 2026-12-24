//! 处理 TSF 键盘事件回调，对应协议规约中的 `DeliverKey` 及宿主线程的有限时长同步等待。
use super::*;
use crate::keyboard::{self, Code, Injected, Key};
use secure_input::{Decision, context_rejects_tip};
use std::time::Instant;
use weasel_ipc_core::keyboard::{Key as _, Tick, Verdict, WAIT};

/// 记录已在 `OnTestKey*` 阶段决定拦截的按键，避免紧随其后的 `OnKey*` 回调重复送入状态机。
#[derive(Clone, Copy)]
pub(super) struct TestedKey {
    code: Code,
    released: bool,
    repeated: bool,
}

/// 封装单次 TSF 键盘回调（`OnTestKey*` / `OnKey*`）传入的参数。
#[derive(Clone, Copy)]
pub(super) struct KeyCallback {
    pub virtual_key: WPARAM,
    pub lparam: LPARAM,
    pub released: bool,
    /// 是否为 `OnTestKey*` 预检阶段；为 `true` 时仅询问 TIP 是否拦截，之后宿主才会调用 `OnKey*`。
    pub is_test: bool,
}

impl TextService {
    /// 处理 TSF 按键事件，返回 `true` 表示由 TIP 拦截消费，返回 `false` 表示放行给宿主。
    pub(super) fn on_key(
        &self,
        context: Ref<'_, ITfContext>,
        callback: KeyCallback,
        owner: IUnknown,
    ) -> Result<bool> {
        if let Some(injected) = keyboard::injected() {
            return self.on_injected_key(injected, callback.released);
        }
        let tested = self.lock(&self.tested_key)?.take();
        if !self.activated.load(Ordering::Acquire) {
            return Ok(false);
        }
        let Some(context) = context.to_owned() else {
            return Ok(false);
        };
        let key = Key::read(
            callback.virtual_key.0 as u32,
            callback.lparam.0 as i64,
            callback.released,
        );
        let repeated = key.is_repeat();
        // 正式回调只与紧接在前的预检配对，不看焦点：预检时的写入可能已使宿主切换到另一个 context。
        // `OnTestKey*` 已消费的按键不能因为后面的输入框类型等检查又放行给宿主，否则会输入两次
        if let Some(tested) = tested
            && tested.code == key.code
            && tested.released == callback.released
            && tested.repeated == repeated
        {
            if callback.is_test {
                *self.lock(&self.tested_key)? = Some(tested);
            }
            return Ok(true);
        }
        // 写锁内只维护当前 context 的按键配对，不启动新输入或等待 Server
        let writing = self.write_depth.load(Ordering::Acquire) != 0;
        let (visit, is_private) = if writing {
            if tested.is_some() {
                *self.lock(&self.tested_key)? = tested;
            }
            let Some(state) = self.find_context(&context)? else {
                return Ok(false);
            };
            if !state.alive.load(Ordering::Acquire)
                || !self.is_focused(&state)?
                || state.secure_bypass_active.load(Ordering::Acquire)
            {
                return Ok(false);
            }
            if !callback.released {
                self.lock(&self.session)?.passed_down(key.code);
                return Ok(false);
            }
            (self.visit(&state), false)
        } else {
            let focus = self.focus_serial();
            // 同一个上下文可能对应网页中不可编辑的部分，随后又变为可编辑
            if !context_is_writable(unsafe { context.GetStatus() }) {
                return Ok(false);
            }
            let state = self.ensure_context(context, &owner)?;
            if !self.focus_context(Some(state.clone()), focus, &owner)? {
                return Ok(false);
            }
            let visit = self.visit(&state);
            self.request_caret(&state, &owner)?;
            let Some(is_private) = self.admit_key(&visit, callback.released, &owner)? else {
                return Ok(false);
            };
            (visit, is_private)
        };
        let key = key.with_privacy(is_private);

        let passes = if callback.released {
            self.lock(&self.session)?.key_up(key)
        } else if key.is_modifier() {
            self.lock(&self.session)?.modifier_down(key, repeated);
            true
        } else {
            self.key_down(&visit, key, &owner)?
        };
        if writing {
            self.wake();
        } else if let Err(error) = self.after_callback(&owner) {
            // 按键已经处理，返回错误会使宿主再输入一次
            crate::rpc_diagnostics::report("key-finish", None, error);
        }
        if !passes && callback.is_test {
            *self.lock(&self.tested_key)? = Some(TestedKey {
                code: key.code,
                released: callback.released,
                repeated,
            });
        }
        Ok(!passes)
    }

    /// 完成按键前的宿主查询并决定是否接受；返回 `Some(is_private)` 或 `None`（放行给宿主）。
    fn admit_key(&self, visit: &Visit, released: bool, owner: &IUnknown) -> Result<Option<bool>> {
        if !released {
            self.refresh_secure_field(&visit.state, owner)?;
        }
        let is_rejected = context_rejects_tip(&visit.state.context);
        let decision = match self.decide(visit)? {
            Decision::Obsolete => Decision::Obsolete,
            _ if is_rejected => Decision::Bypass,
            Decision::Unconfirmed if released => Decision::Allow { is_private: false },
            decision => decision,
        };
        if let Decision::Allow { is_private } = decision {
            return Ok(Some(is_private && !released));
        }
        self.decline_input(visit, decision, owner)?;
        Ok(None)
    }

    /// 处理非修饰键按下事件，返回 `true` 表示放行给宿主，返回 `false` 表示由 TIP 拦截。
    fn key_down(&self, visit: &Visit, key: Key, owner: &IUnknown) -> Result<bool> {
        let mut hand = Some(key);
        let mut tried = None;
        let mut verdict = loop {
            // 处理已到达的消息和超时时，状态机也可能直接接管该按键
            self.lock(&self.session)?.receive(&mut hand);
            if let Some(key) = hand.take() {
                // 收到的消息可能更新了安全策略
                let decision = self.decide(visit)?;
                let Decision::Allow { is_private } = decision else {
                    self.decline_input(visit, decision, owner)?;
                    return Ok(true);
                };
                hand = Some(key.with_privacy(is_private));
            }
            {
                let mut session = self.lock(&self.session)?;
                match session.tick(&mut hand, tried) {
                    Tick::NeedsWrite(batch) => tried = Some(batch),
                    Tick::Done => {
                        let Some(key) = hand else {
                            return Ok(false);
                        };
                        break session.key_down(key);
                    }
                }
            }
            self.edit_now(&visit.state, owner)?;
            if hand.is_some() && self.admit_key(visit, false, owner)?.is_none() {
                return Ok(true);
            }
        };
        if verdict == Verdict::Wait {
            verdict = self.wait()?;
        }
        Ok(match verdict {
            Verdict::Pass => true,
            Verdict::Eat | Verdict::Wait => false,
            Verdict::PassOnceWritten => {
                self.edit_now(&visit.state, owner)?;
                self.is_current(visit)? && self.lock(&self.session)?.take_back_key()
            }
        })
    }

    /// 在有限时间窗口 `WAIT` 内同步等待 Server 返回当前按键的判定结果；
    /// 等待期间不持有任何锁且不泵送窗口消息，避免触发 TSF 重入。
    fn wait(&self) -> Result<Verdict> {
        #[cfg(test)]
        super::tests::trace::WAITS.set(super::tests::trace::WAITS.get() + 1);
        let deadline = Instant::now() + WAIT;
        let inbox = self.lock(&self.session)?.inbox();
        // 超过等待期限后仍最后读取一次收件箱，避免错过恰好在超时瞬间到达的结果
        loop {
            inbox.wait_until(deadline);
            if let Some(verdict) = self.lock(&self.session)?.receive(&mut None) {
                return Ok(verdict);
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(self.lock(&self.session)?.stop_waiting())
    }

    /// 处理由本服务通过 `SendInput` 注入后重新到达 TIP 的按键；
    /// 已被状态机放弃的过期补发键必须拦截，防止其误落入已切换的新输入框。
    fn on_injected_key(&self, injected: Injected, released: bool) -> Result<bool> {
        let Injected::Replayed(tag) = injected else {
            return Ok(false);
        };
        if released {
            let mut passed = self.lock(&self.passed_replay)?;
            return Ok(passed.take_if(|(id, _)| *id == tag).is_none());
        }
        let replay = (tag, self.generation.load(Ordering::Acquire));
        if !self.lock(&self.session)?.key_returned(tag) {
            return Ok(*self.lock(&self.passed_replay)? != Some(replay));
        }
        let blocked = keyboard::replay_is_combo();
        *self.lock(&self.passed_replay)? = (!blocked).then_some(replay);
        self.wake();
        Ok(blocked)
    }
}

/// 判断文本上下文当前是否可写；查询状态失败时保守按只读处理，将按键放行给宿主。
pub(super) fn context_is_writable(status: Result<bindings::TF_STATUS>) -> bool {
    status.is_ok_and(|status| status.dwDynamicFlags & bindings::TF_SD_READONLY == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_and_unavailable_contexts_pass_keys_through() {
        assert!(!context_is_writable(Ok(bindings::TF_STATUS {
            dwDynamicFlags: bindings::TF_SD_READONLY,
            ..Default::default()
        })));
        assert!(!context_is_writable(Err(Error::from_hresult(
            boundary::E_FAIL
        ))));
        assert!(context_is_writable(Ok(bindings::TF_STATUS::default())));
    }
}
