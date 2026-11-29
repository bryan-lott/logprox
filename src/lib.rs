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

/// Serves `app` on `listener` forever, like `axum::serve`, but closes any HTTP/1 connection
/// whose client takes longer than `header_read_timeout` to send a request's headers (including
/// an idle connection that never sends one). Request bodies are bounded separately, by
/// `server.body_read_timeout` in the proxy handler.
pub async fn serve(listener: tokio::net::TcpListener, app: axum::Router, header_read_timeout: std::time::Duration) {
    use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
    let mut builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(header_read_timeout);
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(conn) => conn,
            Err(e) => {
                // Usually out of file descriptors: back off instead of spinning.
                tracing::warn!(error = %e, "accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let builder = builder.clone();
        let service = hyper_util::service::TowerToHyperService::new(app.clone());
        tokio::spawn(async move {
            // The HTTP/1-vs-HTTP/2 detection waits for the first bytes with no timeout of its own.
            let mut first = [0u8; 1];
            if !matches!(tokio::time::timeout(header_read_timeout, stream.peek(&mut first)).await, Ok(Ok(n)) if n > 0) {
                return;
            }
            if let Err(e) = builder
                .serve_connection_with_upgrades(TokioIo::new(stream), service)
                .await
            {
                tracing::debug!(error = %e, "connection closed with error");
            }
        });
    }
}

#[doc(hidden)]
pub use handlers::proxy::{extract_upstream_url, parse_duration_string};
