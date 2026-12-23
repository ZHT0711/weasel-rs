//! 在 I/O 线程上监听 Named Pipe，接受 TIP 连接并处理帧的异步读写。

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use prost::Message;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::windows::named_pipe::NamedPipeServer,
    sync::mpsc,
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval_at, timeout, timeout_at},
};
use weasel_common::{
    data_frame,
    input::{
        FromTip, ToServer, ToTip,
        proto::{ClientFrame, Policy, ServerFrame, rejected::Reason},
        rejected,
    },
    pipe::{PipeAccess, PipeListener, client_executable},
};
use weasel_ipc_core::server::BUSY_INTERVAL;

use super::{
    Hub,
    hub::{Admitted, Connection, Slot},
};

const ATTACH_TIMEOUT: Duration = Duration::from_secs(2);
/// 收到 Attach 后等待分配连接槽位的超时时间。
const ADMIT_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_secs(1);

/// 持续监听并接受 TIP 的 Named Pipe 连接。在引擎尚未就绪（`ready` 为 `false`）前会拒绝接入，由 TIP 稍后重试。
pub(crate) async fn listen(pipe_name: String, hub: Arc<Hub>, ready: Arc<AtomicBool>) {
    let listener = PipeListener::new(pipe_name, PipeAccess::Input);
    let mut connections = JoinSet::new();
    let mut connection = Connection::FIRST;
    loop {
        tokio::select! {
            Some(_) = connections.join_next() => {}
            accepted = accept(&listener, &hub) => match accepted {
                Ok(pipe) => {
                    if let Some(slot) = hub.accept(connection) {
                        connections.spawn(serve(pipe, connection, slot, hub.clone(), ready.clone()));
                    }
                    connection = connection.next();
                }
                Err(error) => {
                    tracing::error!(%error, "input pipe unavailable");
                    tokio::time::sleep(ACCEPT_RETRY_DELAY).await;
                }
            },
        }
    }
}

async fn accept(listener: &PipeListener, hub: &Hub) -> io::Result<NamedPipeServer> {
    hub.wait_for_room().await;
    listener.accept().await
}

async fn serve(
    pipe: NamedPipeServer,
    connection: Connection,
    // `_slot` 作为函数参数在函数体内的 `reader`/`writer` 释放之后才析构，确保管道关闭后再归还连接槽位
    _slot: Slot,
    hub: Arc<Hub>,
    ready: Arc<AtomicBool>,
) {
    let executable = client_executable(&pipe);
    let (mut reader, mut writer) = tokio::io::split(pipe);

    let Ok(Ok(Some(attach))) = timeout(ATTACH_TIMEOUT, read(&mut reader)).await else {
        return;
    };
    let accepted = match &attach {
        FromTip::Protocol {
            message: ToServer::Attach(_),
            tip,
            ..
        } if ready.load(Ordering::Acquire) => {
            let admitted = hub.request(connection, *tip, executable);
            match timeout(ADMIT_TIMEOUT, admitted).await {
                Ok(Ok(admitted)) => Ok(admitted),
                Ok(Err(_)) => return, // 已被同一 TIP 的新连接取代
                Err(_) => Err(Reason::Overloaded),
            }
        }
        FromTip::UnsupportedVersion => Err(Reason::UnsupportedVersion),
        _ => Err(Reason::NotReady),
    };
    let Admitted {
        mut frames,
        evicted,
    } = match accepted {
        Ok(admitted) => admitted,
        Err(reason) => {
            let _ = write(&mut writer, &rejected(reason)).await;
            return;
        }
    };

    let detached = tokio::select! {
        detached = receive(&hub, connection, attach, &mut reader) => detached,
        () = send(&hub, connection, &mut frames, &mut writer) => false,
        Ok(()) = evicted => false,
    };
    if detached {
        hub.detach(connection);
    } else {
        hub.disconnect(connection);
    }
}

/// 持续读取并投递上行消息直至连接断开；若收到 TIP 主动发送的 Detach 则返回 `true`。
async fn receive(
    hub: &Hub,
    connection: Connection,
    first: FromTip,
    reader: &mut (impl AsyncRead + Unpin),
) -> bool {
    let mut received = first;
    loop {
        if received == FromTip::Detach {
            return true;
        }
        if hub.receive(connection, received).is_err() {
            tracing::warn!(?connection, "client exceeded the input window");
            return false;
        }
        received = match read(reader).await {
            Ok(Some(next)) => next,
            Ok(None) | Err(_) => return false,
        };
        if matches!(
            received,
            FromTip::Protocol {
                message: ToServer::Attach(_),
                ..
            }
        ) {
            tracing::warn!(?connection, "client attached twice");
            return false;
        }
    }
}

async fn send(
    hub: &Hub,
    connection: Connection,
    frames: &mut mpsc::Receiver<ServerFrame>,
    writer: &mut (impl AsyncWrite + Unpin),
) {
    let busy = ServerFrame::new(ToTip::Busy, Policy::default());
    let mut notices = interval_at(Instant::now() + BUSY_INTERVAL, BUSY_INTERVAL);
    notices.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut closing = None;
    loop {
        let frame = tokio::select! {
            biased;
            frame = frames.recv() => frame,
            // 引擎线程可能正在长时间处理中，因此由 I/O 线程定时向 TIP 发送 Busy 通知
            _ = notices.tick() => {
                if hub.is_working(connection) && write(writer, &busy).await.is_err() {
                    return;
                }
                continue;
            }
        };
        let Some(frame) = frame else {
            return;
        };
        let limit = Instant::now() + WRITE_TIMEOUT;
        // 连接即将关闭时，剩余已排队消息共用同一个写入超时截止时间
        let limit = if frames.is_closed() {
            *closing.get_or_insert(limit)
        } else {
            limit
        };
        if !matches!(timeout_at(limit, write(writer, &frame)).await, Ok(Ok(()))) {
            return;
        }
        hub.sent(connection);
    }
}

/// 读取一帧上行消息。protobuf 解码失败时视为 `FromTip::Unknown` 以保持宽容，仅在底层分帧或 I/O 出错时返回错误并断开连接。
async fn read(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Option<FromTip>> {
    let bytes = data_frame::read(reader).await?;
    Ok(bytes
        .map(|bytes| ClientFrame::decode(bytes.as_slice()).map_or(FromTip::Unknown, FromTip::from)))
}

async fn write(writer: &mut (impl AsyncWrite + Unpin), frame: &ServerFrame) -> io::Result<()> {
    timeout(WRITE_TIMEOUT, data_frame::write(writer, frame)).await?
}

#[cfg(test)]
#[path = "tests/listener.rs"]
mod tests;
