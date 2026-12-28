//! 服务端握手角色和业务消息方向的协议策略。
//!
//! 角色由对端在 hello 中自报，只用于约束端点上的合法消息集合，不能替代 Named Pipe ACL
//! 或进程身份验证。

use crate::{
    message::{Envelope, PeerRole, envelope::Payload},
    pipe::PipeAccess,
};

use super::super::RpcError;

/// 校验本端是否允许声明为 `peer` 的对端接入。
pub(super) fn validate_peer_role(
    local: PeerRole,
    access: PipeAccess,
    peer: i32,
    allow_unspecified: bool,
) -> Result<PeerRole, RpcError> {
    let peer =
        PeerRole::try_from(peer).map_err(|_| RpcError::Protocol("unknown peer role".into()))?;
    let allowed = match (local, access) {
        (PeerRole::Server, PipeAccess::Input) => {
            peer == PeerRole::Tip || (allow_unspecified && peer == PeerRole::Unspecified)
        }
        (PeerRole::Server, PipeAccess::Logon) => peer == PeerRole::Broker,
        (PeerRole::Renderer, PipeAccess::Logon) => {
            matches!(peer, PeerRole::Server | PeerRole::Broker)
        }
        (PeerRole::Broker, PipeAccess::Logon) => matches!(
            peer,
            PeerRole::Renderer | PeerRole::Server | PeerRole::Settings
        ),
        _ => false,
    };
    if allowed {
        Ok(peer)
    } else {
        Err(RpcError::Protocol(
            "peer role is not allowed on this endpoint".into(),
        ))
    }
}

/// 校验已握手连接上的消息是否符合本端与对端角色组合。
pub(super) fn validate_business(
    local: PeerRole,
    access: PipeAccess,
    peer: PeerRole,
    message: Envelope,
) -> Result<Envelope, RpcError> {
    let allowed = match (local, access, peer, message.payload.as_ref()) {
        (
            PeerRole::Broker,
            PipeAccess::Logon,
            PeerRole::Settings,
            Some(Payload::QueryUserDirectory(_)),
        ) => true,
        (
            PeerRole::Broker,
            PipeAccess::Logon,
            PeerRole::Renderer | PeerRole::Server,
            Some(Payload::UserNotification(_) | Payload::QueryConfig(_)),
        ) => true,
        (
            PeerRole::Server | PeerRole::Renderer,
            PipeAccess::Logon,
            PeerRole::Broker,
            Some(Payload::Ping(_) | Payload::Shutdown(_) | Payload::IdentifyService(_)),
        ) => true,
        (
            PeerRole::Server,
            PipeAccess::Input,
            PeerRole::Tip,
            Some(
                Payload::Ping(_)
                | Payload::OpenInput(_)
                | Payload::KeyEvent(_)
                | Payload::ContextCommand(_)
                | Payload::LayoutUpdate(_)
                | Payload::LogEvent(_),
            ),
        ) => true,
        // 旧测试角色允许发送输入与控制请求，但永远不能发送响应。
        (
            PeerRole::Server,
            PipeAccess::Input,
            PeerRole::Unspecified,
            Some(
                Payload::Ping(_)
                | Payload::Shutdown(_)
                | Payload::OpenInput(_)
                | Payload::KeyEvent(_)
                | Payload::ContextCommand(_)
                | Payload::LayoutUpdate(_)
                | Payload::LogEvent(_),
            ),
        ) => true,
        (
            PeerRole::Renderer,
            PipeAccess::Logon,
            PeerRole::Server,
            Some(Payload::Ping(_) | Payload::RenderSnapshot(_) | Payload::QueryConfig(_)),
        ) => true,
        _ => false,
    };
    if allowed {
        Ok(message)
    } else {
        Err(RpcError::Protocol(
            "message is not allowed for peer role".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{IdentifyService, Ping, Shutdown};

    fn envelope(payload: Payload) -> Envelope {
        Envelope {
            request_id: 1,
            payload: Some(payload),
        }
    }

    #[test]
    fn input_pipe_rejects_broker_and_control_commands() {
        assert!(
            validate_peer_role(
                PeerRole::Server,
                PipeAccess::Input,
                PeerRole::Broker as i32,
                false,
            )
            .is_err()
        );
        assert!(
            validate_peer_role(
                PeerRole::Server,
                PipeAccess::Input,
                PeerRole::Broker as i32,
                true,
            )
            .is_err()
        );
        assert_eq!(
            validate_peer_role(
                PeerRole::Server,
                PipeAccess::Input,
                PeerRole::Tip as i32,
                false,
            )
            .unwrap(),
            PeerRole::Tip
        );
        for payload in [
            Payload::Shutdown(Shutdown::default()),
            Payload::IdentifyService(IdentifyService::default()),
        ] {
            assert!(
                validate_business(
                    PeerRole::Server,
                    PipeAccess::Input,
                    PeerRole::Broker,
                    envelope(payload.clone()),
                )
                .is_err()
            );
            assert!(
                validate_business(
                    PeerRole::Server,
                    PipeAccess::Input,
                    PeerRole::Tip,
                    envelope(payload),
                )
                .is_err()
            );
        }
    }

    #[test]
    fn logon_server_pipe_accepts_only_broker_control_commands() {
        assert_eq!(
            validate_peer_role(
                PeerRole::Server,
                PipeAccess::Logon,
                PeerRole::Broker as i32,
                false,
            )
            .unwrap(),
            PeerRole::Broker
        );
        for rejected in [
            PeerRole::Tip,
            PeerRole::Unspecified,
            PeerRole::Server,
            PeerRole::Renderer,
        ] {
            assert!(
                validate_peer_role(PeerRole::Server, PipeAccess::Logon, rejected as i32, false)
                    .is_err()
            );
        }
        for payload in [
            Payload::Ping(Ping::default()),
            Payload::Shutdown(Shutdown::default()),
            Payload::IdentifyService(IdentifyService::default()),
        ] {
            assert!(
                validate_business(
                    PeerRole::Server,
                    PipeAccess::Logon,
                    PeerRole::Broker,
                    envelope(payload),
                )
                .is_ok()
            );
        }
        assert!(
            validate_business(
                PeerRole::Server,
                PipeAccess::Logon,
                PeerRole::Broker,
                envelope(Payload::KeyEvent(Default::default())),
            )
            .is_err()
        );
    }
}
