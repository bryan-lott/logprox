//! # LogProx
//!
//! An HTTP proxy with conditional request logging, request dropping, and response logging,
//! all driven by regex-based rules in a YAML config file.
//!
//! ## Proxy URL format
//!
//! Clients send requests to LogProx with the upstream URL embedded in the path:
//!
//! ```text
//! http://localhost:3000/https://api.example.com/v1/users
//!                      ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ upstream URL
//! ```
//!
//! ## Embedding
//!
//! LogProx is primarily used as a standalone binary (`cargo run` / `./logprox`), but the
//! axum handlers are public so you can embed it into a larger axum application:
//!
//! ```rust,no_run
//! use axum::{Router, routing::get};
//! use logprox::{config::{Config, ConfigHolder}, proxy_handler, get_health_check};
//! use std::sync::Arc;
//!
//! #[tokio::main]
//! async fn main() {
//!     let config = Config::from_file("config.yaml").unwrap();
//!     let state = Arc::new(ConfigHolder::new(config));
//!     let app: Router = Router::new()
//!         .route("/health", get(get_health_check))
//!         .fallback(proxy_handler)
//!         .with_state(state);
//!     // axum::serve(listener, app).await.unwrap();
//! }
//! ```
//!
//! ## Configuration
//!
//! See [`config::Config`] and the `/config/docs` endpoint (served by [`get_config_docs`])
//! for full configuration reference.

pub mod config;
pub mod handlers;
#[doc(hidden)]
pub mod timefmt;

pub use handlers::{get_config, get_config_docs, get_health_check, proxy_handler, reload_config, AdminAuth};

use axum::routing::{get, post};
use std::sync::Arc;

/// The full LogProx router: health check, config endpoints and the proxy fallback.
/// The admin endpoints need a token in `admin`; see [`AdminAuth`].
pub fn router(config: Arc<config::ConfigHolder>, admin: AdminAuth) -> axum::Router {
    let admin_routes = axum::Router::new()
        .route("/config", get(get_config))
        .route("/config/reload", post(reload_config))
        .route_layer(axum::middleware::from_fn_with_state(admin, handlers::require_admin));
    axum::Router::new()
        .route("/health", get(get_health_check))
        .route("/config/docs", get(get_config_docs))
        .merge(admin_routes)
        .fallback(proxy_handler)
        .with_state(config)
}

#[doc(hidden)]
pub use handlers::proxy::{extract_upstream_url, parse_duration_string};
