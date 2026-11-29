//! The full local endpoint: API routes behind the session layer and the
//! authorization layer, the login route, the UI (when the embedder provides
//! one) and the local-only guard in front of everything. (Paired phones get
//! the same API routes without the loopback parts: `tunnel.rs`.)

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::HeaderValue;
use axum::http::header::{REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS};
use axum::middleware;
use axum::response::Response;

use crate::assets::UiService;
use crate::auth::{self, Policy};
use crate::{access, api};

/// `api` is the router from [`api::router`]: every route in it needs an
/// identity unless it is listed as public in [`auth`], and the role that
/// `access.rs` asks for.
pub(crate) fn app(api: Router, policy: Arc<Policy>, ui: Option<UiService>) -> Router {
    // The last route layer runs first: who is calling, then what they may do.
    let api = api
        .route_layer(middleware::from_fn(access::authorize))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&policy),
            auth::require_identity,
        ));
    let mut app = api.merge(auth::routes(policy));
    if let Some(ui) = ui {
        app = app.fallback(move |request: Request| {
            let ui = ui.clone();
            async move { ui.respond(request.method(), request.uri()) }
        });
    }
    // The local-only guard covers the API, the login route and the UI.
    app.layer(middleware::map_response(security_headers))
        .layer(middleware::from_fn(api::local_only))
}

pub(crate) async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}
