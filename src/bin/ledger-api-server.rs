//! The ledger-api server binary: connects to Postgres, ensures the
//! schema, and serves the accounting routes. The library
//! (`accounting_api`) is the embeddable composition layer; this binary is
//! the deployable form for a single-tenant instance.

use accounting_api::SharedState;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state: SharedState = accounting_api::connect().await?;
    let app = accounting_api::routes::router(state);
    let listener = tokio::net::TcpListener::bind("0.0.0.0:8000").await?;
    println!("ledger-api listening on 0.0.0.0:8000");
    axum::serve(listener, app).await?;
    Ok(())
}
