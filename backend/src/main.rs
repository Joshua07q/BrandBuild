use anyhow::Context;
use brandbuild_backend::{api, db, workers, AppState};
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be set")?;
    let pool = db::connect(&database_url).await?;
    db::migrate(&pool).await?;
    let state = AppState { pool };
    tokio::spawn(workers::run(state.clone()));
    let app = api::router(state);
    // PORT/BIND_ADDR let a second instance run for tests; 3000 stays the default.
    let bind = std::env::var("BIND_ADDR").unwrap_or_else(|_| {
        let port = std::env::var("PORT").unwrap_or_else(|_| "3000".to_string());
        format!("0.0.0.0:{port}")
    });
    let addr: SocketAddr = bind.parse().context("BIND_ADDR/PORT is not a valid socket address")?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "BrandBuild API listening");
    axum::serve(listener, app).await?;
    Ok(())
}
