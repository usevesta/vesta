//! `GET /api/v1/ws`: one session per client.
//!
//! - On connect the client receives a `snapshot`, then `state`, `event`,
//!   `availability` and `dashboard_changed` updates as they happen.
//! - Admins also receive `phones_changed` and `pairing_alert` (see
//!   `phones.rs`; the settings PIN's alerts come from the Hub itself, with
//!   or without a link). A session that falls behind those gets a bare
//!   `phones_changed`: reload the list.
//! - Admins, members and the panel receive `activity`: what was added to
//!   the home's activity or changed, as that viewer sees it (`activity.rs`;
//!   members never about the notices, guests nothing, the role looked up
//!   again for each). A session that falls behind gets `"change":
//!   "reload"`: read the list again. After reconnecting, a client reads
//!   the list again too: the snapshot does not carry it.
//! - A paired phone's role is looked up again for every command and every
//!   admin message (`access.rs`), so promoting or demoting it takes effect
//!   on its open socket. Once the phone is removed (or its time as a guest
//!   ends) the socket closes with `1008` (policy).
//! - Commands a role does not allow (a guest opening a door) get
//!   `rejected` / `not_allowed`.
//! - If the session falls behind the bus (`RecvError::Lagged`), it sends a
//!   fresh `snapshot` instead of the missed updates.
//! - Every `command` gets exactly one `command_result`. Commands run
//!   concurrently, so results may arrive in any order and either before or
//!   after the `state` they cause.
//! - Malformed messages without a usable `request_id` are dropped (logged at
//!   `debug`); the connection stays open.

use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use tokio::time::{Instant, interval_at};
use vesta_core::{
    BusRecv, ClientMessage, CommandError, CommandRequest, CommandResult, Confirmation, LinkEvent,
    ServerMessage,
};

use crate::access::{self, CommandRights, Roles};
use crate::activity::{self, Audience, Viewer};
use crate::api::AppState;
use crate::auth::{Identity, IdentityKind, Role};
use crate::dashboard;
use crate::phones;

/// Commands are tiny; anything bigger is not a VESTA client.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
/// Per-connection commands in flight. Beyond this the session stops reading
/// until one finishes (backpressure, not an error).
const MAX_IN_FLIGHT: usize = 32;
/// `request_id` limit from the spec; longer ids are malformed.
const MAX_REQUEST_ID_CHARS: usize = 64;
/// Keeps NAT/Wi-Fi paths warm and detects dead peers.
const PING_EVERY: Duration = Duration::from_secs(25);

pub(crate) async fn upgrade(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    identity: Option<Extension<Identity>>,
) -> Response {
    // The identity layers never let a request without one this far.
    let Some(Extension(identity)) = identity else {
        return StatusCode::FORBIDDEN.into_response();
    };
    ws.max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_failed_upgrade(|error| tracing::debug!(%error, "websocket upgrade failed"))
        .on_upgrade(move |socket| async move {
            let mut commands = JoinSet::new();
            if let Err(error) = session(socket, state, identity, &mut commands).await {
                tracing::debug!(%error, "websocket session ended with an error");
            }
            // Commands already sent run to completion even if the client
            // went away (e.g. a Wi-Fi handoff right after tapping a button).
            commands.detach_all();
        })
}

/// Whether this session may ever hear about phones: an admin, or a phone
/// (which may be made an admin while connected; its role is checked again
/// for each message).
fn may_hear_about_phones(identity: &Identity) -> bool {
    matches!(identity.kind, IdentityKind::Phone { .. }) || identity.role == Role::Admin
}

/// The phone behind this session is no longer part of the home.
async fn close_removed(tx: &mut Sender) -> anyhow::Result<()> {
    let close = CloseFrame {
        code: close_code::POLICY,
        reason: "removed".into(),
    };
    // Best effort: the link closes the connection anyway.
    let _ = tx.send(Message::Close(Some(close))).await;
    Ok(())
}

type Sender = SplitSink<WebSocket, Message>;

async fn send(tx: &mut Sender, message: &ServerMessage) -> anyhow::Result<()> {
    let json = serde_json::to_string(message)?;
    tx.send(Message::Text(json.into())).await?;
    Ok(())
}

async fn session(
    socket: WebSocket,
    state: AppState,
    identity: Identity,
    commands: &mut JoinSet<CommandResult>,
) -> anyhow::Result<()> {
    let AppState {
        runtime,
        dashboards,
        phones,
        roles,
        notices,
        mut shutdown,
        ..
    } = state;
    let (mut tx, mut rx) = socket.split();

    // Subscribe before the snapshot so no update falls in between.
    let mut updates = runtime.subscribe();
    let mut dashboard_changes = dashboards.subscribe();
    let mut dashboard_open = true;
    let mut phone_events = if may_hear_about_phones(&identity) {
        phones.subscribe()
    } else {
        None
    };
    let mut pin_alerts = may_hear_about_phones(&identity).then(|| phones.pin_alerts());
    // Every session but a guest's may hear of the activity; a phone's role
    // is looked up again for each update.
    let mut activity_updates = Some(notices.activity().subscribe());
    let viewer = Viewer::of(&identity);
    send(&mut tx, &ServerMessage::Snapshot(runtime.snapshot())).await?;

    let mut keepalive = interval_at(Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        tokio::select! {
            incoming = rx.next(), if commands.len() < MAX_IN_FLIGHT => match incoming {
                Some(Ok(Message::Text(text))) => match parse(text.as_str()) {
                    Incoming::Command(request) => {
                        // The role as it is now, not as it was when the
                        // socket opened.
                        let Some(rights) = rights_now(&roles, &identity).await else {
                            return close_removed(&mut tx).await;
                        };
                        let runtime = runtime.clone();
                        let away = from_away(&identity);
                        commands.spawn(async move {
                            let confirmation = Confirmation::on_screen(&request);
                            let result = runtime.execute(&request, rights, confirmation, away).await;
                            CommandResult::new(request.request_id, result)
                        });
                    }
                    Incoming::Invalid(request_id) => {
                        let result = CommandResult::failed(request_id, CommandError::Unsupported);
                        send(&mut tx, &ServerMessage::CommandResult(result)).await?;
                    }
                    Incoming::Malformed => tracing::debug!("dropped malformed client message"),
                },
                Some(Ok(Message::Binary(_))) => tracing::debug!("dropped binary client message"),
                // Pongs are answered by the WebSocket layer.
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(error)) => return Err(error.into()),
            },
            update = updates.recv() => match update {
                Some(BusRecv::Event(update)) => send(&mut tx, &ServerMessage::from(update)).await?,
                Some(BusRecv::Resync) => {
                    tracing::debug!("client fell behind; sending a fresh snapshot");
                    send(&mut tx, &ServerMessage::Snapshot(runtime.snapshot())).await?;
                }
                None => return Ok(()),
            },
            changed = dashboard_changes.changed(), if dashboard_open => match changed {
                Ok(()) => {
                    let message = dashboard::changed_message(&dashboard_changes.borrow_and_update());
                    send(&mut tx, &ServerMessage::from(message)).await?;
                }
                // The dashboard service is gone (shutting down).
                Err(_) => dashboard_open = false,
            },
            message = phone_message(&mut phone_events), if phone_events.is_some() => {
                if let Some(message) = message {
                    match roles.current(&identity).await {
                        Some(role) if access::hears_about_phones(role) => {
                            send(&mut tx, &message).await?;
                        }
                        Some(_) => {}
                        // Removing a phone is announced: its own socket
                        // ends here.
                        None => return close_removed(&mut tx).await,
                    }
                }
            }
            alert = phones::next_pin_alert(&mut pin_alerts), if pin_alerts.is_some() => {
                if let Some(alert) = alert {
                    // Like the news about phones: admins only, as of now.
                    match roles.current(&identity).await {
                        Some(role) if access::hears_about_phones(role) => {
                            send(&mut tx, &alert).await?;
                        }
                        Some(_) => {}
                        None => return close_removed(&mut tx).await,
                    }
                }
            }
            update = activity_update(&mut activity_updates), if activity_updates.is_some() => {
                if let Some(update) = update {
                    let Some(role) = roles.current(&identity).await else {
                        return close_removed(&mut tx).await;
                    };
                    let told = Audience::of(&identity, role).and_then(|audience| {
                        notices.activity().update_for(
                            &viewer,
                            audience,
                            &update,
                            vesta_core::Timestamp::now(),
                        )
                    });
                    if let Some(told) = told {
                        send(&mut tx, &ServerMessage::from(told)).await?;
                    }
                }
            }
            Some(done) = commands.join_next() => match done {
                Ok(result) => send(&mut tx, &ServerMessage::CommandResult(result)).await?,
                Err(error) => tracing::warn!(%error, "command task failed"),
            },
            _ = keepalive.tick() => tx.send(Message::Ping(Default::default())).await?,
            _ = shutdown.changed() => {
                let close = CloseFrame {
                    code: close_code::AWAY,
                    reason: "hub shutting down".into(),
                };
                // Best effort: the client reconnects either way.
                let _ = tx.send(Message::Close(Some(close))).await;
                return Ok(());
            }
        }
    }
}

/// Whether the caller is a phone whose connection came in from away.
pub(crate) fn from_away(identity: &Identity) -> bool {
    matches!(identity.kind, IdentityKind::Phone { away: true, .. })
}

/// What the caller may send now; `None` once it is no longer part of the
/// home.
async fn rights_now(roles: &Roles, identity: &Identity) -> Option<CommandRights> {
    roles.current(identity).await.map(CommandRights::of)
}

/// The next thing to tell an admin about phones. `None`, with `events`
/// cleared, once the link is gone (shutting down).
async fn phone_message(
    events: &mut Option<broadcast::Receiver<LinkEvent>>,
) -> Option<ServerMessage> {
    match events.as_mut()?.recv().await {
        Ok(event) => Some(phones::message_for(event)),
        Err(broadcast::error::RecvError::Lagged(_)) => {
            tracing::debug!("admin session fell behind on phones; asking it to reload");
            Some(phones::resync_message())
        }
        Err(broadcast::error::RecvError::Closed) => {
            *events = None;
            None
        }
    }
}

/// The next change to the home's activity. A session that fell behind
/// is told to read the list again; `None`, with `updates` cleared, once
/// the record is gone (shutting down).
async fn activity_update(
    updates: &mut Option<broadcast::Receiver<activity::Update>>,
) -> Option<activity::Update> {
    match updates.as_mut()?.recv().await {
        Ok(update) => Some(update),
        Err(broadcast::error::RecvError::Lagged(_)) => {
            Some(activity::Update::Reload(activity::Removed::LAGGED))
        }
        Err(broadcast::error::RecvError::Closed) => {
            *updates = None;
            None
        }
    }
}

#[derive(Debug, PartialEq)]
enum Incoming {
    Command(CommandRequest),
    /// A command the Hub cannot understand (unknown capability, value out
    /// of range, bad target) but can answer, so the client's pending state
    /// resolves now instead of timing out.
    Invalid(String),
    /// Nothing usable to answer to.
    Malformed,
}

pub(crate) fn usable_request_id(id: &str) -> bool {
    !id.is_empty() && id.chars().count() <= MAX_REQUEST_ID_CHARS
}

fn parse(text: &str) -> Incoming {
    match serde_json::from_str::<ClientMessage>(text) {
        Ok(ClientMessage::Command(request)) if usable_request_id(&request.request_id) => {
            Incoming::Command(request)
        }
        Ok(ClientMessage::Command(_)) => Incoming::Malformed,
        Err(_) => {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
                return Incoming::Malformed;
            };
            let is_command =
                value.get("type").and_then(serde_json::Value::as_str) == Some("command");
            match value.get("request_id").and_then(serde_json::Value::as_str) {
                Some(id) if is_command && usable_request_id(id) => Incoming::Invalid(id.to_owned()),
                _ => Incoming::Malformed,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse_json(value: serde_json::Value) -> Incoming {
        parse(&value.to_string())
    }

    #[test]
    fn admins_and_phones_listen_for_phone_news() {
        assert!(may_hear_about_phones(&Identity::LOCAL_PANEL));
        assert!(may_hear_about_phones(&Identity::DEV));
        for role in [Role::Member, Role::Guest] {
            let session = Identity {
                kind: IdentityKind::LocalPanel,
                role,
            };
            assert!(!may_hear_about_phones(&session), "{role:?}");
            // A phone listens whatever its role, and each message is
            // checked against its role at that moment.
            let phone = Identity {
                kind: IdentityKind::Phone {
                    id: "phone-1".to_owned(),
                    away: false,
                },
                role,
            };
            assert!(may_hear_about_phones(&phone), "{role:?}");
        }
    }

    #[tokio::test]
    async fn link_events_become_messages_until_the_link_is_gone() {
        let (events, receiver) = broadcast::channel(2);
        let mut receiver = Some(receiver);
        events.send(LinkEvent::WindowClosed).unwrap();
        let message = phone_message(&mut receiver).await.unwrap();
        assert_eq!(
            serde_json::to_value(message).unwrap(),
            json!({ "type": "pairing_alert", "kind": "window_closed" })
        );

        // Three events in a buffer of two: the session is told to reload.
        for _ in 0..3 {
            events.send(LinkEvent::WindowClosed).unwrap();
        }
        let message = phone_message(&mut receiver).await.unwrap();
        assert_eq!(
            serde_json::to_value(message).unwrap(),
            json!({ "type": "phones_changed" })
        );

        drop(events);
        while phone_message(&mut receiver).await.is_some() {}
        assert!(receiver.is_none(), "stops listening once the link is gone");
        assert!(phone_message(&mut receiver).await.is_none());
    }

    #[test]
    fn parses_commands() {
        let incoming = parse_json(json!({
            "type": "command",
            "request_id": "c-1",
            "target": "living_room_fan/light",
            "command": { "capability": "level", "action": "set", "level": 50 }
        }));
        match incoming {
            Incoming::Command(request) => {
                assert_eq!(request.request_id, "c-1");
                assert!(!request.confirmed);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn answers_invalid_commands_that_have_a_request_id() {
        for bad in [
            json!({ "type": "command", "request_id": "c-2", "target": "living_room_fan/light",
                    "command": { "capability": "level", "action": "set", "level": 150 } }),
            json!({ "type": "command", "request_id": "c-2", "target": "Not A Target",
                    "command": { "capability": "on_off", "action": "on" } }),
            json!({ "type": "command", "request_id": "c-2", "target": "a/b",
                    "command": { "capability": "teleport", "action": "go" } }),
        ] {
            assert_eq!(parse_json(bad), Incoming::Invalid("c-2".to_owned()));
        }
    }

    #[test]
    fn drops_messages_without_a_usable_request_id() {
        let long_id = "x".repeat(MAX_REQUEST_ID_CHARS + 1);
        for bad in [
            "not json".to_owned(),
            json!({ "type": "hello" }).to_string(),
            json!({ "type": "command" }).to_string(),
            json!({ "type": "command", "request_id": 42 }).to_string(),
            json!({ "type": "subscribe", "request_id": "c-3" }).to_string(),
            json!({ "type": "command", "request_id": "", "target": "a/main",
                    "command": { "capability": "on_off", "action": "on" } })
            .to_string(),
            json!({ "type": "command", "request_id": long_id, "target": "a/main",
                    "command": { "capability": "on_off", "action": "on" } })
            .to_string(),
        ] {
            assert_eq!(parse(&bad), Incoming::Malformed, "{bad}");
        }
        let max_id = "é".repeat(MAX_REQUEST_ID_CHARS);
        assert!(matches!(
            parse_json(
                json!({ "type": "command", "request_id": max_id, "target": "a/main",
                               "command": { "capability": "on_off", "action": "on" } })
            ),
            Incoming::Command(_)
        ));
    }
}
