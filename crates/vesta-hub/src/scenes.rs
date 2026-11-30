//! Scenes: saved lists of commands, sent **once** when someone asks
//! (`docs/architecture/scenes.md`).
//!
//! | Route | Who | Does |
//! |---|---|---|
//! | `GET /api/v1/scenes` | anyone of this home | `Scenes`: every scene |
//! | `POST /api/v1/scenes/capture` | admin | `CaptureScene` → `201` + `CapturedScene`: saves how the named endpoints are right now |
//! | `PATCH /api/v1/scenes/{id}` | admin | `SceneUpdate` (name, icon) → the `Scene` |
//! | `DELETE /api/v1/scenes/{id}` | admin | `204` |
//! | `POST /api/v1/scenes/{id}/activate` | admin, member | sends every step once → `SceneResult` |
//!
//! Who may call what is decided in `access.rs`; every handler here checks
//! the caller's role again (a second lock, as in `phones.rs`). A phone's
//! role is the one it has for this request (`tunnel.rs` looks it up each
//! time).
//!
//! Errors are `{ "error": "<code>" }`: `403 not_allowed`, `404
//! unknown_scene`, `409 too_many_scenes`, `422 invalid_name` (a typed name
//! the shared rule refuses: [`typed_scene_name`]), `422 invalid_scene`,
//! `422 nothing_to_save` (none of the endpoints has a state a scene can
//! hold), `500 save_failed`.
//!
//! The one-shot rule: activating a scene sends each step once through
//! [`Runtime::execute`], the same path as a tap on a widget, with the
//! caller's [`CommandRights`] and `confirmed: false`. The Hub keeps no
//! "expected state" and never sends a step again, so a wall switch pressed
//! afterwards simply wins (AGENTS.md rule 7). Steps run in order within a
//! device and side by side across devices; a device that does not respond
//! fails its own steps only.
//!
//! Things can be removed from the home while scenes still name them
//! (`devices.rs`). A scene file that names one still loads (a warning is
//! logged), saving a scene leaves it out (`skipped`), and activating sends
//! nothing to it and reports it in `SceneResult::missing`; the rest of the
//! scene runs.
//!
//! Scenes never hold sensitive commands and never touch what guards access
//! to the home, EV chargers or robot vacuums. That is enforced three times:
//! capture only stores [`Capabilities::restore_commands`], a `scenes.json`
//! with anything else does not load ([`Scenes::validate`]), and every step
//! is checked against its endpoint's type right before it runs
//! ([`SceneStep::allowed_on`]), on top of the runtime's own refusal of
//! unconfirmed sensitive commands.
//!
//! Where scenes are kept is a [`SceneStore`]: a [`JsonFileStore`] for
//! `scenes.json` next to the dashboard file, [`MemoryStore`] for `--dev` and
//! tests.
//!
//! [`Capabilities::restore_commands`]: vesta_core::Capabilities::restore_commands

use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use anyhow::Context;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use vesta_core::{
    CaptureScene, CapturedScene, CommandError, CommandRequest, Confirmation, DeviceId,
    RejectReason, Scene, SceneError, SceneFailure, SceneId, SceneResult, SceneStep, SceneUpdate,
    Scenes, Target, typed_scene_name, valid_scene_icon,
};

use crate::access::CommandRights;
use crate::auth::{Identity, Role};
use crate::dashboard::{JsonFileStore, MemoryStore, error, write_atomically};
use crate::runtime::Runtime;

/// Largest accepted request body. A capture names a few dozen endpoints.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Durable storage for the home's scenes.
pub trait SceneStore: Send + Sync + 'static {
    /// Stores `scenes` so they survive a restart. Called on a blocking
    /// thread, one save at a time. On error nothing may have changed.
    fn save(&self, scenes: &Scenes) -> anyhow::Result<()>;
}

/// Keeps scenes in memory only (`vesta-hubd --dev`, tests).
impl SceneStore for MemoryStore {
    fn save(&self, _scenes: &Scenes) -> anyhow::Result<()> {
        Ok(())
    }
}

/// Writes `scenes.json` atomically, like the dashboard.
impl SceneStore for JsonFileStore {
    fn save(&self, scenes: &Scenes) -> anyhow::Result<()> {
        let mut json = serde_json::to_vec_pretty(scenes).context("could not encode scenes")?;
        json.push(b'\n');
        write_atomically(self.path(), &json)
            .with_context(|| format!("could not write {}", self.path().display()))
    }
}

/// Reads a `scenes.json`. A file that does not exist yet is a home without
/// scenes; a file that cannot be read or is not valid is an error (it is
/// never replaced silently).
pub fn load_scenes(path: &Path) -> anyhow::Result<Scenes> {
    match std::fs::read_to_string(path) {
        Ok(json) => Scenes::from_json(&json).with_context(|| format!("invalid {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Scenes::default()),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Why a change to the scenes did not happen.
#[derive(Debug)]
enum EditError {
    UnknownScene,
    Invalid(SceneError),
    Store(anyhow::Error),
}

/// The home's scenes and the one place that changes them.
pub(crate) struct SceneBook {
    /// Never held across an `.await`.
    current: RwLock<Arc<Scenes>>,
    store: RwLock<Arc<dyn SceneStore>>,
    /// Serializes changes, so two edits never overwrite each other.
    saving: Mutex<()>,
}

impl SceneBook {
    /// No scenes, kept in memory until [`SceneBook::load`].
    pub(crate) fn new() -> Self {
        Self {
            current: RwLock::new(Arc::new(Scenes::default())),
            store: RwLock::new(Arc::new(MemoryStore)),
            saving: Mutex::new(()),
        }
    }

    /// Replaces the scenes with `scenes` (already validated) and saves
    /// later changes to `store`.
    pub(crate) fn load(&self, scenes: Scenes, store: Arc<dyn SceneStore>) {
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = store;
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(scenes);
    }

    fn current(&self) -> Arc<Scenes> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Applies `edit` to a copy of the scenes, validates the result, stores
    /// it durably and only then serves it.
    async fn change<T>(
        &self,
        edit: impl FnOnce(&mut Scenes) -> Result<T, EditError>,
    ) -> Result<T, EditError> {
        let _saving = self.saving.lock().await;
        let mut scenes = Scenes::clone(&self.current());
        let output = edit(&mut scenes)?;
        scenes.validate().map_err(EditError::Invalid)?;

        let scenes = Arc::new(scenes);
        let store = Arc::clone(&*self.store.read().unwrap_or_else(PoisonError::into_inner));
        let to_store = Arc::clone(&scenes);
        tokio::task::spawn_blocking(move || store.save(&to_store))
            .await
            .context("scene store task failed")
            .and_then(|stored| stored)
            .map_err(EditError::Store)?;

        *self.current.write().unwrap_or_else(PoisonError::into_inner) = scenes;
        Ok(output)
    }
}

/// Logs steps that will never run: endpoints that do not exist (the device
/// may be gone) and steps a scene may not send to that kind of endpoint
/// (only possible in a file edited by hand). They are refused when the
/// scene runs.
pub(crate) fn warn_unusable_steps(scenes: &Scenes, runtime: &Runtime) {
    for scene in &scenes.scenes {
        for step in &scene.steps {
            match runtime.endpoint(&step.target, |_, endpoint| endpoint.endpoint_type) {
                None => tracing::warn!(
                    scene = %scene.id,
                    endpoint = %step.target,
                    "scene refers to an endpoint that does not exist"
                ),
                Some(endpoint_type) if !step.allowed_on(endpoint_type) => tracing::warn!(
                    scene = %scene.id,
                    endpoint = %step.target,
                    "scene holds a step that is not allowed on this endpoint; it will not run"
                ),
                Some(_) => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Capturing and running
// ---------------------------------------------------------------------------

/// The steps that reproduce how `targets` are right now, and the targets
/// that have none: unknown, not responding, in a state the Hub does not
/// know, or something a scene never touches.
fn capture_steps(runtime: &Runtime, targets: &[Target]) -> (Vec<SceneStep>, Vec<Target>) {
    let mut steps = Vec::new();
    let mut skipped = Vec::new();
    let mut seen = BTreeSet::new();
    for target in targets {
        if !seen.insert(target) {
            continue;
        }
        let commands = runtime
            .endpoint(target, |device, endpoint| {
                // An offline device keeps its last state, but that is not
                // "how it is now".
                if device.online {
                    endpoint
                        .capabilities
                        .restore_commands(endpoint.endpoint_type)
                } else {
                    Vec::new()
                }
            })
            .unwrap_or_default();
        if commands.is_empty() {
            skipped.push(target.clone());
        }
        steps.extend(commands.into_iter().map(|command| SceneStep {
            target: target.clone(),
            command,
        }));
    }
    (steps, skipped)
}

/// Sends one step, once, the way a tap on a widget by the same caller
/// would (never confirmed, so the runtime refuses anything sensitive too).
async fn run_step(
    runtime: &Runtime,
    rights: CommandRights,
    scene: &SceneId,
    step: &SceneStep,
) -> Result<(), StepError> {
    let Some(endpoint_type) = runtime.endpoint(&step.target, |_, endpoint| endpoint.endpoint_type)
    else {
        // Removed from the home since the scene was saved (or never there).
        return Err(StepError::Missing);
    };
    if !step.allowed_on(endpoint_type) {
        tracing::warn!(%scene, endpoint = %step.target, "refused a scene step that is not allowed");
        return Err(StepError::Command(CommandError::Rejected {
            reason: RejectReason::NotAllowed,
        }));
    }
    runtime
        .execute(
            &CommandRequest {
                request_id: format!("scene-{scene}"),
                target: step.target.clone(),
                command: step.command.clone(),
                confirmed: false,
            },
            rights,
            // Scenes never hold a sensitive step (checked above and when
            // saved).
            Confirmation::None,
            false,
        )
        .await
        .map_err(StepError::Command)
}

/// Why one step was not taken.
enum StepError {
    /// The endpoint is no longer in the home: nothing was sent.
    Missing,
    /// The endpoint is there and did not take the command.
    Command(CommandError),
}

/// What became of one device's steps.
#[derive(Default)]
struct DeviceOutcome {
    failed: Vec<SceneFailure>,
    missing: Vec<Target>,
}

impl DeviceOutcome {
    fn done_with(&self, target: &Target) -> bool {
        self.missing.contains(target) || self.failed.iter().any(|failure| &failure.target == target)
    }
}

/// One device's steps, in order. After a step fails, the rest of that
/// endpoint's steps are not sent; after `offline` or `timeout`, neither is
/// anything else for the device (it would only wait for the same answer).
/// An endpoint that is no longer in the home is reported as missing, and
/// the device's other endpoints still get theirs.
async fn run_device(
    runtime: Arc<Runtime>,
    rights: CommandRights,
    scene: SceneId,
    steps: Vec<SceneStep>,
) -> DeviceOutcome {
    let mut outcome = DeviceOutcome::default();
    let mut unreachable: Option<CommandError> = None;
    for step in &steps {
        if outcome.done_with(&step.target) {
            continue;
        }
        let result = match &unreachable {
            Some(error) => Err(StepError::Command(error.clone())),
            None => run_step(&runtime, rights, &scene, step).await,
        };
        match result {
            Ok(()) => {}
            Err(StepError::Missing) => outcome.missing.push(step.target.clone()),
            Err(StepError::Command(error)) => {
                if matches!(error, CommandError::Offline | CommandError::Timeout) {
                    unreachable = Some(error.clone());
                }
                outcome.failed.push(SceneFailure {
                    target: step.target.clone(),
                    error,
                });
            }
        }
    }
    outcome
}

/// Sends every step of `scene` once, for a caller with `rights`: in order
/// within a device, devices side by side. Nothing is retried and nothing
/// is remembered afterwards.
pub(crate) async fn run(
    runtime: Arc<Runtime>,
    rights: CommandRights,
    scene: &Scene,
) -> SceneResult {
    let mut by_device: Vec<(DeviceId, Vec<SceneStep>)> = Vec::new();
    for step in &scene.steps {
        let device = step.target.device();
        match by_device.iter_mut().find(|(id, _)| id == device) {
            Some((_, steps)) => steps.push(step.clone()),
            None => by_device.push((device.clone(), vec![step.clone()])),
        }
    }
    let targets = scene.targets();

    let mut devices = JoinSet::new();
    for (_, steps) in by_device {
        devices.spawn(run_device(
            Arc::clone(&runtime),
            rights,
            scene.id.clone(),
            steps,
        ));
    }
    let mut failed = Vec::new();
    let mut missing = Vec::new();
    while let Some(done) = devices.join_next().await {
        match done {
            Ok(outcome) => {
                failed.extend(outcome.failed);
                missing.extend(outcome.missing);
            }
            Err(error) => tracing::error!(scene = %scene.id, %error, "scene task failed"),
        }
    }
    // In the scene's own order, whichever device answered first.
    let order = |of: &Target| targets.iter().position(|target| *target == of);
    failed.sort_by_key(|failure: &SceneFailure| order(&failure.target));
    missing.sort_by_key(|target: &Target| order(target));
    tracing::info!(
        scene = %scene.id,
        endpoints = targets.len(),
        failed = failed.len(),
        missing = missing.len(),
        "scene activated"
    );
    SceneResult {
        scene_id: scene.id.clone(),
        targets: u32::try_from(targets.len()).unwrap_or(u32::MAX),
        failed,
        missing,
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

/// Changing scenes (saving, renaming, deleting) is for admins. The same
/// decision as `access.rs` (`Access::Settings`), taken again here.
const fn may_edit(role: Role) -> bool {
    matches!(role, Role::Admin)
}

/// Using a scene is for the household: admins and members, not guests
/// (`Access::Household` in `access.rs`).
const fn may_activate(role: Role) -> bool {
    matches!(role, Role::Admin | Role::Member)
}

/// What the scene routes work with.
#[derive(Clone)]
struct Ctx {
    book: Arc<SceneBook>,
    runtime: Arc<Runtime>,
}

pub(crate) fn routes<S>(book: Arc<SceneBook>, runtime: Arc<Runtime>) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/api/v1/scenes", get(list))
        .route("/api/v1/scenes/capture", post(capture))
        .route("/api/v1/scenes/{id}", patch(update).delete(delete))
        .route("/api/v1/scenes/{id}/activate", post(activate))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(Ctx { book, runtime })
}

/// The caller's role, from the identity the session layer (or, for a
/// phone, the link) attached to this request. Without one (which those
/// layers never let through) nothing here is allowed.
fn role_of(identity: Option<Extension<Identity>>) -> Option<Role> {
    identity.map(|Extension(identity)| identity.role)
}

fn not_allowed() -> Response {
    error(StatusCode::FORBIDDEN, "not_allowed", None)
}

fn invalid(message: impl Into<String>) -> Response {
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_scene",
        Some(message.into()),
    )
}

/// A typed name the shared rule refuses (as for phones and things).
fn invalid_name() -> Response {
    error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_name", None)
}

fn edit_error(edit: EditError) -> Response {
    match edit {
        EditError::UnknownScene => error(StatusCode::NOT_FOUND, "unknown_scene", None),
        EditError::Invalid(SceneError::TooManyScenes { .. }) => {
            error(StatusCode::CONFLICT, "too_many_scenes", None)
        }
        EditError::Invalid(reason) => invalid(reason.to_string()),
        EditError::Store(store_error) => {
            // Details (paths, OS errors) stay in the Hub's log.
            tracing::error!(error = %format!("{store_error:#}"), "could not save the scenes");
            error(StatusCode::INTERNAL_SERVER_ERROR, "save_failed", None)
        }
    }
}

fn bad_body(rejection: &JsonRejection) -> Response {
    error(
        rejection.status(),
        "invalid_request",
        Some(rejection.body_text()),
    )
}

/// `GET /api/v1/scenes`.
async fn list(State(ctx): State<Ctx>, identity: Option<Extension<Identity>>) -> Response {
    if role_of(identity).is_none() {
        return not_allowed();
    }
    Json(&*ctx.book.current()).into_response()
}

/// `POST /api/v1/scenes/capture`.
async fn capture(
    State(ctx): State<Ctx>,
    identity: Option<Extension<Identity>>,
    body: Result<Json<CaptureScene>, JsonRejection>,
) -> Response {
    if !role_of(identity).is_some_and(may_edit) {
        return not_allowed();
    }
    let request = match body {
        Ok(Json(request)) => request,
        Err(rejection) => return bad_body(&rejection),
    };
    let Some(name) = typed_scene_name(&request.name) else {
        return invalid_name();
    };
    if request
        .icon
        .as_deref()
        .is_some_and(|icon| !valid_scene_icon(icon))
    {
        return invalid("the icon is not a valid icon name");
    }
    let (steps, skipped) = capture_steps(&ctx.runtime, &request.targets);
    if steps.is_empty() {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "nothing_to_save", None);
    }
    let icon = request.icon;
    let saved = ctx
        .book
        .change(move |scenes| {
            let scene = Scene {
                id: scenes.new_id(&name),
                name,
                icon,
                steps,
            };
            scenes.scenes.push(scene.clone());
            Ok(scene)
        })
        .await;
    match saved {
        Ok(scene) => {
            tracing::info!(scene = %scene.id, steps = scene.steps.len(), "scene saved");
            (StatusCode::CREATED, Json(CapturedScene { scene, skipped })).into_response()
        }
        Err(edit) => edit_error(edit),
    }
}

/// `PATCH /api/v1/scenes/{id}`.
async fn update(
    State(ctx): State<Ctx>,
    identity: Option<Extension<Identity>>,
    UrlPath(id): UrlPath<SceneId>,
    body: Result<Json<SceneUpdate>, JsonRejection>,
) -> Response {
    if !role_of(identity).is_some_and(may_edit) {
        return not_allowed();
    }
    let update = match body {
        Ok(Json(update)) => update,
        Err(rejection) => return bad_body(&rejection),
    };
    let name = match update.name.as_deref().map(typed_scene_name) {
        Some(None) => return invalid_name(),
        Some(Some(name)) => Some(name),
        None => None,
    };
    let icon = update.icon;
    let changed = ctx
        .book
        .change(move |scenes| {
            let scene = scenes
                .scenes
                .iter_mut()
                .find(|scene| scene.id == id)
                .ok_or(EditError::UnknownScene)?;
            if let Some(name) = name {
                scene.name = name;
            }
            if let Some(icon) = icon {
                scene.icon = Some(icon);
            }
            Ok(scene.clone())
        })
        .await;
    match changed {
        Ok(scene) => Json(scene).into_response(),
        Err(edit) => edit_error(edit),
    }
}

/// `DELETE /api/v1/scenes/{id}`.
async fn delete(
    State(ctx): State<Ctx>,
    identity: Option<Extension<Identity>>,
    UrlPath(id): UrlPath<SceneId>,
) -> Response {
    if !role_of(identity).is_some_and(may_edit) {
        return not_allowed();
    }
    let deleted = ctx
        .book
        .change(move |scenes| {
            let before = scenes.scenes.len();
            scenes.scenes.retain(|scene| scene.id != id);
            if scenes.scenes.len() == before {
                Err(EditError::UnknownScene)
            } else {
                Ok(())
            }
        })
        .await;
    match deleted {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(edit) => edit_error(edit),
    }
}

/// `POST /api/v1/scenes/{id}/activate`.
async fn activate(
    State(ctx): State<Ctx>,
    identity: Option<Extension<Identity>>,
    UrlPath(id): UrlPath<SceneId>,
) -> Response {
    let Some(role) = role_of(identity).filter(|role| may_activate(*role)) else {
        return not_allowed();
    };
    // Every step goes through the same checks as the caller's own taps.
    let rights = CommandRights::of(role);
    let scenes = ctx.book.current();
    let Some(scene) = scenes.get(&id).cloned() else {
        return error(StatusCode::NOT_FOUND, "unknown_scene", None);
    };
    // Its own task: a scene someone started runs to the end even if their
    // phone drops the connection right after the tap.
    let runtime = Arc::clone(&ctx.runtime);
    let running = tokio::spawn(async move { run(runtime, rights, &scene).await });
    match running.await {
        Ok(result) => Json(result).into_response(),
        Err(join_error) => {
            tracing::error!(error = %join_error, "scene task failed");
            error(StatusCode::INTERNAL_SERVER_ERROR, "scene_failed", None)
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vesta_core::HubConfig;

    use super::*;
    use crate::HubOptions;
    use crate::access::{self, Access};
    use crate::auth::IdentityKind;

    const HOME: &str = r#"{
      "schema_version": 1,
      "home_name": "Test Home",
      "devices": [
        { "id": "living_room_light", "name": "Living Room Light", "room": "living_room",
          "driver": "sim", "config": { "model": "light", "latency_ms": 1 } }
      ]
    }"#;

    const SCENES: &str = r#"{ "schema_version": 1, "scenes": [{
      "id": "good_night", "name": "Good night",
      "steps": [{ "target": "living_room_light/main",
                  "command": { "capability": "on_off", "action": "off" } }]
    }] }"#;

    #[test]
    fn roles() {
        assert!(may_edit(Role::Admin));
        assert!(!may_edit(Role::Member));
        assert!(!may_edit(Role::Guest));
        assert!(may_activate(Role::Admin));
        assert!(may_activate(Role::Member));
        assert!(!may_activate(Role::Guest));
    }

    /// The handlers' own check says what `access.rs` says.
    #[test]
    fn the_second_lock_matches_the_route_table() {
        let edits = [
            (Method::POST, "/api/v1/scenes/capture"),
            (Method::PATCH, "/api/v1/scenes/{id}"),
            (Method::DELETE, "/api/v1/scenes/{id}"),
        ];
        let activate = access::route_access(&Method::POST, "/api/v1/scenes/{id}/activate");
        assert_eq!(activate, Access::Household);
        assert_eq!(
            access::route_access(&Method::GET, "/api/v1/scenes"),
            Access::Home
        );
        for role in [Role::Admin, Role::Member, Role::Guest] {
            for (method, path) in &edits {
                let access = access::route_access(method, path);
                assert_eq!(
                    access::may(role, access),
                    may_edit(role),
                    "{role:?} {method}"
                );
            }
            assert_eq!(access::may(role, activate), may_activate(role), "{role:?}");
        }
    }

    /// The scene routes without the session and authorization layers, as
    /// `role` (no identity at all for `None`).
    fn router_as(role: Option<Role>, tasks: &mut JoinSet<()>) -> Router {
        let config = HubConfig::from_json(HOME).unwrap();
        let runtime = Runtime::start(
            &config,
            &vesta_drivers::Registry::builtin(),
            &HubOptions::default(),
            tasks,
        );
        let book = Arc::new(SceneBook::new());
        book.load(Scenes::from_json(SCENES).unwrap(), Arc::new(MemoryStore));
        let router = routes::<()>(book, runtime);
        match role {
            Some(role) => router.layer(Extension(Identity {
                kind: IdentityKind::LocalPanel,
                role,
            })),
            None => router,
        }
    }

    async fn call(
        router: &Router,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        let body = match body {
            Some(body) => {
                request = request.header("content-type", "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response = router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn capture_body() -> Value {
        json!({ "name": "Movie", "targets": ["living_room_light/main"] })
    }

    #[tokio::test]
    async fn members_use_scenes_but_do_not_change_them() {
        let mut tasks = JoinSet::new();
        let router = router_as(Some(Role::Member), &mut tasks);

        let (status, body) = call(&router, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["scenes"][0]["id"], "good_night");

        let (status, body) = call(
            &router,
            Method::POST,
            "/api/v1/scenes/good_night/activate",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["scene_id"], "good_night");

        for (method, uri, payload) in [
            (Method::POST, "/api/v1/scenes/capture", Some(capture_body())),
            (
                Method::PATCH,
                "/api/v1/scenes/good_night",
                Some(json!({ "name": "Night" })),
            ),
            (Method::DELETE, "/api/v1/scenes/good_night", None),
        ] {
            let (status, body) = call(&router, method.clone(), uri, payload).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(body["error"], "not_allowed");
        }
        // Nothing changed.
        let (_, body) = call(&router, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(body["scenes"].as_array().unwrap().len(), 1);
        assert_eq!(body["scenes"][0]["name"], "Good night");
    }

    #[tokio::test]
    async fn guests_can_only_look() {
        let mut tasks = JoinSet::new();
        let router = router_as(Some(Role::Guest), &mut tasks);

        let (status, _) = call(&router, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(status, StatusCode::OK);
        for (method, uri, payload) in [
            (Method::POST, "/api/v1/scenes/good_night/activate", None),
            (Method::POST, "/api/v1/scenes/capture", Some(capture_body())),
            (Method::DELETE, "/api/v1/scenes/good_night", None),
        ] {
            let (status, body) = call(&router, method.clone(), uri, payload).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(body["error"], "not_allowed");
        }
    }

    #[tokio::test]
    async fn admins_rename_and_delete() {
        let mut tasks = JoinSet::new();
        let router = router_as(Some(Role::Admin), &mut tasks);

        let (status, body) = call(
            &router,
            Method::PATCH,
            "/api/v1/scenes/good_night",
            Some(json!({ "name": "  Night  ", "icon": "moon" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["name"], "Night");
        assert_eq!(body["icon"], "moon");
        assert_eq!(body["id"], "good_night", "the id never changes");

        // A typed name follows the rule for every name: refused, not cleaned.
        for refused in ["   ", "Night\u{200B}", "\u{202E}thgiN", "Ni\nght"] {
            let (status, body) = call(
                &router,
                Method::PATCH,
                "/api/v1/scenes/good_night",
                Some(json!({ "name": refused })),
            )
            .await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{refused:?}");
            assert_eq!(body["error"], "invalid_name");
        }
        let (_, body) = call(&router, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(body["scenes"][0]["name"], "Night", "nothing changed");

        let (status, body) = call(
            &router,
            Method::PATCH,
            "/api/v1/scenes/missing",
            Some(json!({ "name": "Night" })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["error"], "unknown_scene");

        let (status, _) = call(&router, Method::DELETE, "/api/v1/scenes/good_night", None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = call(&router, Method::DELETE, "/api/v1/scenes/good_night", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(
            &router,
            Method::POST,
            "/api/v1/scenes/good_night/activate",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, body) = call(&router, Method::GET, "/api/v1/scenes", None).await;
        assert_eq!(body, json!({ "schema_version": 1, "scenes": [] }));
    }

    #[tokio::test]
    async fn without_an_identity_nothing_is_allowed() {
        let mut tasks = JoinSet::new();
        let router = router_as(None, &mut tasks);
        for (method, uri, payload) in [
            (Method::GET, "/api/v1/scenes", None),
            (Method::POST, "/api/v1/scenes/good_night/activate", None),
            (Method::POST, "/api/v1/scenes/capture", Some(capture_body())),
            (
                Method::PATCH,
                "/api/v1/scenes/good_night",
                Some(json!({ "name": "Night" })),
            ),
            (Method::DELETE, "/api/v1/scenes/good_night", None),
        ] {
            let (status, body) = call(&router, method.clone(), uri, payload).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(body["error"], "not_allowed");
        }
    }

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("vesta-hub-scenes-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scenes_file_round_trips_and_a_missing_one_is_empty() {
        let dir = TempDir::new("file");
        let path = dir.0.join("scenes.json");
        assert_eq!(load_scenes(&path).unwrap(), Scenes::default());

        let scenes = Scenes::from_json(SCENES).unwrap();
        SceneStore::save(&JsonFileStore::new(&path), &scenes).unwrap();
        assert_eq!(load_scenes(&path).unwrap(), scenes);
        let names: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["scenes.json"], "no temporary file left behind");
    }

    #[test]
    fn a_broken_scenes_file_is_an_error_not_an_empty_home() {
        let dir = TempDir::new("broken");
        let path = dir.0.join("scenes.json");
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load_scenes(&path).is_err());

        // Written by hand: a scene that would open the front door.
        let unsafe_scene = json!({ "schema_version": 1, "scenes": [{
            "id": "welcome", "name": "Welcome",
            "steps": [{ "target": "front_door_strike/main",
                        "command": { "capability": "trigger", "action": "fire" } }]
        }] });
        std::fs::write(&path, unsafe_scene.to_string()).unwrap();
        let error = load_scenes(&path).unwrap_err();
        assert!(format!("{error:#}").contains("trigger"), "{error:#}");
    }
}
