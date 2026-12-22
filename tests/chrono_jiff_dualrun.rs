//! Dual-run evidence for the chrono/jiff migration (CHRONO-JIFF-DUALRUN.md).
//!
//! chrono is ledger-api's always-compiled default arm, so this file
//! compiles whenever the `jiff` feature is on: `cargo test --features jiff`.
//!
//! The aging handler reads dates only through four helpers in
//! `accounting_api::routes`: `parse_api_date` (the `YYYY-MM-DD` strings its
//! own SQL emits), `api_age_days` (today minus entry date), `api_today`,
//! and `api_fallback_date`. The differential pins exactly those.

#![cfg(feature = "jiff")]

use accounting_api::routes::{api_age_days, api_fallback_date, api_today, parse_api_date};
use chrono::{Datelike, NaiveDate, Utc};

/// (year, month, day) triples: named edges plus a seeded sweep.
fn corpus() -> Vec<(i32, u32, u32)> {
    let mut out = vec![
        (1970, 1, 1),
        (1970, 1, 2),
        (2000, 2, 29),
        (2024, 2, 29),
        (1900, 2, 28),
        (2100, 2, 28),
        (2100, 3, 1),
        (1, 1, 1),
        (0, 1, 1),
        (9999, 12, 31),
        (10000, 1, 1),
        (2026, 1, 31),
        (2026, 4, 30),
        (2026, 12, 31),
        (2026, 6, 31),
        (2026, 2, 30),
        (2026, 13, 1),
        (2026, 0, 1),
        (2026, 1, 0),
        (1582, 10, 15),
    ];
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for _ in 0..256 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let y = ((x >> 8) % 10_001) as i32 - 1;
        let (m, d) = if x & 0x07 == 0 {
            (((x >> 32) % 14) as u32, ((x >> 40) % 33) as u32)
        } else {
            ((((x >> 32) % 12) + 1) as u32, (((x >> 40) % 28) + 1) as u32)
        };
        out.push((y, m, d));
    }
    out
}

/// The canonical string the aging SQL emits for a date.
fn canonical(c: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", c.year(), c.month(), c.day())
}

#[test]
fn chrono_jiff_parse_differential() {
    let mut compared = 0_u32;
    let mut mismatches = 0_u32;
    let mut classified_out_of_range = 0_u32;
    for (y, m, d) in corpus() {
        let Some(c) = NaiveDate::from_ymd_opt(y, m, d) else {
            continue;
        };
        let s = canonical(c);
        let chrono_parsed = NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok();
        let jiff_parsed = parse_api_date(&s);
        match (chrono_parsed, jiff_parsed) {
            (Some(c), Some(j)) => {
                compared += 1;
                if c.year() != i32::from(j.year())
                    || c.month() != j.month() as u32
                    || c.day() != j.day() as u32
                {
                    mismatches += 1;
                }
            }
            // jiff's window is year +-9999; chrono goes wider. A date only
            // chrono accepts is classified, never silently dropped.
            (Some(_), None) => classified_out_of_range += 1,
            // jiff must never accept a date chrono rejects.
            (None, Some(_)) => mismatches += 1,
            (None, None) => {}
        }
    }
    eprintln!(
        "parse differential: compared={compared} mismatches={mismatches} \
         classified_out_of_range={classified_out_of_range}"
    );
    assert!(compared > 200, "the corpus must exercise the shared range");
    assert_eq!(mismatches, 0, "parse mismatches");
}

#[test]
fn chrono_jiff_parse_input_dialects() {
    // Non-canonical inputs: chrono's %Y-%m-%d is digit-lenient, jiff's ISO
    // parser is strict. Every disagreement is classified and printed.
    let probes = [
        "2026-1-5",
        "2026-01-5",
        "2026-01-05T00:00:00",
        "2026-01-05T00:00:00Z",
        " 2026-01-05",
        "2026-01-05 ",
        "+2026-01-05",
        "2026-01-05Z",
        "0000-01-01",
        "-0001-12-31",
        "2026-13-01",
        "2026-02-30",
        "2026-00-10",
        "",
        "not a date",
    ];
    let mut agree = 0_u32;
    let mut classified = Vec::new();
    for s in probes {
        let c = NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
        let j = parse_api_date(s);
        match (c, j) {
            (Some(c), Some(j)) => {
                agree += 1;
                assert_eq!(
                    (c.year(), c.month(), c.day()),
                    (i32::from(j.year()), j.month() as u32, j.day() as u32),
                    "parsed values disagree for {s:?}"
                );
            }
            (None, None) => agree += 1,
            (c, j) => classified.push(format!("{s:?} chrono={} jiff={}", c.is_some(), j.is_some())),
        }
    }
    eprintln!(
        "parse dialect: agree={agree} classified={} [{}]",
        classified.len(),
        classified.join("; ")
    );
    // The canonical form is the only one the API ever feeds itself; the
    // classified set is the documented lenient-vs-strict delta.
    assert!(agree >= 8);
}

#[test]
fn chrono_jiff_age_differential() {
    // The handler's age read: today minus entry date, clamped at zero
    // afterwards. Compare every ordered pair of shared dates.
    let shared: Vec<(NaiveDate, _)> = corpus()
        .into_iter()
        .filter_map(|(y, m, d)| NaiveDate::from_ymd_opt(y, m, d))
        .filter_map(|c| parse_api_date(&canonical(c)).map(|j| (c, j)))
        .collect();
    assert!(shared.len() > 200);
    let mut compared = 0_u32;
    let mut mismatches = 0_u32;
    for (today_c, today_j) in &shared {
        for (d_c, d_j) in &shared {
            compared += 1;
            if (*today_c - *d_c).num_days() != api_age_days(*today_j, *d_j) {
                mismatches += 1;
            }
        }
    }
    eprintln!("age differential: compared={compared} mismatches={mismatches}");
    assert!(compared > 10_000);
    assert_eq!(mismatches, 0, "age mismatches");
}

#[test]
fn chrono_jiff_fallback_agrees() {
    let chrono_fallback = NaiveDate::from_ymd_opt(1970, 1, 1).expect("epoch is a valid date");
    let jiff_fallback = api_fallback_date();
    assert_eq!(
        (
            chrono_fallback.year(),
            chrono_fallback.month(),
            chrono_fallback.day()
        ),
        (
            i32::from(jiff_fallback.year()),
            jiff_fallback.month() as u32,
            jiff_fallback.day() as u32
        )
    );
}

#[test]
fn chrono_jiff_today_agrees() {
    // Both reads are the same system clock in UTC; allow a midnight race.
    let jiff_today = api_today();
    let chrono_today = Utc::now().date_naive();
    let delta = api_age_days(
        jiff_today,
        parse_api_date(&canonical(chrono_today)).expect("parses"),
    );
    eprintln!("today: jiff={jiff_today} chrono={chrono_today} delta_days={delta}");
    assert!(delta.abs() <= 1);
}
