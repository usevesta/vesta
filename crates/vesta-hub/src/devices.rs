//! "Things" in the settings: the household renames the things of its home,
//! says which room they are in, and removes them, without ever editing a
//! file. Admins only.
//!
//! | Route | Body | Answer |
//! |---|---|---|
//! | `PATCH /api/v1/devices/{id}` | `DeviceUpdate` | `Device`, as every screen now sees it · `404 unknown_device` · `422 invalid_update`, `invalid_name`, `invalid_room`, `unknown_room`, `unknown_endpoint`, `kind_not_allowed` |
//! | `DELETE /api/v1/devices/{id}` | — | `204` · `404 unknown_device` |
//! | `GET /api/v1/devices/{id}/settings` | — | `DeviceSettings` · `404 unknown_device` |
//! | `PUT /api/v1/devices/{id}/settings` | `SettingsChange` | `DeviceSettings`, as they are now · `404 unknown_device` · `422 invalid_request`, `unknown_setting`, `invalid_setting`, `not_accepted` · `503 not_checked` · `429 try_later` · the settings PIN's refusals (`403 pin_not_set`, `pin_required`, `pin_wrong`, `pin_unknown`, `422 pin_invalid`, `429 pin_locked`) |
//!
//! Every route: `403 not_allowed` (not an admin), `415 json_required`,
//! `400 invalid_json`, `413` (bodies are a few names: 16 KiB at most),
//! `500 save_failed` (the change could not be saved: nothing changed).
//! Answers are `Cache-Control: no-store`; errors are `{ "error": "<code>" }`.
//!
//! - **Saved, then live** (`Runtime::update_device`,
//!   `Runtime::remove_device`): the change is saved through the home's
//!   `ConfigStore` first; only then does the home change, and every
//!   WebSocket session is sent a fresh `snapshot`. A failed save changes
//!   nothing. Requests run in a task of their own, so a panel that goes
//!   away mid-request never leaves a change saved but not live.
//! - **What can change** is presentation only: names, the room, and the
//!   kind a plain on/off part is shown as (light, plug, switch). What a
//!   device can do is reported by its driver and is not the household's
//!   to change.
//! - **Removing** stops the device's loop and takes it out of the saved
//!   config. Nothing is sent to the device: it keeps working with its own
//!   switch or app. Screens are not rewritten; a tile whose thing is gone
//!   shows it as no longer in the home.
//! - Answers carry a device as `GET /api/v1/devices` does: never its
//!   driver or its settings.
//! - **A device's settings** (`docs/architecture/device-settings.md`) are
//!   the few its driver lets the household change (`HouseholdSettings`,
//!   registered in `vesta-drivers`): switches, and secrets such as a key,
//!   shown only as whether they are set. Changing one takes the settings
//!   PIN, like adding someone who lives here. The driver applies and
//!   checks the change (a key, with the vendor's service); the Hub builds
//!   the driver with it, saves it, and starts the device again with it
//!   (`Runtime::change_settings`): every screen gets its new description.
//!   The body may hold a secret and the PIN: parse errors never quote it,
//!   and refusals are codes only.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRef, Path, Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch};
use axum::{Json, Router};
use vesta_core::{DeviceId, DeviceUpdate, SettingRefusal, SettingsChange};

use crate::auth::{Identity, Role};
use crate::dashboard::{error, is_json};
use crate::phones::Phones;
use crate::runtime::{ChangeError, Runtime, SettingsError};

/// Bodies are a few names.
const MAX_BODY_BYTES: usize = 16 * 1024;

/// What these routes need: the home, and the settings PIN.
#[derive(Clone)]
struct Things {
    runtime: Arc<Runtime>,
    phones: Arc<Phones>,
}

impl FromRef<Things> for Arc<Runtime> {
    fn from_ref(things: &Things) -> Self {
        Arc::clone(&things.runtime)
    }
}

pub(crate) fn routes<S>(runtime: Arc<Runtime>, phones: Arc<Phones>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/devices/{id}", patch(update).delete(remove))
        .route(
            "/api/v1/devices/{id}/settings",
            get(settings).put(change_settings),
        )
        .route_layer(middleware::from_fn(admins_only))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Things { runtime, phones })
}

/// Changing what is in the home is for admins, like the other settings.
/// The role comes from the identity the auth layer attached; without one
/// (which the auth layer never lets through) the answer is the same.
async fn admins_only(request: Request, next: Next) -> Response {
    let admin = request
        .extensions()
        .get::<Identity>()
        .is_some_and(|identity| identity.role == Role::Admin);
    let mut response = if admin {
        next.run(request).await
    } else {
        error(StatusCode::FORBIDDEN, "not_allowed", None)
    };
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn unknown_device() -> Response {
    error(StatusCode::NOT_FOUND, "unknown_device", None)
}

fn refused(change: ChangeError) -> Response {
    let unprocessable = |code| error(StatusCode::UNPROCESSABLE_ENTITY, code, None);
    match change {
        ChangeError::UnknownDevice => unknown_device(),
        ChangeError::UnknownEndpoint => unprocessable("unknown_endpoint"),
        ChangeError::InvalidName => unprocessable("invalid_name"),
        ChangeError::InvalidRoom => unprocessable("invalid_room"),
        ChangeError::UnknownRoom => unprocessable("unknown_room"),
        ChangeError::KindNotAllowed => unprocessable("kind_not_allowed"),
        ChangeError::Store(failure) => {
            // Details (paths, OS errors) stay in the Hub's log.
            tracing::error!(error = %format!("{failure:#}"), "could not save a change to the home's things");
            error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None)
        }
    }
}

fn settings_refused(refused: SettingsError) -> Response {
    let unprocessable = |code| error(StatusCode::UNPROCESSABLE_ENTITY, code, None);
    match refused {
        SettingsError::UnknownDevice => unknown_device(),
        SettingsError::Refused(SettingRefusal::UnknownSetting) => unprocessable("unknown_setting"),
        SettingsError::Refused(SettingRefusal::Invalid) => unprocessable("invalid_setting"),
        SettingsError::Refused(SettingRefusal::NotAccepted) => unprocessable("not_accepted"),
        SettingsError::Refused(SettingRefusal::Offline) => {
            error(StatusCode::SERVICE_UNAVAILABLE, "not_checked", None)
        }
        SettingsError::Refused(SettingRefusal::TryLater) => {
            error(StatusCode::TOO_MANY_REQUESTS, "try_later", None)
        }
        SettingsError::Store(failure) => {
            // Details (paths, OS errors) stay in the Hub's log.
            tracing::error!(error = %format!("{failure:#}"), "could not save a device's settings");
            error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None)
        }
    }
}

/// A task of its own failed: nothing is known to have changed.
fn task_failed(failure: &tokio::task::JoinError) -> Response {
    tracing::error!(error = %failure, "a change to the home's things failed");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", None)
}

/// `PATCH /api/v1/devices/{id}`.
async fn update(
    State(runtime): State<Arc<Runtime>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body: it never reaches the answer.
    let update: DeviceUpdate = match serde_json::from_slice(&bytes) {
        Ok(update) => update,
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_update", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    let Ok(id) = DeviceId::new(id) else {
        return unknown_device();
    };
    match tokio::spawn(async move { runtime.update_device(&id, update).await }).await {
        Ok(Ok(device)) => Json(device).into_response(),
        Ok(Err(change)) => refused(change),
        Err(failure) => task_failed(&failure),
    }
}

/// `GET /api/v1/devices/{id}/settings`.
async fn settings(State(runtime): State<Arc<Runtime>>, Path(id): Path<String>) -> Response {
    let Ok(id) = DeviceId::new(id) else {
        return unknown_device();
    };
    match runtime.device_settings(&id) {
        Ok(settings) => Json(settings).into_response(),
        Err(refused) => settings_refused(refused),
    }
}

/// `PUT /api/v1/devices/{id}/settings`.
async fn change_settings(
    State(things): State<Things>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    if !is_json(&headers) {
        return error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "json_required", None);
    }
    // Serde's message may quote the body (a key, the PIN): it never
    // reaches the answer or the log.
    let change: SettingsChange = match serde_json::from_slice(&bytes) {
        Ok(change) => change,
        Err(parse) if parse.is_data() => {
            return error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_request", None);
        }
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid_json", None),
    };
    let Ok(id) = DeviceId::new(id) else {
        return unknown_device();
    };
    // A device that is not here is said before the PIN is asked for.
    if let Err(refused) = things.runtime.device_settings(&id) {
        return settings_refused(refused);
    }
    let SettingsChange { pin, changes } = change;
    let Things { runtime, phones } = things;
    // In a task of its own: the PIN's count and the change both run to
    // their end even if the panel goes away.
    let done = tokio::spawn(async move {
        phones
            .require_pin(pin.as_deref())
            .await
            .map_err(IntoResponse::into_response)?;
        runtime
            .change_settings(&id, &changes)
            .await
            .map_err(settings_refused)
    })
    .await;
    match done {
        Ok(Ok(settings)) => Json(settings).into_response(),
        Ok(Err(refused)) => refused,
        Err(failure) => task_failed(&failure),
    }
}

/// `DELETE /api/v1/devices/{id}`.
async fn remove(State(runtime): State<Arc<Runtime>>, Path(id): Path<String>) -> Response {
    let Ok(id) = DeviceId::new(id) else {
        return unknown_device();
    };
    match tokio::spawn(async move { runtime.remove_device(&id).await }).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(change)) => refused(change),
        Err(failure) => task_failed(&failure),
    }
}

#[cfg(test)]
mod tests {
    use axum::Extension;
    use axum::body::Body;
    use axum::http::Method;
    use serde_json::{Value, json};
    use tokio::task::JoinSet;
    use tower::ServiceExt;
    use vesta_core::HubConfig;
    use vesta_drivers::Registry;

    use super::*;
    use crate::HubOptions;
    use crate::auth::IdentityKind;
    use crate::runtime::ConfigStore;

    const HOME: &str = r#"{
        "schema_version": 1,
        "home_name": "Test Home",
        "devices": [
            { "id": "desk_lamp", "name": "Desk lamp", "room": "study", "driver": "sim",
              "config": { "model": "light", "latency_ms": 0 } },
            { "id": "hall_plug", "name": "Hall plug", "driver": "sim",
              "config": { "model": "smart_plug", "latency_ms": 0 } }
        ]
    }"#;

    fn runtime(tasks: &mut JoinSet<()>) -> Arc<Runtime> {
        Runtime::start(
            &HubConfig::from_json(HOME).unwrap(),
            &Registry::builtin(),
            &HubOptions::default(),
            tasks,
        )
    }

    struct Answer {
        status: StatusCode,
        headers: HeaderMap,
        body: Value,
        text: String,
    }

    async fn call(
        runtime: &Arc<Runtime>,
        role: Option<Role>,
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        body: &str,
    ) -> Answer {
        let mut router: Router = routes(Arc::clone(runtime), Arc::new(Phones::new(None, None)));
        if let Some(role) = role {
            router = router.layer(Extension(Identity {
                kind: IdentityKind::LocalPanel,
                role,
            }));
        }
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            request = request.header("content-type", content_type);
        }
        let response = router
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        Answer {
            status,
            headers,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        }
    }

    async fn patch_as(runtime: &Arc<Runtime>, role: Role, uri: &str, body: Value) -> Answer {
        call(
            runtime,
            Some(role),
            Method::PATCH,
            uri,
            Some("application/json"),
            &body.to_string(),
        )
        .await
    }

    #[tokio::test]
    async fn only_admins_change_things() {
        let mut tasks = JoinSet::new();
        let runtime = runtime(&mut tasks);
        let before = serde_json::to_value(runtime.snapshot()).unwrap();
        for role in [Some(Role::Member), Some(Role::Guest), None] {
            for (method, uri) in [
                (Method::PATCH, "/api/v1/devices/desk_lamp"),
                (Method::DELETE, "/api/v1/devices/desk_lamp"),
                (Method::PATCH, "/api/v1/devices/nope"),
                (Method::DELETE, "/api/v1/devices/nope"),
            ] {
                let answer = call(
                    &runtime,
                    role,
                    method.clone(),
                    uri,
                    Some("application/json"),
                    r#"{ "name": "Mine now" }"#,
                )
                .await;
                assert_eq!(
                    answer.status,
                    StatusCode::FORBIDDEN,
                    "{role:?} {method} {uri}"
                );
                assert_eq!(answer.text, r#"{"error":"not_allowed"}"#);
                assert_eq!(answer.headers[CACHE_CONTROL], "no-store");
            }
        }
        // Only names and rooms are compared: devices come online meanwhile.
        let after = serde_json::to_value(runtime.snapshot()).unwrap();
        for (device, was) in after["devices"]
            .as_array()
            .unwrap()
            .iter()
            .zip(before["devices"].as_array().unwrap())
        {
            assert_eq!(device["name"], was["name"]);
            assert_eq!(device["room"], was["room"]);
        }
        assert_eq!(runtime.snapshot().devices.len(), 2, "nothing was removed");
        tasks.shutdown().await;
    }

    #[tokio::test]
    async fn admins_rename_move_and_remove() {
        let mut tasks = JoinSet::new();
        let runtime = runtime(&mut tasks);
        let renamed = patch_as(
            &runtime,
            Role::Admin,
            "/api/v1/devices/desk_lamp",
            json!({ "name": "Luz de lectura", "room": { "kind": "new", "name": "Estudio" } }),
        )
        .await;
        assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text);
        assert_eq!(renamed.headers[CACHE_CONTROL], "no-store");
        assert_eq!(renamed.body["id"], "desk_lamp");
        assert_eq!(renamed.body["name"], "Luz de lectura");
        assert_eq!(renamed.body["room"], "estudio");
        assert_eq!(renamed.body["endpoints"][0]["name"], "Luz de lectura");
        for hidden in ["\"driver\"", "\"config\"", "\"model\"", "latency_ms"] {
            assert!(
                !renamed.text.contains(hidden),
                "{hidden} in {}",
                renamed.text
            );
        }

        let removed = call(
            &runtime,
            Some(Role::Admin),
            Method::DELETE,
            "/api/v1/devices/hall_plug",
            None,
            "",
        )
        .await;
        assert_eq!(removed.status, StatusCode::NO_CONTENT);
        assert_eq!(removed.headers[CACHE_CONTROL], "no-store");
        let ids: Vec<String> = runtime
            .snapshot()
            .devices
            .iter()
            .map(|device| device.id.to_string())
            .collect();
        assert_eq!(ids, ["desk_lamp"]);
        tasks.shutdown().await;
    }

    #[tokio::test]
    async fn refusals_have_codes_and_change_nothing() {
        let mut tasks = JoinSet::new();
        let runtime = runtime(&mut tasks);
        let lamp = "/api/v1/devices/desk_lamp";
        for (uri, content_type, body, status, code) in [
            (
                "/api/v1/devices/nope",
                Some("application/json"),
                r#"{ "name": "X" }"#,
                StatusCode::NOT_FOUND,
                "unknown_device",
            ),
            (
                "/api/v1/devices/Not%20An%20Id",
                Some("application/json"),
                r#"{ "name": "X" }"#,
                StatusCode::NOT_FOUND,
                "unknown_device",
            ),
            (
                lamp,
                None,
                r#"{ "name": "X" }"#,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json_required",
            ),
            (
                lamp,
                Some("text/plain"),
                r#"{ "name": "X" }"#,
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "json_required",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "name": "#,
                StatusCode::BAD_REQUEST,
                "invalid_json",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "room": "study" }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_update",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "name": " " }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_name",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "name": "Desk\u200Blamp" }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_name",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "room": { "kind": "new", "name": "\u202Eydut" } }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_room",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "room": { "kind": "new", "name": "" } }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_room",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "room": { "kind": "existing", "id": "attic" } }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_room",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "endpoints": { "light": { "name": "X" } } }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_endpoint",
            ),
            (
                lamp,
                Some("application/json"),
                r#"{ "endpoints": { "main": { "type": "lock" } } }"#,
                StatusCode::UNPROCESSABLE_ENTITY,
                "kind_not_allowed",
            ),
        ] {
            let answer = call(
                &runtime,
                Some(Role::Admin),
                Method::PATCH,
                uri,
                content_type,
                body,
            )
            .await;
            assert_eq!(answer.status, status, "{uri} {body}");
            assert_eq!(answer.body, json!({ "error": code }), "{uri} {body}");
            assert!(!answer.text.contains("study"), "no echo of the body");
        }
        let large = format!(r#"{{ "name": "{}" }}"#, "x".repeat(MAX_BODY_BYTES));
        let answer = call(
            &runtime,
            Some(Role::Admin),
            Method::PATCH,
            lamp,
            Some("application/json"),
            &large,
        )
        .await;
        assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);

        for uri in ["/api/v1/devices/nope", "/api/v1/devices/Not%20An%20Id"] {
            let answer = call(&runtime, Some(Role::Admin), Method::DELETE, uri, None, "").await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND);
            assert_eq!(answer.body, json!({ "error": "unknown_device" }));
        }
        let lamp = &runtime.snapshot().devices[0];
        assert_eq!(
            (lamp.name.as_str(), lamp.room.as_ref().map(|r| r.as_str())),
            ("Desk lamp", Some("study"))
        );
        assert_eq!(runtime.snapshot().devices.len(), 2);
        tasks.shutdown().await;
    }

    struct Broken;

    impl ConfigStore for Broken {
        fn add_devices(&self, _devices: &[vesta_core::DeviceConfig]) -> anyhow::Result<()> {
            anyhow::bail!("/secret/path: disk full")
        }

        fn update_device(
            &self,
            _device: &vesta_core::DeviceConfig,
            _rooms: &std::collections::BTreeMap<vesta_core::RoomId, vesta_core::RoomConfig>,
        ) -> anyhow::Result<()> {
            anyhow::bail!("/secret/path: disk full")
        }

        fn remove_device(&self, _id: &DeviceId) -> anyhow::Result<()> {
            anyhow::bail!("/secret/path: disk full")
        }
    }

    #[tokio::test]
    async fn a_failed_save_answers_save_failed() {
        let mut tasks = JoinSet::new();
        let runtime = runtime(&mut tasks);
        runtime.set_store(Arc::new(Broken));
        let renamed = patch_as(
            &runtime,
            Role::Admin,
            "/api/v1/devices/desk_lamp",
            json!({ "name": "Luz de lectura" }),
        )
        .await;
        let removed = call(
            &runtime,
            Some(Role::Admin),
            Method::DELETE,
            "/api/v1/devices/hall_plug",
            None,
            "",
        )
        .await;
        for answer in [renamed, removed] {
            assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(answer.body, json!({ "error": "save_failed" }));
            assert!(!answer.text.contains("secret"), "details stay in the log");
        }
        let devices = runtime.snapshot().devices;
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "Desk lamp");
        tasks.shutdown().await;
    }
}
