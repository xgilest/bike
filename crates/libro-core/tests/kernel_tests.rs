#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{BookScope, JournalEntry, Money, PostingLine, Side, validate_kernel_entry};
use std::collections::BTreeMap;
use uuid::Uuid;

fn sample_entry(debit: i128, credit: i128) -> JournalEntry {
    JournalEntry {
        event_id: Uuid::now_v7(),
        book_scope: BookScope::Common,
        posting_date: NaiveDate::from_ymd_opt(2026, 3, 15).unwrap(),
        fiscal_period: "2026-03".into(),
        description: "Electricity invoice".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "6280000".into(),
                side: Side::Debit,
                original_amount: Money::eur(debit),
                functional_amount: Money::eur(debit),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
            },
            PostingLine {
                account_id: "4100000".into(),
                side: Side::Credit,
                original_amount: Money::eur(credit),
                functional_amount: Money::eur(credit),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
            },
        ],
    }
}

#[test]
fn balanced_entry_passes_kernel() {
    let e = sample_entry(10_000, 10_000);
    let diags = validate_kernel_entry(&e, "EUR", None);
    assert_eq!(diags, []);
}

#[test]
fn unbalanced_entry_fails_kernel_007() {
    let e = sample_entry(10_000, 9_900);
    let diags = validate_kernel_entry(&e, "EUR", None);
    assert!(diags.iter().any(|d| d.rule_id == "KERNEL-007"));
}

#[test]
fn canonical_cbor_hash_is_deterministic() {
    let e = sample_entry(12_100, 12_100);
    let h1 = e.canonical_hash().unwrap();
    let h2 = e.canonical_hash().unwrap();
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 64);
}

#[test]
fn reversal_swaps_sides_and_links_hash() {
    let e = sample_entry(5_000, 5_000);
    let h = e.canonical_hash().unwrap();
    let rev = e.build_reversal(
        h.clone(),
        NaiveDate::from_ymd_opt(2026, 3, 16).unwrap(),
        "Reversal".into(),
    );
    assert_eq!(rev.reverses.as_deref(), Some(h.as_str()));
    assert_eq!(rev.lines[0].side, Side::Credit);
    assert_eq!(rev.lines[1].side, Side::Debit);
    assert_eq!(validate_kernel_entry(&rev, "EUR", None), []);
}

#[test]
fn parse_decimal_handles_exact_fixed_point_strings() {
    assert_eq!(
        Money::parse_decimal("100.50", "EUR", 2).unwrap(),
        Money::eur(10_050)
    );
    assert_eq!(
        Money::parse_decimal("100.5", "EUR", 2).unwrap(),
        Money::eur(10_050)
    );
    assert_eq!(
        Money::parse_decimal("42", "EUR", 2).unwrap(),
        Money::eur(4_200)
    );
    assert_eq!(
        Money::parse_decimal("0.05", "EUR", 2).unwrap(),
        Money::eur(5)
    );
    assert_eq!(
        Money::parse_decimal("-12.34", "EUR", 2).unwrap(),
        Money::eur(-1_234)
    );
    // Must reject excess precision rather than silently rounding
    assert!(Money::parse_decimal("10.125", "EUR", 2).is_err());
    assert!(Money::parse_decimal("10.5.0", "EUR", 2).is_err());
    assert!(Money::parse_decimal("", "EUR", 2).is_err());
    assert!(Money::parse_decimal("abc", "EUR", 2).is_err());
}
