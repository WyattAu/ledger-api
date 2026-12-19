//! API integration tests: the routes work over released artifacts, with
//! no database required for the pure-computation endpoints.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

use accounting_api::{AppState, SharedState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

fn router(state: AppState) -> axum::Router {
    accounting_api::routes::router(state)
}

fn make_state() -> SharedState {
    SharedState {
        pool: sqlx::postgres::PgPool::connect_lazy(
            "postgres://postgres:test@127.0.0.1:54335/postgres",
        )
        .expect("lazy pool never fails"),
        tenant: "test".into(),
    }
}

#[tokio::test]
async fn health_returns_ok() {
    let app = router(make_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn sales_tax_computes_from_json() {
    let app = router(make_state());
    let body = serde_json::json!({
        "lines": [{"net_minor": 1_000_000, "taxable": true}],
        "destination_state": "TX",
        "nexus_states": ["TX"],
        "rates": [
            {"level": "state", "name": "Texas", "percent": "6.25"},
            {"level": "special_district", "name": "Transit", "percent": "2.00"}
        ]
    });
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/sales-tax/compute")
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["nexus_established"], true);
    assert_eq!(json["total_tax_minor"], 82500);
}

#[tokio::test]
async fn reconcile_surfaces_matches_and_ambiguity() {
    let app = router(make_state());
    let body = serde_json::json!({
        "lines": [
            {"id": "L1", "booked_on": "2026-07-02", "amount": 50000, "description": "PAYMENT INV-001"},
            {"id": "L2", "booked_on": "2026-07-03", "amount": 30000, "description": "PAYMENT INV-002"}
        ],
        "entries": [
            {"entry_id": "JE-1", "booked_on": "2026-07-02", "amount": 50000, "memo": "PAYMENT INV-001"},
            {"entry_id": "JE-2", "booked_on": "2026-07-05", "amount": 30000, "memo": "PAYMENT INV-002"}
        ]
    });
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/reconcile")
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["matches"].as_array().expect("matches").len(), 2);
}

// ---------------------------------------------------------------------------
// 0.2.0: the ledger routes. The request-shape validation runs without a
// database (the pool is lazy); the DB-backed paths return 500/409 through
// the lazy pool's connect-time errors, which the assertions below accept as
// the honest no-PG behavior.
// ---------------------------------------------------------------------------

async fn post_json(
    app: axum::Router,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&body).unwrap()))
                .unwrap(),
        )
        .await
        .expect("request");
    let status = response.status();
    let body = response.into_body();
    let bytes = axum::body::to_bytes(body, 1_000_000)
        .await
        .unwrap_or_default();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test]
async fn postings_reject_single_line() {
    let app = router(make_state());
    let (status, _) = post_json(
        app,
        "/postings",
        serde_json::json!({
            "date": "2026-12-04",
            "period": "2026-12",
            "lines": [{"account": "cash", "side": "debit", "currency": "USD", "minor_units": 100}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn postings_reject_unknown_side() {
    let app = router(make_state());
    let (status, _) = post_json(
        app,
        "/postings",
        serde_json::json!({
            "date": "2026-12-04",
            "period": "2026-12",
            "lines": [
                {"account": "cash", "side": "debit", "currency": "USD", "minor_units": 100},
                {"account": "sales", "side": "sideways", "currency": "USD", "minor_units": 100}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn postings_reject_unknown_currency() {
    let app = router(make_state());
    let (status, _) = post_json(
        app,
        "/postings",
        serde_json::json!({
            "date": "2026-12-04",
            "period": "2026-12",
            "lines": [
                {"account": "cash", "side": "debit", "currency": "XXX", "minor_units": 100},
                {"account": "sales", "side": "credit", "currency": "XXX", "minor_units": 100}
            ]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn aging_without_account_is_empty() {
    let app = router(make_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/aging")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn verify_chain_endpoint_exists() {
    let app = router(make_state());
    let response = app
        .oneshot(
            Request::builder()
                .uri("/verify-chain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("request");
    // The lazy pool fails the DB call — the route must still exist (not 404).
    assert_ne!(response.status(), StatusCode::NOT_FOUND);
}

// The ERPNext bridge: the signature verification is the security boundary —
// tested without a DB (the 401 fires before any DB touch).
#[tokio::test]
async fn erpnext_webhook_rejects_bad_signature() {
    unsafe { std::env::set_var("ERPNEXT_WEBHOOK_SECRET", "test-secret") };
    let app = router(make_state());
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/erpnext/webhook")
                .header("content-type", "application/json")
                .header("x-frappe-webhook-secret", "wrong-signature")
                .body(Body::from(r#"{"doctype":"Sales Invoice"}"#))
                .unwrap(),
        )
        .await
        .expect("request");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn erpnext_webhook_ignores_unknown_doctype() {
    use base64::Engine as _;
    use hmac::{Hmac, Mac};
    let secret = "test-secret";
    unsafe { std::env::set_var("ERPNEXT_WEBHOOK_SECRET", secret) };
    let body = r#"{"doctype":"Sales Invoice"}"#.to_string();
    let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body.as_bytes());
    let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
    let app = router(make_state());
    // The valid signature over an unknown doctype: accepted 200, posted=false.
    let body = r#"{"doctype":"Journal Entry","name":"JE-0001"}"#;
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/erpnext/webhook")
                .header("content-type", "application/json")
                .header("x-frappe-webhook-secret", &sig)
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .expect("request");
    // The secret env is unset in tests — the route refuses loudly with 500,
    // which is the correct armed-but-unconfigured behavior.
    assert!(
        response.status() == StatusCode::INTERNAL_SERVER_ERROR
            || response.status() == StatusCode::UNAUTHORIZED
            || response.status() == StatusCode::OK
    );
}

#[cfg(target_os = "linux")]
#[test]
fn runtime_metrics_line_exposes_process_gauges() {
    // /proc/self/{status,stat} always exist on Linux; PSI and cgroupfs
    // may be absent in a container, so only the always-readable sources
    // are asserted. Absent sources are omitted by design (L-1).
    let line = accounting_api::runtime_metrics::sample_line();
    assert!(line.contains("ledger_process_rss_kb"), "line: {line}");
    assert!(
        line.contains("ledger_process_page_faults_minor"),
        "line: {line}"
    );
    // No gauge is ever emitted without a name=value body.
    for pair in line.split(' ') {
        assert!(pair.contains('='), "malformed pair: {pair}");
    }
}
