# The ERPNext → ledger bridge

ERPNext runs the operations (the invoices, the payments); the ledger
carries the tamper-evident books. This bridge converts ERPNext webhook
events into ledger postings, so every invoice ERPNext issues lands in
books that can prove their own integrity.

## The flow

```
ERPNext (on submit) ──webhook──▶ ledger-api /erpnext/webhook ──▶ ledger-pg ──▶ tamper-evident chain
```

## The webhook contract

ERPNext's webhook integration sends:

- The document JSON as the body (the fields configured on the Webhook
  doctype: `doctype`, `name`, `posting_date`, `customer`, `grand_total`,
  the items array).
- `X-Frappe-Webhook-Secret`: the base64 HMAC-SHA256 of the body, keyed
  with the webhook's secret. The bridge verifies it constant-time before
  anything else. An invalid signature is a 401 and nothing is posted.

## The posting mappings

| ERPNext doctype | Debit | Credit | Amount |
|---|---|---|---|
| Sales Invoice | the receivables account | the income account | the grand total (minor units) |
| Payment Entry | the bank account | the receivables account | the paid amount (minor units) |

The accounts come from the environment (`ERPNEXT_RECEIVABLES_ACCOUNT`,
`ERPNEXT_INCOME_ACCOUNT`, `ERPNEXT_BANK_ACCOUNT`) — the chart-of-
accounts decision is the operator's, not the bridge's.

Anything else is accepted with `200 {"posted": false, "reason": "doctype"}`:
the webhook is a notification channel, and ignoring an uninteresting event
is a success, not an error. ERPNext should not retry a delivery that the
receiver deliberately chose not to act on.

## The idempotency

ERPNext retries failed deliveries. The bridge uses the document's
`doctype: name` as the ledger posting's idempotency key, so a replayed
webhook answers with the original posting instead of double-posting —
the ledger-kit's idempotency claims, reached through the ledger-pg.

## The reconciliation cadence

ERPNext's own books and the ledger mirror the same facts through
different paths. Monthly, the operator exports a statement from ERPNext
and posts it to `/reconcile`: matches confirm, ambiguities surface for
human decision. The ledger proposes; the operator confirms.

## The deployment

ledger-api + a dedicated PostgreSQL run on the NAS next to ERPNext (the
bridge is NAS-local: no cross-zone hop for every posting). The stack:
`/mnt/pool_HDD_x2/infra/stacks/stacks/ledger/`. The ledger's Postgres is
dedicated — the tamper-evidence property is only as strong as the
isolation of the thing it protects, so no shared credentials with
forgejo or keycloak.

## What the bridge deliberately does not do

- No FX conversion: the postings carry the ERPNext document's currency;
  multi-currency consolidation is a report-level concern.
- No partial invoices: one ERPNext document = one balanced posting.
  Splitting is the operator's bookkeeping decision, made in ERPNext.
- No historical import: the bridge posts forward from activation. The
  opening balances are posted once, by hand, as a single journal entry —
  the one event where "the operator confirms" is the entire control.
