use logprox::config::{Config, ConfigHolder};
use std::sync::Arc;
use tracing::{info, Level};

#[tokio::main]
async fn main() {
    // Initialize logging
    tracing_subscriber::fmt().with_max_level(Level::INFO).json().init();

    // Load configuration
    let config_file = std::env::var("CONFIG_FILE").unwrap_or_else(|_| "config.yaml".to_string());
    let config = Config::from_file(&config_file).unwrap_or_else(|e| {
        eprintln!("Failed to load config from {}: {}", config_file, e);
        std::process::exit(1);
    });
    // Validated by from_file; read once, because the listener is set up only at startup.
    let header_read_timeout = config.server.parse_header_read_timeout().expect("validated at load");
    let config_holder = Arc::new(ConfigHolder::new(config));

    let admin = logprox::AdminAuth::from_env();
    if admin.token.is_none() {
        info!("LOGPROX_ADMIN_TOKEN not set: /config and /config/reload are disabled");
    }
    let app = logprox::router(config_holder, admin);

    let port = std::env::var("PORT")
        .unwrap_or_else(|_| "3000".to_string())
        .parse::<u16>()
        .unwrap_or(3000);
    let addr = format!("0.0.0.0:{}", port);
    info!("Starting proxy server on {}", addr);

    // Run it
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    logprox::serve(listener, app, header_read_timeout).await;
}
