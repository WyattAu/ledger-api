//! The ledger-api server binary: connects to Postgres, ensures the
//! schema, and serves the accounting routes. The library
//! (`accounting_api`) is the embeddable composition layer; this binary is
//! the deployable form for a single-tenant instance.

use accounting_api::SharedState;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();
    let state: SharedState = accounting_api::connect().await?;
    // Runtime-plane gauges (rt-kit): RSS/PSS/USS, page faults, PSI,
    // cgroup throttling, logged as one `runtime_metrics` line per
    // interval. The first pass runs synchronously so the gauges appear
    // at boot. Detached: the handle is dropped when main returns.
    let _runtime_sampler = accounting_api::runtime_metrics::spawn_sampler();
    let app = accounting_api::routes::router(state);
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8000").await?;
    println!("ledger-api listening on 0.0.0.0:8000");
    axum::serve(listener, app).await?;
    Ok(())
}
