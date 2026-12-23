//! Server 端协议状态机。
//!
//! 新连接先由 [`Admission`] 决定是否接入；接入后收到的消息进入 [`Schedule`] 轮询调度，
//! 轮到执行时交给 [`Sessions`]，并由它分发到对应的 [`Session`]。

use core::time::Duration;

mod admission;
mod schedule;
mod session;
mod sessions;

pub use admission::{Admission, Decision, Limits};
pub use schedule::{Overflow, Schedule, Work};
pub use session::{Engine, Reaction, Session};
pub use sessions::{LEASE, MAX_SESSIONS, Sessions};

/// 引擎线程处理单条消息的耗时上限；超时即视为引擎卡死，由看门狗终止进程。
pub const WORK_LIMIT: Duration = Duration::from_secs(10);

/// 某条连接的请求尚未处理完时，I/O 线程向该连接发送 [`ToTip::Busy`] 的间隔。
///
/// [`ToTip::Busy`]: crate::message::ToTip::Busy
pub const BUSY_INTERVAL: Duration = Duration::from_secs(2);
