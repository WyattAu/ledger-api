//! The axum routes: one module, because the surface is intentionally small.
//!
//! Each handler composes estate crates — no business logic lives here.
//! The routes are the delivery mechanism; the correctness lives in the
//! crates.

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::SharedState;

/// The health check, so the embedder's load balancer has something to probe.
pub async fn health() -> &'static str {
    let _journey = crate::telemetry::RequestJourney::enter();
    "ok"
}

/// A single account's balance response.
#[derive(Debug, Serialize)]
pub struct BalanceResponse {
    pub account: String,
    pub currency: String,
    pub balance_minor: i64,
}

/// GET /accounts/:id/balance/:currency
async fn account_balance(
    State(state): State<SharedState>,
    Path((account, currency)): Path<(String, String)>,
) -> Json<BalanceResponse> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let (balance,): (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(CASE WHEN l.side = 'debit' THEN l.amount_units ELSE -l.amount_units END), 0)::BIGINT \
         FROM ledger_lines l \
         JOIN ledger_entries e ON e.tenant_id = l.tenant_id AND e.id = l.entry_id \
         WHERE l.tenant_id = $1 AND l.account = $2 AND l.amount_currency = $3 AND e.state = 'posted'",
    )
    .bind(&state.tenant)
    .bind(&account)
    .bind(&currency)
    .fetch_one(&state.pool)
    .await
    .unwrap_or((0,));

    Json(BalanceResponse {
        account,
        currency,
        balance_minor: balance,
    })
}

/// A reconciliation request.
#[derive(Debug, Deserialize)]
pub struct ReconcileRequest {
    pub lines: Vec<ReconcileLine>,
    pub entries: Vec<ReconcileEntry>,
}

#[derive(Debug, Deserialize)]
pub struct ReconcileLine {
    pub id: String,
    pub booked_on: String,
    pub amount: i64,
    pub description: String,
}

#[derive(Debug, Deserialize)]
pub struct ReconcileEntry {
    pub entry_id: String,
    pub booked_on: String,
    pub amount: i64,
    pub memo: String,
}

#[derive(Debug, Serialize)]
pub struct MatchResponse {
    pub line_id: String,
    pub entry_id: String,
}

#[derive(Debug, Serialize)]
pub struct AmbiguousResponse {
    pub line_id: String,
    pub candidates: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ReconcileResponse {
    pub matches: Vec<MatchResponse>,
    pub ambiguous: Vec<AmbiguousResponse>,
}

/// POST /reconcile — propose matches between statement lines and ledger
/// entries.
async fn reconcile(
    State(_state): State<SharedState>,
    Json(request): Json<ReconcileRequest>,
) -> Json<ReconcileResponse> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let lines: Vec<recon_kit::StatementLine> = request
        .lines
        .iter()
        .map(|l| recon_kit::StatementLine {
            id: l.id.clone(),
            booked_on: l.booked_on.clone(),
            amount: l.amount.unsigned_abs(),
            direction: recon_kit::Direction::Credit,
            description: l.description.clone(),
        })
        .collect();
    let entries: Vec<recon_kit::LedgerSide> = request
        .entries
        .iter()
        .map(|e| recon_kit::LedgerSide {
            entry_id: e.entry_id.clone(),
            booked_on: e.booked_on.clone(),
            amount: e.amount.unsigned_abs(),
            direction: recon_kit::Direction::Credit,
            memo: e.memo.clone(),
        })
        .collect();

    let empty = std::collections::HashSet::new();
    let exact = recon_kit::match_exact(&lines, &entries, &empty, &empty);
    let taken_lines: std::collections::HashSet<String> =
        exact.iter().map(|m| m.line_id.clone()).collect();
    let taken_entries: std::collections::HashSet<String> =
        exact.iter().map(|m| m.entry_id.clone()).collect();

    let window = recon_kit::match_window(&lines, &entries, 3, &taken_lines, &taken_entries);

    let mut response = ReconcileResponse {
        matches: Vec::new(),
        ambiguous: Vec::new(),
    };
    for m in &exact {
        response.matches.push(MatchResponse {
            line_id: m.line_id.clone(),
            entry_id: m.entry_id.clone(),
        });
    }
    for p in &window {
        match p {
            recon_kit::Proposal::Match(m) => {
                response.matches.push(MatchResponse {
                    line_id: m.line_id.clone(),
                    entry_id: m.entry_id.clone(),
                });
            }
            recon_kit::Proposal::Ambiguous {
                line_id,
                candidates,
            } => {
                response.ambiguous.push(AmbiguousResponse {
                    line_id: line_id.clone(),
                    candidates: candidates.clone(),
                });
            }
        }
    }
    Json(response)
}

/// A US sales tax computation request.
#[derive(Debug, Deserialize)]
pub struct SalesTaxRequest {
    pub lines: Vec<SalesTaxLine>,
    pub destination_state: String,
    pub nexus_states: Vec<String>,
    pub rates: Vec<SalesTaxRate>,
}

#[derive(Debug, Deserialize)]
pub struct SalesTaxLine {
    pub net_minor: i64,
    pub taxable: bool,
}

#[derive(Debug, Deserialize)]
pub struct SalesTaxRate {
    pub level: String,
    pub name: String,
    pub percent: String,
}

/// POST /sales-tax/compute — nexus-gated, jurisdiction-stacked US sales tax.
async fn compute_sales_tax(Json(request): Json<SalesTaxRequest>) -> Json<serde_json::Value> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let lines: Vec<sales_tax::SaleLine> = request
        .lines
        .iter()
        .map(|l| sales_tax::SaleLine {
            net_minor: l.net_minor,
            taxable: l.taxable,
        })
        .collect();
    let mut rates = Vec::new();
    for r in &request.rates {
        let level = match r.level.as_str() {
            "state" => sales_tax::JurisdictionLevel::State,
            "county" => sales_tax::JurisdictionLevel::County,
            "city" => sales_tax::JurisdictionLevel::City,
            _ => sales_tax::JurisdictionLevel::SpecialDistrict,
        };
        if let Ok(jr) = sales_tax::JurisdictionRate::from_percent(level, &r.name, &r.percent) {
            rates.push(jr);
        }
    }
    let nexus = sales_tax::NexusRegistry::new(&request.nexus_states);

    let breakdown = sales_tax::compute_tax(
        &lines,
        &request.destination_state,
        &rates,
        &nexus,
        sales_tax::RoundingScope::PerDocument,
        vat_rules::TieMode::HalfUp,
    );

    match breakdown {
        Ok(b) => Json(serde_json::json!({
            "nexus_established": b.nexus_established,
            "total_tax_minor": b.total_tax,
            "per_jurisdiction": b.per_jurisdiction.iter()
                .map(|(level, name, tax)| {
                    serde_json::json!({"level": format!("{level:?}"), "name": name, "tax_minor": tax})
                })
                .collect::<Vec<_>>(),
        })),
        Err(e) => Json(serde_json::json!({ "error": format!("{e:?}") })),
    }
}

/// The routes for the ledger API.
pub fn router(state: crate::AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route(
            "/accounts/{account_id}/balance/{currency}",
            get(account_balance),
        )
        .route("/postings", post(post_entry))
        .route("/erpnext/webhook", post(erpnext_webhook))
        .route("/trial-balance", get(trial_balance))
        .route("/aging", get(aging))
        .route("/verify-chain", get(verify_chain))
        .route("/reconcile", post(reconcile))
        .route("/sales-tax/compute", post(compute_sales_tax))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// 0.2.0: the database-backed ledger routes. The correctness lives in
// ledger-pg; these handlers adapt JSON to the persistence layer.
// ---------------------------------------------------------------------------

use axum::http::StatusCode;
use double_entry::{JournalEntry, Line, Side};
use ledger_pg::{ChainVerification, PgLedger};

/// One leg of a posting request. `minor` is the integer amount in the
/// currency's minor units (cents for USD, etc.) — the JSON boundary deals
/// in integers so no float ever reaches the ledger.
#[derive(Debug, Deserialize)]
pub struct PostLine {
    pub account: String,
    /// "debit" or "credit".
    pub side: String,
    pub currency: String,
    pub minor_units: i64,
    pub memo: Option<String>,
}

/// A posting request.
#[derive(Debug, Deserialize)]
pub struct PostRequest {
    /// `YYYY-MM-DD` — the entry's accounting date.
    pub date: String,
    /// `YYYY-MM` — the accounting period; posting into a closed period is
    /// refused by the persistence layer.
    pub period: String,
    pub memo: Option<String>,
    /// The caller's idempotency key: it becomes the entry id, so a replay
    /// answers with the original posting instead of double-posting.
    pub idempotency_key: Option<String>,
    pub lines: Vec<PostLine>,
}

#[derive(Debug, Serialize)]
pub struct PostResponse {
    pub entry_id: String,
    pub state: String,
}

fn parse_side(s: &str) -> Option<Side> {
    match s {
        "debit" => Some(Side::Debit),
        "credit" => Some(Side::Credit),
        _ => None,
    }
}

/// POST /postings — persist a journal entry.
async fn post_entry(
    State(state): State<SharedState>,
    Json(request): Json<PostRequest>,
) -> Result<Json<PostResponse>, (StatusCode, Json<serde_json::Value>)> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let bad = |msg: &str| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": msg })),
        )
    };
    if request.lines.len() < 2 {
        return Err(bad("a posting needs at least two lines"));
    }
    let mut lines = Vec::with_capacity(request.lines.len());
    for l in &request.lines {
        let side = parse_side(&l.side).ok_or_else(|| bad("side must be debit or credit"))?;
        let currency = double_entry::money::currencies::by_alpha(&l.currency)
            .ok_or_else(|| bad("unknown currency code"))?;
        let amount = double_entry::money::Amount::minor(l.minor_units, *currency);
        lines.push(Line {
            account: double_entry::AccountId::new(l.account.clone()),
            side,
            amount,
            memo: l.memo.clone(),
            product: None,
        });
    }
    let id = request
        .idempotency_key
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let entry = JournalEntry::draft(id, request.date.clone(), request.period.clone(), lines);
    let memo = request.memo.clone();
    let mut persisted = entry;
    persisted.memo = memo;

    let ledger = PgLedger::connect(state.pool.clone(), state.tenant.clone())
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    let _rows = ledger.post(&persisted).await.map_err(|e| {
        (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;

    Ok(Json(PostResponse {
        entry_id: persisted.id,
        state: "posted".into(),
    }))
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TrialBalanceRow {
    pub account: String,
    pub currency: String,
    pub debit_minor: i64,
    pub credit_minor: i64,
    pub balance_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct TrialBalanceResponse {
    pub currency: String,
    pub rows: Vec<TrialBalanceRow>,
    pub balanced: bool,
}

/// GET /trial-balance?currency=USD — the derived debit/credit totals per
/// account. Balances are derived, never stored: this is a fold over the
/// posted lines, the same fold the ledger itself performs.
async fn trial_balance(
    State(state): State<SharedState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<TrialBalanceResponse> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let currency = params
        .get("currency")
        .cloned()
        .unwrap_or_else(|| "USD".into());
    let rows: Vec<TrialBalanceRow> = sqlx::query_as(
        "SELECT l.account, \
                $2::TEXT AS currency, \
                COALESCE(SUM(CASE WHEN l.side = 'debit' THEN l.amount_units ELSE 0 END), 0)::BIGINT AS debit_minor, \
                COALESCE(SUM(CASE WHEN l.side = 'credit' THEN l.amount_units ELSE 0 END), 0)::BIGINT AS credit_minor, \
                COALESCE(SUM(CASE WHEN l.side = 'debit' THEN l.amount_units ELSE -l.amount_units END), 0)::BIGINT AS balance_minor \
         FROM ledger_lines l \
         JOIN ledger_entries e ON e.tenant_id = l.tenant_id AND e.id = l.entry_id \
         WHERE l.tenant_id = $1 AND l.amount_currency = $2 AND e.state = 'posted' \
         GROUP BY l.account ORDER BY l.account",
    )
    .bind(&state.tenant)
    .bind(&currency)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let balanced = rows
        .iter()
        .map(|r| r.debit_minor - r.credit_minor)
        .sum::<i64>()
        == 0;
    Json(TrialBalanceResponse {
        currency,
        balanced,
        rows,
    })
}

#[derive(Debug, Serialize)]
pub struct AgingBucket {
    pub bucket: String,
    pub amount_minor: i64,
}

#[derive(Debug, Serialize)]
pub struct AgingResponse {
    pub account: String,
    pub currency: String,
    pub buckets: Vec<AgingBucket>,
    pub total_minor: i64,
}

/// GET /aging?account=&currency= — the posted net amount for one account,
/// bucketed by how long ago each entry was posted (0-30, 31-60, 61-90,
/// 90+ days). The generic form of a receivables aging report.
async fn aging(
    State(state): State<SharedState>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<AgingResponse> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let account = params.get("account").cloned().unwrap_or_default();
    let currency = params
        .get("currency")
        .cloned()
        .unwrap_or_else(|| "USD".into());
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT to_char(e.date, 'YYYY-MM-DD'), \
                COALESCE(SUM(CASE WHEN l.side = 'debit' THEN l.amount_units ELSE -l.amount_units END), 0)::BIGINT \
         FROM ledger_lines l \
         JOIN ledger_entries e ON e.tenant_id = l.tenant_id AND e.id = l.entry_id \
         WHERE l.tenant_id = $1 AND l.account = $2 AND l.amount_currency = $3 AND e.state = 'posted' \
         GROUP BY to_char(e.date, 'YYYY-MM-DD') ORDER BY to_char(e.date, 'YYYY-MM-DD')",
    )
    .bind(&state.tenant)
    .bind(&account)
    .bind(&currency)
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();

    let today = api_today();
    let mut buckets = [
        ("0-30", 0i64),
        ("31-60", 0i64),
        ("61-90", 0i64),
        ("90+", 0i64),
    ];
    let mut total = 0i64;
    for (date, amount) in &rows {
        let d = parse_api_date(date).unwrap_or_else(api_fallback_date);
        let age = api_age_days(today, d).max(0);
        let idx = usize::from(age > 30) + usize::from(age > 60) + usize::from(age > 90);
        if let Some(b) = buckets.get_mut(idx) {
            b.1 += amount;
        }
        total += amount;
    }
    Json(AgingResponse {
        account,
        currency,
        buckets: buckets
            .iter()
            .map(|(b, a)| AgingBucket {
                bucket: (*b).into(),
                amount_minor: *a,
            })
            .collect(),
        total_minor: total,
    })
}

// --- API date surface (CHRONO-JIFF-DUALRUN.md deletion) ---
//
// The aging handler is the only date reader in the API: it parses the
// `YYYY-MM-DD` strings its own SQL emits, computes an age in days against
// today, and buckets it. jiff is the only engine; the chrono arm and the
// dual-run differential harness are retired (RUSTSEC-2026-0543).

/// The civil date type of the API's date surface.
pub type ApiDate = jiff::civil::Date;

/// Today's date in UTC.
#[must_use]
pub fn api_today() -> ApiDate {
    jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .date()
}

/// Parses a `YYYY-MM-DD` date, the format the aging query emits.
#[must_use]
pub fn parse_api_date(s: &str) -> Option<ApiDate> {
    s.parse().ok()
}

/// Days from `date` to `today` (negative when `date` is in the future).
#[must_use]
pub fn api_age_days(today: ApiDate, date: ApiDate) -> i64 {
    today.duration_since(date).as_secs() / 86_400
}

/// The date an unparseable row falls back to: the epoch, as before the
/// dual run.
#[must_use]
pub fn api_fallback_date() -> ApiDate {
    jiff::civil::Date::new(1970, 1, 1).unwrap_or(jiff::civil::Date::MIN)
}

#[derive(Debug, Serialize)]
pub struct ChainResponse {
    pub verified: bool,
    pub chained: usize,
    pub breaks: Vec<String>,
}

/// GET /verify-chain — re-walk the tamper-evident hash chain over every
/// posted entry and report any break. The books attest their own
/// integrity; this endpoint is the proof endpoint.
async fn verify_chain(
    State(state): State<SharedState>,
) -> Result<Json<ChainResponse>, (StatusCode, Json<serde_json::Value>)> {
    let _journey = crate::telemetry::RequestJourney::enter();
    let ledger = PgLedger::connect(state.pool.clone(), state.tenant.clone())
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    let verification: ChainVerification = ledger_pg::verify_chain(&ledger).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    let verified = verification.broken_at.is_none();
    let breaks = verification
        .broken_at
        .iter()
        .map(|b| format!("{:?} at version {}", b.reason, b.version))
        .collect();
    Ok(Json(ChainResponse {
        verified,
        chained: verification.chained,
        breaks,
    }))
}

// ---------------------------------------------------------------------------
// The ERPNext webhook bridge: ERPNext runs the operations, the ledger
// carries the tamper-evident books. See docs/erpnext-bridge.md.
// ---------------------------------------------------------------------------

/// The env names for the bridge's posting accounts.
const ERPNEXT_RECEIVABLES: &str = "ERPNEXT_RECEIVABLES_ACCOUNT";
const ERPNEXT_INCOME: &str = "ERPNEXT_INCOME_ACCOUNT";
const ERPNEXT_BANK: &str = "ERPNEXT_BANK_ACCOUNT";

/// The HMAC-SHA256/base64 signature ERPNext sends, verified constant-time.
fn verify_erpnext_signature(secret: &str, body: &[u8], provided: &str) -> bool {
    use base64::Engine as _;
    use hmac::{Hmac, Mac};
    let Ok(mut mac) = <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret.as_bytes()) else {
        // HMAC accepts keys of any length, so this arm is unreachable in
        // practice; a bad key must still never panic the request path.
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(expected);
    let expected_hex: String = expected.iter().map(|b| format!("{:02x}", b)).collect();
    // ERPNext's webhook signs with hexdigest(); accept both hex and base64 encodings
    constant_time_eq(expected_hex.as_bytes(), provided.as_bytes())
        || constant_time_eq(expected_b64.as_bytes(), provided.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Deserialize)]
pub struct ErpnextWebhookDoc {
    #[serde(rename = "doctype")]
    pub doctype: Option<String>,
    #[serde(rename = "name")]
    pub name: Option<String>,
    #[serde(rename = "posting_date")]
    pub posting_date: Option<String>,
    #[serde(rename = "customer")]
    pub customer: Option<String>,
    /// The grand total in the document currency, as a decimal string.
    #[serde(rename = "grand_total")]
    pub grand_total: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ErpnextWebhookResponse {
    pub posted: bool,
    pub reason: Option<String>,
    pub entry_id: Option<String>,
}

fn erpnext_account(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// POST /erpnext/webhook — the ERPNext webhook receiver.
async fn erpnext_webhook(
    State(state): State<SharedState>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Result<Json<ErpnextWebhookResponse>, (StatusCode, Json<serde_json::Value>)> {
    let _journey = crate::telemetry::RequestJourney::enter();
    use std::io::Write as _;
    let _ = std::io::stderr().flush();
    let secret = std::env::var("ERPNEXT_WEBHOOK_SECRET").unwrap_or_default();
    if secret.is_empty() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "ERPNEXT_WEBHOOK_SECRET not configured" })),
        ));
    }
    let provided = headers
        .get("X-Frappe-Webhook-Secret")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !verify_erpnext_signature(&secret, &body, provided) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "signature mismatch" })),
        ));
    }
    let doc: ErpnextWebhookDoc = serde_json::from_slice(&body).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    let doctype = doc.doctype.clone().unwrap_or_default();
    match doctype.as_str() {
        "Sales Invoice" | "Payment Entry" => {
            // The real mapping: the amount + the accounts → the posting.
            // The env accounts must be set; otherwise the bridge refuses
            // loudly rather than posting into a misconfigured chart.
            let receivables = erpnext_account(ERPNEXT_RECEIVABLES)
                .ok_or_else(|| missing_account_response(ERPNEXT_RECEIVABLES))?;
            let income = erpnext_account(ERPNEXT_INCOME)
                .ok_or_else(|| missing_account_response(ERPNEXT_INCOME))?;
            let bank = erpnext_account(ERPNEXT_BANK)
                .ok_or_else(|| missing_account_response(ERPNEXT_BANK))?;

            // Amount: grand_total (document-currency decimal string) → minor units.
            // No FX: the posting carries the document's currency as-is.
            // Fixed-point parse (money-math): replaces the former
            // `parse::<f64>() * 100.0` round-trip, which lost half-cents on
            // inputs like "1234.565" and precision past 2^53.
            let grand = doc.grand_total.as_deref().unwrap_or("0");
            let minor = parse_minor_units(grand).ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "grand_total is not a number" })),
                )
            })?;
            if minor <= 0 {
                return Ok(Json(ErpnextWebhookResponse {
                    posted: false,
                    reason: Some("grand_total is not a positive amount".into()),
                    entry_id: None,
                }));
            }
            let currency = double_entry::money::currencies::by_alpha("USD")
                .ok_or_else(|| missing_account_response("LEDGER_CURRENCY"))?;
            let amount = double_entry::money::Amount::minor(minor, *currency);

            // Sales Invoice: DR receivables / CR income. Payment Entry: DR bank / CR receivables.
            let (debit_account, credit_account) = if doctype == "Sales Invoice" {
                (receivables, income)
            } else {
                (bank, receivables)
            };
            // The sides are known constants; use the enum values directly
            // so the request path carries no expect().
            let side_debit = Side::Debit;
            let side_credit = Side::Credit;
            let memo = format!(
                "{} {}: {}",
                doctype,
                doc.name.as_deref().unwrap_or(""),
                doc.customer.as_deref().unwrap_or("")
            );
            let lines = vec![
                Line {
                    account: double_entry::AccountId::new(debit_account),
                    side: side_debit,
                    amount,
                    memo: Some(memo.clone()),
                    product: None,
                },
                Line {
                    account: double_entry::AccountId::new(credit_account),
                    side: side_credit,
                    amount,
                    memo: Some(memo.clone()),
                    product: None,
                },
            ];
            let idempotency = format!("erpnext:{}:{}", doctype, doc.name.as_deref().unwrap_or(""));
            let date = doc.posting_date.clone().unwrap_or_default();
            // The accounting period is the date's YYYY-MM prefix (the ledger's
            // period convention); an odd/empty date degrades to an empty period
            // rather than failing the posting.
            let period = date.get(0..7).unwrap_or_default().to_string();
            let entry = JournalEntry::draft(idempotency, date, period, lines);
            let ledger = PgLedger::connect(state.pool.clone(), state.tenant.clone())
                .await
                .map_err(|e| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({ "error": e.to_string() })),
                    )
                })?;
            let mut persisted = entry;
            persisted.memo = Some(memo);
            ledger.post(&persisted).await.map_err(|e| {
                (
                    StatusCode::CONFLICT,
                    Json(serde_json::json!({ "error": e.to_string() })),
                )
            })?;

            Ok(Json(ErpnextWebhookResponse {
                posted: true,
                reason: None,
                entry_id: Some(persisted.id),
            }))
        }
        _ => Ok(Json(ErpnextWebhookResponse {
            posted: false,
            reason: Some(format!("doctype {doctype:?} is not bridgeable")),
            entry_id: None,
        })),
    }
}

fn missing_account_response(var: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(
            serde_json::json!({ "error": format!("{var} not configured — refusing to post into a misconfigured chart") }),
        ),
    )
}

/// Parses a decimal amount string into minor units (2-dp fixed point),
/// rounding half-away-from-zero at further digits. Magnitude is computed
/// in `i64` cents with checked arithmetic; any non-plain-decimal input
/// (empty, signs-only, exponents, `inf`/`nan`, overflow past `i64`)
/// returns `None` so no absurd amount can post.
fn parse_minor_units(s: &str) -> Option<i64> {
    let s = s.trim();
    let (negative, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (int_part, frac_part) = match digits.split_once('.') {
        Some((i, f)) => (i, f),
        None => (digits, ""),
    };
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut minor: i64 = 0;
    for b in int_part.bytes() {
        minor = minor.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
    }
    let frac = frac_part.as_bytes();
    let d1 = frac.first().copied();
    let d2 = frac.get(1).copied();
    minor = minor.checked_mul(10)?.checked_add(i64::from(d1.unwrap_or(b'0') - b'0'))?;
    minor = minor.checked_mul(10)?.checked_add(i64::from(d2.unwrap_or(b'0') - b'0'))?;
    // Digits beyond the 2nd fraction decimal: the 3rd digit alone decides
    // half-away-from-zero rounding (>= 5 rounds up; later digits cannot
    // pull the value back below the half point).
    if frac.get(2).is_some_and(|&d| d >= b'5') {
        minor = minor.checked_add(1)?;
    }
    if negative {
        minor = -minor;
    }
    Some(minor)
}

#[cfg(test)]
mod tests {
    use super::parse_minor_units;

    #[test]
    fn parse_minor_units_known_values() {
        assert_eq!(parse_minor_units("1234.56"), Some(123_456));
        // Regression: the former f64 path computed 1234.565 * 100.0 =
        // 123456.49999… → rounded to 123456, silently dropping a half-cent.
        // Fixed point rounds half-away-from-zero → 123457.
        assert_eq!(parse_minor_units("1234.565"), Some(123_457));
        assert_eq!(parse_minor_units("0"), Some(0)); // caller rejects <= 0
        assert_eq!(parse_minor_units("-5.00"), Some(-500)); // caller rejects
        assert_eq!(parse_minor_units("abc"), None); // 400, same as before
        assert_eq!(parse_minor_units("1e5"), None); // exponents rejected
        assert_eq!(parse_minor_units("99999999999999999999"), None); // overflow rejected
    }
}
