# CHRONO-JIFF-DUALRUN: ZZ1 tier-1 batch 2 on ledger-api

Date: 2026-12-22. Lane ZZ1. Source inventory:
`engineering-standards/docs/CHRONO-INVENTORY.md` (ledger-api is tier 1,
effort S; the inventory notes its one custom parse should be promoted to
tier 3 if it grows). Precedents: clock-kit `CHRONO-JIFF-PILOT.md` (83b1d7d),
time-kit `CHRONO-JIFF-DUALRUN.md` (30ceda1), XX2 batch 1 (auditlog 593e391,
authbox 76eb4dc, billing-kit c7f0996).

## Verdict

ledger-api (package `accounting-api`) has one chrono surface: the aging
handler in `src/routes.rs`, which reads the wall clock, parses the
`YYYY-MM-DD` strings its own SQL emits, and computes an age in days. No
timezone-aware code, no civil date beyond that, no formatting. The jiff arm
agrees with the chrono arm: **0 mismatches** across 268 parsed dates, 71824
date pairs aged, and today's date. The `jiff` feature now selects the jiff
arm; chrono stays the default for one release.

Verdict on the tier-3 promotion note: not triggered. The parse is a single
fixed ISO date format fed by the API's own output, so it stays tier 1.

## Inventory (before this change)

| file:line | item | kind |
|---|---|---|
| Cargo.toml:14 | `chrono = { ..., features = ["clock"] }` | dependency edge |
| src/routes.rs:461 | `chrono::Utc::now().date_naive()` (today) | timestamp |
| src/routes.rs:462 | `chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")` | parse |
| src/routes.rs:472 | `chrono::NaiveDate::from_ymd_opt(1970, 1, 1)` fallback | date |
| src/routes.rs:473 | nested `from_ymd_opt(2000, 1, 1).unwrap_or_default()` fallback | date |
| src/routes.rs:476 | `(today - d).num_days().max(0)` (age) | date arithmetic |
| tests/api.rs:196 | `aging_without_account_is_empty` (no DB rows, so no date path) | test |

Classification: 1 timestamp read; 1 parse; 3 date constructors/arithmetic
sites; 0 timezone-aware; 0 format writes; 1 dependency edge.

## What was built (strangler phase 0 to 2)

- `jiff = { version = "1.1", optional = true }` and a plain `jiff` feature
  (`jiff = ["dep:jiff"]`). Non-default.
- The aging date reads were extracted into four documented helpers in
  `src/routes.rs`, each with one arm per engine:
  `ApiDate` (chrono `NaiveDate` by default, `jiff::civil::Date` under the
  feature), `api_today()` (UTC date), `parse_api_date()` (`%Y-%m-%d`),
  `api_age_days()` (`num_days` vs `duration_since(...).as_secs() / 86400`),
  and `api_fallback_date()` (the epoch, preserving the old fallback
  behavior). The handler calls only these helpers.
- The chrono arm is unchanged in behavior. It stays the default arm.

## Differential corpus

`tests/chrono_jiff_dualrun.rs`, gated on the `jiff` feature (chrono is
always compiled here, so it is the reference arm): the same 20-edge plus
256-value seeded sweep of (year, month, day) triples used in this batch,
rendered to canonical `YYYY-MM-DD` strings; a 15-probe input dialect list;
and every ordered pair of shared dates for the age arithmetic.

## Differential result

- Parse of canonical strings: 268 compared, **0 mismatches** (field values
  equal), 0 classified out of range.
- Age arithmetic over every ordered pair of shared dates: 71824 compared,
  **0 mismatches**.
- Today's UTC date: identical (`2026-12-22`), delta 0 days.
- Fallback date: identical to the old chrono fallback (the epoch).
- Input dialects, classified not hidden: 6 deltas out of 15 probes.
  chrono's `%Y-%m-%d` accepts single-digit month/day, a leading space, a
  leading plus sign, and negative years, all of which jiff's ISO parser
  rejects; jiff's date parser accepts a full datetime prefix
  (`2026-01-05T00:00:00`), which chrono's `%Y-%m-%d` rejects. The only form
  the API ever feeds itself is the canonical one, where the arms agree.

## Switch and deletion step

- The reads switched behind the feature in this commit: today, parse, age,
  and fallback all route through the helpers. chrono remains the default
  for one release.
- Deletion step (next release, after the chrono to jiff ADR): remove the
  chrono dependency, delete the `jiff` feature toggle, and delete the
  chrono arms of the four helpers (they become plain jiff). If the ADR is
  no-go, delete the jiff dependency, feature, and arms instead. The chrono
  path is not deleted in this lane.

## Deletion executed (lane J2, RUSTSEC-2026-0543)

The documented deletion step is applied: chrono left the dependency graph,
jiff is the only engine (no feature toggle), and the dual-run differential
harness (`tests/chrono_jiff_dualrun.rs`) is retired. The four aging
helpers are plain jiff; classified-delta notes above are retained as the
migration evidence. Version 0.2.0 -> 0.3.0: `ApiDate` is a public type
that changed; estate-integration consumes this crate on the exact =0.1.2
pin and is unaffected. The advisory deny (cargo deny advisories,
RUSTSEC-2026-0543) is clear.
