#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{BookScope, EconomicEvent, EvidenceRef, JournalEntry, Money, PostingLine, Side};
use libro_rules::{JurisdictionPack, run_wasm_validator_sandbox};
use libro_storage::LibroRepo;
use std::collections::BTreeMap;
use uuid::Uuid;

#[test]
fn pgc_catches_missing_vat_472_and_passes_when_fixed() {
    let dir = std::env::temp_dir().join(format!("libro_rules_test_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let repo = LibroRepo::init(
        &dir,
        "Test SL".into(),
        "EUR",
        vec![("pgc-es".into(), "es-pgc-2026".into())],
    )
    .unwrap();
    let pack = JurisdictionPack::load("es-pgc-2026").unwrap();

    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        occurred_at: NaiveDate::from_ymd_opt(2026, 3, 12).unwrap(),
        description: "Cloud services".into(),
        evidence: vec![EvidenceRef {
            hash: "sha256:abc123".into(),
            uri: None,
            kind: Some("invoice".into()),
        }],
        counterparty_id: Some("B87654321".into()),
        metadata: BTreeMap::new(),
    };

    let bad_entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Common,
        posting_date: NaiveDate::from_ymd_opt(2026, 3, 12).unwrap(),
        fiscal_period: "2026-03".into(),
        description: "Cloud without VAT 472".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "6290001".into(),
                side: Side::Debit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
            },
            PostingLine {
                account_id: "4100001".into(),
                side: Side::Credit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
            },
        ],
    };

    let rep = pack
        .validate_entry(&repo, "pgc-es", &event, &bad_entry, Some("draft:1"))
        .unwrap();
    assert!(!rep.valid);
    assert!(rep.diagnostics.iter().any(|d| d.rule_id == "PGC-001"));

    let good_entry = JournalEntry {
        lines: vec![
            PostingLine {
                account_id: "6290001".into(),
                side: Side::Debit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
            },
            PostingLine {
                account_id: "4720000".into(),
                side: Side::Debit,
                original_amount: Money::new(2_100, "EUR", 2),
                functional_amount: Money::new(2_100, "EUR", 2),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
            },
            PostingLine {
                account_id: "4100001".into(),
                side: Side::Credit,
                original_amount: Money::new(12_100, "EUR", 2),
                functional_amount: Money::new(12_100, "EUR", 2),
                fx_rate: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
            },
        ],
        ..bad_entry
    };
    let fixed_report = pack
        .validate_entry(&repo, "pgc-es", &event, &good_entry, Some("draft:1"))
        .unwrap();
    assert!(
        fixed_report.valid,
        "unexpected diags: {:?}",
        fixed_report.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn wasm_sandbox_executes_cleanly() {
    let wasm: &[u8] = &[
        0x00, 0x61, 0x73, 0x6d, // magic
        0x01, 0x00, 0x00, 0x00, // version 1
        0x01, 0x06, 0x01, 0x60, 0x01, 0x7e, 0x01, 0x7f, // type: (i64) -> i32
        0x03, 0x02, 0x01, 0x00, // func 0 has type 0
        0x07, 0x18, 0x01, 0x14, // export "validate_total_debit"
        b'v', b'a', b'l', b'i', b'd', b'a', b't', b'e', b'_', b't', b'o', b't', b'a', b'l', b'_',
        b'd', b'e', b'b', b'i', b't', 0x00, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x00,
        0x0b, // body: i32.const 0; end
    ];
    let res = run_wasm_validator_sandbox(wasm, 12_100).unwrap();
    assert_eq!(res, 0);
}
