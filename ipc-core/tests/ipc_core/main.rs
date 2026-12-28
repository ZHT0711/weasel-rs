//! 基于性质的集成测试，断言消息中的性质名称沿用 `spec/ipc-v2/` 中的 TLA+ 规约。
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod admission;
mod key_pair;
mod keyboard;
mod server;
mod sessions;
mod support;
