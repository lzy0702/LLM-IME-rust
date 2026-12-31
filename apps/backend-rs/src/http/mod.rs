pub mod bind;
pub mod discovery;
pub mod guard;
pub mod routes_admin;
pub mod routes_ime;
pub mod state;

use std::sync::Arc;

use axum::middleware;
use axum::routing::{get, post};
use axum::Router;
use llm_ime_be_core::InferenceEngine;

pub use state::{
    default_devices, read_launch_config, sync_env_entries, sync_env_removal, AppState,
    DevicesProvider, EnvSyncResult, ExitCallback, HttpOptions, LaunchConfig, RestartSpawner,
    SettingsHub, SettingsSnapshot,
};

use guard::{pre_routing_guard_middleware, GuardConfig};

/// Builds the full Axum HTTP router covering all 17 routes + static assets,
/// wrapped with the 5-stage pre-routing loopback/Host/Origin/Bearer guard.
pub fn build_http_router<E: InferenceEngine + 'static>(state: Arc<AppState<E>>) -> Router {
    let guard_cfg = Arc::new(GuardConfig {
        bound_port: state.options.port,
        shared_secret: state.options.shared_secret.clone(),
    });

    Router::new()
        .route("/api/status", get(routes_admin::get_status::<E>))
        .route("/api/devices", get(routes_admin::get_devices::<E>))
        .route("/api/models", get(routes_admin::get_models::<E>))
        .route(
            "/api/settings",
            get(routes_admin::get_settings::<E>).post(routes_admin::post_settings::<E>),
        )
        .route(
            "/api/backend/restart",
            post(routes_admin::post_backend_restart::<E>),
        )
        .route(
            "/api/quit-for-update",
            post(routes_admin::post_quit_for_update::<E>),
        )
        .route("/api/candidates", post(routes_admin::post_candidates::<E>))
        .route("/api/commit", post(routes_admin::post_commit::<E>))
        .route("/api/userdata", get(routes_admin::get_userdata::<E>))
        .route("/api/context", get(routes_admin::get_context::<E>))
        .route("/api/inputlog", get(routes_admin::get_inputlog::<E>))
        .route("/api/learntext", post(routes_admin::post_learntext::<E>))
        .route("/api/ime/session", post(routes_ime::post_ime_session::<E>))
        .route("/api/ime/warmup", post(routes_ime::post_ime_warmup::<E>))
        .route(
            "/api/ime/candidates",
            post(routes_ime::post_ime_candidates::<E>),
        )
        .route("/api/ime/commit", post(routes_ime::post_ime_commit::<E>))
        .route("/api/ime/reset", post(routes_ime::post_ime_reset::<E>))
        .route("/api/ime/health", get(routes_ime::get_ime_health::<E>))
        .route("/assets/{*path}", get(routes_admin::get_asset::<E>))
        .fallback(get(routes_admin::get_index_fallback::<E>))
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            guard_cfg,
            pre_routing_guard_middleware,
        ))
}
