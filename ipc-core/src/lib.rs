//! TIP 与 Server 之间 v2 输入协议的纯状态机，协议规约见 `spec/ipc-v2/`。
//!
//! 本 crate 启用 `no_std`，从编译期保证不读取系统时钟、不创建线程、不执行 I/O。
//!
//! 按键、文本、模式及各类 ID 均作为泛型参数传入（详见 [`message`]），状态机本身无法读取、
//! 修改或构造用户的实际输入内容；因此用简化类型验证过的协议性质同样适用于生产类型。
//! 如果调用方传入的类型包含用户输入，其 `Debug` 实现必须脱敏，避免日志泄露用户输入。
//!
//! - [`message`]：TIP 与 Server 之间交换的消息与数据结构，是其余模块的唯一公共依赖。
//! - [`client`]：TIP 端的连接与消息收发状态机，对应 `WeaselIpc.tla` 中的 TIP 连接部分。
//! - [`keyboard`]：TIP 端的按键决策、等待超时与宿主文本写入逻辑，对应 `WeaselIpc.tla` 的
//!   其余 TIP 部分、`WeaselIpcTimed.tla` 和 `HostText.tla`。
//! - [`server`]：Server 端的接入控制、调度与会话管理，对应 `WeaselIpc.tla` 的 Server 部分、
//!   `SharedEngine.tla` 和 `Admission.tla`。
//! - [`key_pair`]：TIP 与宿主之间按键按下与释放的配对跟踪，对应 `KeyPair.tla`。
#![no_std]

extern crate alloc;

pub mod client;
pub mod key_pair;
pub mod keyboard;
pub mod message;
pub mod server;
