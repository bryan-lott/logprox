use crate::config::ConfigHolder;
use axum::{
    body::Body,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json;
use std::sync::Arc;

pub async fn get_health_check() -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .body(Body::from("OK"))
        .unwrap()
}

pub async fn get_config(State(config): State<Arc<ConfigHolder>>) -> impl IntoResponse {
    let config = config.get();
    (
        StatusCode::OK,
        [("content-type", "application/json")],
        serde_json::to_string_pretty(&*config).unwrap(),
    )
}

pub async fn reload_config(State(config): State<Arc<ConfigHolder>>) -> impl IntoResponse {
    match config.reload() {
        Ok(_) => (StatusCode::OK, "Configuration reloaded successfully".to_string()),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Failed to reload configuration: {}", e),
        ),
    }
}

pub async fn get_config_docs() -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "text/plain; charset=utf-8")],
        include_str!("../../config_docs.md"),
    )
}

/// Who may call the admin endpoints (`/config`, `/config/reload`).
///
/// With a token, callers must send `Authorization: Bearer <token>`. Without one the admin
/// endpoints are disabled: a client-address check can't tell a local admin from a same-host
/// reverse proxy, or from this proxy forwarding a request to itself.
#[derive(Clone, Debug, Default)]
pub struct AdminAuth {
    pub token: Option<String>,
}

impl AdminAuth {
    /// Reads the token from `LOGPROX_ADMIN_TOKEN` (unset or empty disables the admin endpoints).
    pub fn from_env() -> Self {
        Self {
            token: std::env::var("LOGPROX_ADMIN_TOKEN").ok().filter(|t| !t.is_empty()),
        }
    }
}

/// Middleware for the admin routes; see [`AdminAuth`] for the rules.
pub async fn require_admin(
    State(auth): State<AdminAuth>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(token) = &auth.token else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let presented = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, credentials)| credentials);
    if presented.is_some_and(|p| constant_time_eq(p.as_bytes(), token.as_bytes())) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

/// Compares two byte strings in time that depends only on their lengths.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
