//! v2 输入协议的 Server 端。
//!
//! ```text
//! TIP ⇄ listener ⇄ Hub ⇄ Service → RimeIme → librime
//!                   └→ Renderer
//! ```
//!
//! `listener` 负责在 I/O 线程收发消息，`Service` 负责在引擎线程处理会话，两者仅通过 `Hub`
//! 交互。收到取消或失焦通知时，由 I/O 线程直接通知 Renderer 隐藏候选窗，无需等待引擎线程处理。

mod hub;
mod ime;
mod listener;
mod service;

pub(crate) use hub::Hub;
pub(crate) use ime::triggers_vim_ascii_switch;
pub(crate) use listener::listen;
pub(crate) use service::{Service, Shared};

#[cfg(test)]
#[path = "tests/end_to_end.rs"]
mod end_to_end;
