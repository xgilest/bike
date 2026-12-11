#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{BookScope, JournalEntry, Money, PostingLine, Side, validate_kernel_entry};
use std::collections::BTreeMap;
use uuid::Uuid;

fn sample_entry(debit: i128, credit: i128, currency: &str, scale: u8) -> JournalEntry {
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
                original_amount: Money::new(debit, currency, scale),
                functional_amount: Money::new(debit, currency, scale),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
            },
            PostingLine {
                account_id: "4100000".into(),
                side: Side::Credit,
                original_amount: Money::new(credit, currency, scale),
                functional_amount: Money::new(credit, currency, scale),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
            },
        ],
    }
}

#[test]
fn balanced_entry_passes_kernel() {
    let e = sample_entry(10_000, 10_000, "USD", 2);
    let diags = validate_kernel_entry(&e, "USD", None);
    assert_eq!(diags, []);
}

#[test]
fn unbalanced_entry_fails_kernel_007() {
    let e = sample_entry(10_000, 9_900, "EUR", 2);
    let diags = validate_kernel_entry(&e, "EUR", None);
    assert!(diags.iter().any(|d| d.rule_id == "KERNEL-007"));
}

#[test]
fn canonical_cbor_hash_is_deterministic() {
    let e = sample_entry(12_100, 12_100, "EUR", 2);
    let h1 = e.canonical_hash().unwrap();
    let h2 = e.canonical_hash().unwrap();
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 64);
}

#[test]
fn reversal_swaps_sides_and_links_hash() {
    let e = sample_entry(5_000, 5_000, "JPY", 0);
    let h = e.canonical_hash().unwrap();
    let rev = e.build_reversal(
        h.clone(),
        NaiveDate::from_ymd_opt(2026, 3, 16).unwrap(),
        "Reversal".into(),
    );
    assert_eq!(rev.reverses.as_deref(), Some(h.as_str()));
    assert_eq!(rev.lines[0].side, Side::Credit);
    assert_eq!(rev.lines[1].side, Side::Debit);
    assert_eq!(validate_kernel_entry(&rev, "JPY", None), []);
}

#[test]
fn foreign_currency_line_requires_valid_fx_rate_and_exact_conversion() {
    use libro_core::FixedRate;

    let mut entry = sample_entry(9_200, 9_200, "EUR", 2);
    // Line 0 is 100.00 USD converted to 92.00 EUR, but missing fx_rate -> KERNEL-009
    entry.lines[0].original_amount = Money::new(10_000, "USD", 2);
    let diags_missing = validate_kernel_entry(&entry, "EUR", None);
    assert!(diags_missing.iter().any(|d| d.rule_id == "KERNEL-009"));

    // Wrong fx_rate (0.90 instead of 0.92) -> KERNEL-010
    entry.lines[0].fx_rate = Some(FixedRate::parse_decimal("0.90", Some("ECB".into())).unwrap());
    let diags_wrong = validate_kernel_entry(&entry, "EUR", None);
    assert!(diags_wrong.iter().any(|d| d.rule_id == "KERNEL-010"));

    // Exact fx_rate (0.92) -> passes cleanly!
    entry.lines[0].fx_rate = Some(FixedRate::parse_decimal("0.92", Some("ECB".into())).unwrap());
    assert_eq!(validate_kernel_entry(&entry, "EUR", None), []);
}
