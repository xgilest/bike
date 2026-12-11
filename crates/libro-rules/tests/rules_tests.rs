#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{
    AccountKind, AccountRecord, AccountStatus, BookScope, CounterpartyRecord, CounterpartyRole,
    DimensionRecord, EconomicEvent, EntryKind, EvidenceRef, FiscalPeriod, FixedRate, JournalEntry,
    Money, PostingLine, Side, TaxDetail,
};
use libro_rules::{BatchValidation, JurisdictionPack, run_wasm_validator_sandbox};
use libro_storage::LibroRepo;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

fn register_subaccount(
    repo: &LibroRepo,
    code: &str,
    name: &str,
    kind: AccountKind,
    normal_side: Side,
    is_postable: bool,
    requires_counterparty: bool,
) {
    repo.register_account(AccountRecord {
        book_id: "pgc-es".into(),
        code: code.into(),
        name: name.into(),
        kind,
        normal_side,
        parent_code: None,
        is_postable,
        requires_counterparty,
        status: AccountStatus::Active,
        valid_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
        valid_to: None,
        version: 1,
    })
    .unwrap();
}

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

    register_subaccount(
        &repo,
        "6290001",
        "Cloud Services",
        AccountKind::Expense,
        Side::Debit,
        true,
        false,
    );
    register_subaccount(
        &repo,
        "4720000",
        "Input VAT 21%",
        AccountKind::Asset,
        Side::Debit,
        true,
        false,
    );
    register_subaccount(
        &repo,
        "4100001",
        "Cloud Vendor Payable",
        AccountKind::Liability,
        Side::Credit,
        true,
        true,
    );
    let supplier_id = Uuid::now_v7();
    repo.register_counterparty(CounterpartyRecord {
        counterparty_id: supplier_id,
        tax_id: Some("B87654321".into()),
        legal_name: "Cloud Vendor SL".into(),
        roles: BTreeSet::from([CounterpartyRole::Supplier]),
        active: true,
        effective_from: NaiveDate::from_ymd_opt(2020, 1, 1).unwrap(),
        version: 1,
    })
    .unwrap();

    let date = NaiveDate::from_ymd_opt(2026, 3, 12).unwrap();
    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: "Cloud services".into(),
        evidence: vec![EvidenceRef {
            hash: "sha256:abc123".into(),
            uri: None,
            kind: Some("invoice".into()),
        }],
        counterparty_id: Some(supplier_id),
        external_ref: Some("INV-001".into()),
        idempotency_key: None,
        created_by: "test".into(),
        metadata: BTreeMap::new(),
    };

    let bad_entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Common,
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 3).unwrap(),
        entry_kind: EntryKind::Standard,
        description: "Cloud without VAT 472".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "6290001".into(),
                side: Side::Debit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "4100001".into(),
                side: Side::Credit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: Some(supplier_id),
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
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
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("IVA21".into()),
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "4720000".into(),
                side: Side::Debit,
                original_amount: Money::new(2_100, "EUR", 2),
                functional_amount: Money::new(2_100, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "4100001".into(),
                side: Side::Credit,
                original_amount: Money::new(12_100, "EUR", 2),
                functional_amount: Money::new(12_100, "EUR", 2),
                fx_rate: None,
                counterparty_id: Some(supplier_id),
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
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
fn referential_integrity_enforces_accounts_counterparties_dimensions_and_idempotency() {
    let dir = std::env::temp_dir().join(format!("libro_ref_test_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let repo = LibroRepo::init(
        &dir,
        "Ref Corp SL".into(),
        "EUR",
        vec![("pgc-es".into(), "es-pgc-2026".into())],
    )
    .unwrap();
    let pack = JurisdictionPack::load("es-pgc-2026").unwrap();

    // Register a non-postable header account and a dimension catalog key
    register_subaccount(
        &repo,
        "62",
        "External Services (Header)",
        AccountKind::Expense,
        Side::Debit,
        false,
        false,
    );
    repo.register_dimension(DimensionRecord {
        key: "cost_center".into(),
        value: "eng".into(),
        label: "Engineering".into(),
        active: true,
        version: 1,
    })
    .unwrap();

    let date = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
    let unknown_cp = Uuid::now_v7();
    let mut bad_dims = BTreeMap::new();
    bad_dims.insert("cost_center".into(), "nonexistent".into());

    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: "Referential integrity violations".into(),
        evidence: Vec::new(),
        counterparty_id: Some(unknown_cp),
        external_ref: None,
        idempotency_key: Some("dup-key-1".into()),
        created_by: "test".into(),
        metadata: BTreeMap::new(),
    };
    let bad_entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Specific("pgc-es".into()),
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 4).unwrap(),
        entry_kind: EntryKind::Standard,
        description: "Violates REF-001, REF-002, REF-004, REF-005, REF-006".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "62".into(), // REF-002 header account
                side: Side::Debit,
                original_amount: Money::new(5_000, "EUR", 2),
                functional_amount: Money::new(5_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: bad_dims, // REF-006 unregistered dimension value
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "6299999".into(), // REF-001 unregistered subaccount
                side: Side::Debit,
                original_amount: Money::new(5_000, "EUR", 2),
                functional_amount: Money::new(5_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "410".into(), // REF-005 requires counterparty (event has unknown cp, line has none)
                side: Side::Credit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
        ],
    };

    let rep = pack
        .validate_entry(&repo, "pgc-es", &event, &bad_entry, None)
        .unwrap();
    assert!(!rep.valid);
    for expected_rule in ["REF-001", "REF-002", "REF-004", "REF-006"] {
        assert!(
            rep.diagnostics.iter().any(|d| d.rule_id == expected_rule),
            "expected {expected_rule} in {:?}",
            rep.diagnostics
        );
    }

    // Check REF-005 when neither event nor line carries a counterparty on account 410
    let event_no_cp = EconomicEvent {
        counterparty_id: None,
        ..event.clone()
    };
    let rep_no_cp = pack
        .validate_entry(&repo, "pgc-es", &event_no_cp, &bad_entry, None)
        .unwrap();
    assert!(
        rep_no_cp.diagnostics.iter().any(|d| d.rule_id == "REF-005"),
        "expected REF-005 in {:?}",
        rep_no_cp.diagnostics
    );

    // Check REF-007 duplicate idempotency_key within the same BatchValidation
    let valid_entry = JournalEntry {
        event_id: event_no_cp.event_id,
        book_scope: BookScope::Specific("pgc-es".into()),
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 4).unwrap(),
        entry_kind: EntryKind::Standard,
        description: "Idempotent posting".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "572".into(),
                side: Side::Debit,
                original_amount: Money::new(1_000, "EUR", 2),
                functional_amount: Money::new(1_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "100".into(),
                side: Side::Credit,
                original_amount: Money::new(1_000, "EUR", 2),
                functional_amount: Money::new(1_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
        ],
    };
    let mut batch = BatchValidation::default();
    let first = batch
        .validate(&pack, &repo, "pgc-es", &event_no_cp, &valid_entry, None)
        .unwrap();
    assert!(first.valid, "{:?}", first.diagnostics);
    let second = batch
        .validate(&pack, &repo, "pgc-es", &event_no_cp, &valid_entry, None)
        .unwrap();
    assert!(!second.valid);
    assert!(
        second.diagnostics.iter().any(|d| d.rule_id == "REF-007"),
        "expected REF-007 in {:?}",
        second.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tax_plan_enforces_registered_codes_rates_and_regimes_from_pack() {
    let dir = std::env::temp_dir().join(format!("libro_tax_plan_test_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let repo = LibroRepo::init(
        &dir,
        "Tax Plan SL".into(),
        "EUR",
        vec![("pgc-es".into(), "es-pgc-2026".into())],
    )
    .unwrap();
    let pack = JurisdictionPack::load("es-pgc-2026").unwrap();

    // Seeded automatically from es-pgc-2026 [[taxes]]
    assert!(repo.has_tax_plan("pgc-es").unwrap());
    let iva21 = repo.get_tax_code("pgc-es", "IVA21").unwrap().unwrap();
    assert_eq!(iva21.regime, "general");

    let date = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: "Tax plan checks".into(),
        evidence: Vec::new(),
        counterparty_id: None,
        external_ref: None,
        idempotency_key: None,
        created_by: "test".into(),
        metadata: BTreeMap::new(),
    };

    // 1. Unknown tax code -> TAX-001
    let bad_code = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Specific("pgc-es".into()),
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 3).unwrap(),
        entry_kind: EntryKind::Standard,
        description: "Unknown tax code".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "572".into(),
                side: Side::Debit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: Some("FAKE99".into()),
                tax_detail: None,
                open_item: None,
            },
            PostingLine {
                account_id: "100".into(),
                side: Side::Credit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
        ],
    };
    let report_unknown = pack
        .validate_entry(&repo, "pgc-es", &event, &bad_code, None)
        .unwrap();
    assert!(
        report_unknown
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "TAX-001"),
        "expected TAX-001 in {:?}",
        report_unknown.diagnostics
    );

    // 2. Wrong rate (10% instead of 21%) and wrong regime ("exempt" instead of "general") -> TAX-003 & TAX-004
    let mut bad_detail = bad_code.clone();
    bad_detail.lines[0].tax_code = None;
    bad_detail.lines[0].original_amount = Money::new(1_000, "EUR", 2);
    bad_detail.lines[0].functional_amount = Money::new(1_000, "EUR", 2);
    bad_detail.lines[0].tax_detail = Some(TaxDetail {
        tax_code: "IVA21".into(),
        tax_base: Money::new(10_000, "EUR", 2),
        rate: FixedRate::parse_decimal("0.10", None).unwrap(),
        regime: Some("exempt".into()),
    });
    bad_detail.lines[1].original_amount = Money::new(1_000, "EUR", 2);
    bad_detail.lines[1].functional_amount = Money::new(1_000, "EUR", 2);
    let report_mismatch = pack
        .validate_entry(&repo, "pgc-es", &event, &bad_detail, None)
        .unwrap();
    assert!(
        report_mismatch
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "TAX-003"),
        "expected TAX-003 in {:?}",
        report_mismatch.diagnostics
    );
    assert!(
        report_mismatch
            .diagnostics
            .iter()
            .any(|d| d.rule_id == "TAX-004"),
        "expected TAX-004 in {:?}",
        report_mismatch.diagnostics
    );

    // 3. Exact rate 21% and matching regime -> valid
    let mut good_detail = bad_detail;
    good_detail.lines[0].original_amount = Money::new(2_100, "EUR", 2);
    good_detail.lines[0].functional_amount = Money::new(2_100, "EUR", 2);
    good_detail.lines[0].tax_detail = Some(TaxDetail {
        tax_code: "IVA21".into(),
        tax_base: Money::new(10_000, "EUR", 2),
        rate: FixedRate::parse_decimal("0.21", None).unwrap(),
        regime: Some("general".into()),
    });
    good_detail.lines[1].original_amount = Money::new(2_100, "EUR", 2);
    good_detail.lines[1].functional_amount = Money::new(2_100, "EUR", 2);
    let report_valid = pack
        .validate_entry(&repo, "pgc-es", &event, &good_detail, None)
        .unwrap();
    assert!(
        report_valid.valid,
        "unexpected diags: {:?}",
        report_valid.diagnostics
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
