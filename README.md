# ledger-api

HTTP API over the WyattAu accounting estate: ledger, reconciliation, tax,
reports; all from the released crates. The composition layer that converts
the correctness layer into something a platform can embed.

## Where the truth lives

| Concern | File |
|---|---|
| Routes, status, design decisions (normative) | `README.md` |
| ERPNext bridge protocol and deployment notes | `docs/erpnext-bridge.md` |
| Pattern relationships (M2) | `PATTERN_ADOPTION.md` |

## The routes

| Route | Method | What it does | Crate |
|---|---|---|---|
| `/health` | GET | Health check |; |
| `/postings` | POST | Persist a journal entry (idempotent by the caller's key) | `ledger-pg` |
| `/trial-balance` | GET | The derived debit/credit totals per account | `ledger-pg` |
| `/aging` | GET | Posted net per account, bucketed by age | `ledger-pg` |
| `/verify-chain` | GET | Re-walk the tamper-evident hash chain | `ledger-pg` |
| `/reconcile` | POST | Statement-to-ledger matching | `recon-kit` |
| `/sales-tax/compute` | POST | US sales tax | `sales-tax` |

## Status: 0.2.0

The ledger routes are live: `/postings` (idempotent, minor-unit JSON
boundary, no float reaches the ledger), `/trial-balance` (the derived
fold), `/aging`, and `/verify-chain`. The reconcile and tax endpoints
remain pure computation over the request body.

## Design decisions

**No business logic in the routes.** Each handler composes estate crates;
the correctness lives in the crates, not in the API layer. A bug in the
routes is a routing bug, not an accounting bug.

**Nexus-gated by default.** The sales-tax endpoint refuses to compute when
nexus is absent; the response reports `nexus_established: false` so the
caller knows it's a *legal* zero, not a missing rate.

**Ambiguity surfaced, never decided.** The reconcile endpoint returns
`ambiguous` entries separately from `matches`. The operator confirms;
the API proposes.

## Licence

AGPL-3.0.
