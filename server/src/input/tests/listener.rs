//! 通过真实 Named Pipe 验证连接准入与空闲回收行为，对应规约 `Admission.tla`。

use tokio::{
    net::windows::named_pipe::{ClientOptions, NamedPipeClient},
    runtime::Builder,
};
use weasel_common::input::{Sender, TipId, proto::server_frame::Body};
use weasel_ipc_core::{
    message::{Attach, Progress},
    server::Limits,
};

use super::*;
use crate::renderer_bridge::RendererPublisher;

const LIMIT: Duration = Duration::from_secs(10);
const RETRY_DELAY: Duration = Duration::from_millis(5);

async fn open(name: &str) -> NamedPipeClient {
    let opened = async {
        loop {
            match ClientOptions::new().open(name) {
                Ok(pipe) => return pipe,
                Err(_) => tokio::time::sleep(RETRY_DELAY).await,
            }
        }
    };
    timeout(LIMIT, opened).await.expect("可以连接")
}

async fn write_message(
    pipe: &mut NamedPipeClient,
    message: ToServer,
    tip: Option<TipId>,
    focused: bool,
) {
    data_frame::write(pipe, &ClientFrame::new(message, Sender { tip, focused }))
        .await
        .expect("可以发送");
}

fn attach() -> ToServer {
    ToServer::Attach(Attach {
        session: None,
        progress: Progress::default(),
        mode: None,
    })
}

async fn attached(name: &str) -> NamedPipeClient {
    attached_as(name, None).await
}

async fn attached_as(name: &str, tip: Option<TipId>) -> NamedPipeClient {
    let mut pipe = open(name).await;
    write_message(&mut pipe, attach(), tip, true).await;
    pipe
}

async fn is_closed(pipe: &mut NamedPipeClient) -> bool {
    let read = timeout(LIMIT, data_frame::read(pipe)).await;
    matches!(read.expect("应当断开"), Ok(None) | Err(_))
}

async fn is_overloaded(pipe: &mut NamedPipeClient) -> bool {
    let read = timeout(LIMIT, data_frame::read(pipe)).await;
    let Ok(Some(bytes)) = read.expect("应当得到答复") else {
        return false;
    };
    let frame = ServerFrame::decode(bytes.as_slice()).unwrap();
    matches!(frame.body, Some(Body::Rejected(rejected)) if rejected.reason() == Reason::Overloaded)
}

/// 持续消费队列中的工作项，直到 `connection` 的 Attach 或 Sync 被处理并清空当前待办。
async fn work_for(hub: &Hub, connection: Connection) {
    let handled = async {
        while hub.next().is_none_or(|(next, _)| next != connection) {
            tokio::time::sleep(RETRY_DELAY).await;
        }
        while hub.next().is_some() {}
    };
    timeout(LIMIT, handled).await.expect("应当接入");
}

fn run(name: &str, open: usize, test: impl AsyncFn(&str, &Hub)) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let name = format!(r"\\.\pipe\weasel-listener-{name}-{}", std::process::id());
        let limits = Limits { open, pending: 2 };
        let hub = Arc::new(Hub::with_limits(RendererPublisher::channel().0, limits));
        let ready = Arc::new(AtomicBool::new(true));
        let listener = tokio::spawn(listen(name.clone(), hub.clone(), ready));
        test(&name, &hub).await;
        listener.abort();
    });
}

#[test]
fn an_unfocused_tip_makes_way_for_the_one_being_used() {
    run("reclaim", 1, async |name, hub| {
        let first = Connection::FIRST;
        let mut background = attached(name).await;
        work_for(hub, first).await;

        // 旧连接仍持有焦点时不会被回收，新连接会收到 Overloaded 拒绝响应，待稍后重试
        write_message(
            &mut background,
            ToServer::Sync(Progress::default()),
            None,
            true,
        )
        .await;
        work_for(hub, first).await;
        assert!(is_overloaded(&mut attached(name).await).await);

        write_message(
            &mut background,
            ToServer::Sync(Progress::default()),
            None,
            false,
        )
        .await;
        work_for(hub, first).await;
        let _foreground = attached(name).await;
        assert!(is_closed(&mut background).await);
        work_for(hub, first.next().next()).await;
    });
}

#[test]
fn connections_that_never_attach_do_not_block_others() {
    run("mute", 1, async |name, hub| {
        let mut mute = [open(name).await, open(name).await];
        let _tip = attached(name).await;
        for pipe in &mut mute {
            assert!(is_closed(pipe).await);
        }
        work_for(hub, Connection::FIRST.next().next()).await;
    });
}

/// 验证 TIP 在尚未收到 Attached（未知会话 ID）的情况下重连时，仍可凭 TipId 取代自身的旧连接。
#[test]
fn a_tip_replaces_its_own_connection_before_learning_its_session() {
    run("replace", 1, async |name, hub| {
        let tip = TipId::random().ok();
        let first = Connection::FIRST;
        let mut lost = attached_as(name, tip).await;
        work_for(hub, first).await;
        let _new = attached_as(name, tip).await;
        assert!(is_closed(&mut lost).await);
        work_for(hub, first.next()).await;
    });
}

#[test]
fn a_tip_is_told_that_its_work_is_still_queued() {
    run("busy", 1, async |name, hub| {
        let mut pipe = attached(name).await;
        let is_busy = async |pipe: &mut NamedPipeClient, limit| {
            let read = timeout(limit, data_frame::read(pipe)).await.ok()?;
            let frame = ServerFrame::decode(read.ok()??.as_slice()).ok()?;
            Some(matches!(frame.body, Some(Body::Busy(_))))
        };
        assert_eq!(is_busy(&mut pipe, LIMIT).await, Some(true));
        work_for(hub, Connection::FIRST).await;
        // 在工作项处理完成前，I/O 线程可能刚好又发出了一条 Busy 通知，先尝试消费掉
        let _ = is_busy(&mut pipe, RETRY_DELAY).await;
        assert_eq!(is_busy(&mut pipe, 2 * BUSY_INTERVAL).await, None);
    });
}
