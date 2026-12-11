#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{
    AccountKind, AccountRecord, AccountStatus, BookScope, CounterpartyRecord, CounterpartyRole,
    DimensionRecord, EconomicEvent, EntryKind, EvidenceRef, FiscalPeriod, JournalEntry, Money,
    PostingLine, Side,
};
use libro_storage::LibroRepo;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

fn temp_dir(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("libro_test_{name}_{}", Uuid::now_v7()));
    fs::create_dir_all(&p).unwrap();
    p
}

fn seed_subaccount(
    repo: &LibroRepo,
    book_id: &str,
    code: &str,
    name: &str,
    kind: AccountKind,
    normal_side: Side,
    requires_counterparty: bool,
) {
    repo.register_account(AccountRecord {
        book_id: book_id.into(),
        code: code.into(),
        name: name.into(),
        kind,
        normal_side,
        parent_code: None,
        is_postable: true,
        requires_counterparty,
        status: AccountStatus::Active,
        valid_from: Some(NaiveDate::from_ymd_opt(2020, 1, 1).unwrap()),
        valid_to: None,
        version: 1,
    })
    .unwrap();
}

fn seed_supplier(repo: &LibroRepo) -> Uuid {
    let id = Uuid::now_v7();
    repo.register_counterparty(CounterpartyRecord {
        counterparty_id: id,
        tax_id: Some("B12345678".into()),
        legal_name: "Cloud Hosting SL".into(),
        roles: BTreeSet::from([CounterpartyRole::Supplier]),
        active: true,
        effective_from: NaiveDate::from_ymd_opt(2020, 1, 1).unwrap(),
        version: 1,
    })
    .unwrap();
    id
}

#[test]
fn seal_audit_and_rebuild_index_end_to_end() {
    let dir = temp_dir("e2e");
    let mut repo = LibroRepo::init(
        &dir,
        "Acme SL".into(),
        "EUR",
        vec![
            ("pgc-es".into(), "es-pgc-2026".into()),
            ("ifrs".into(), "ifrs-core".into()),
        ],
    )
    .unwrap();

    for book in ["pgc-es", "ifrs"] {
        seed_subaccount(
            &repo,
            book,
            "6290000",
            "Hosting Services",
            AccountKind::Expense,
            Side::Debit,
            false,
        );
        seed_subaccount(
            &repo,
            book,
            "4720000",
            "Input VAT 21%",
            AccountKind::Asset,
            Side::Debit,
            false,
        );
        seed_subaccount(
            &repo,
            book,
            "4100000",
            "Hosting Supplier Payable",
            AccountKind::Liability,
            Side::Credit,
            true,
        );
    }
    let supplier_id = seed_supplier(&repo);
    repo.register_dimension(DimensionRecord {
        key: "cost_center".into(),
        value: "infra".into(),
        label: "Infrastructure".into(),
        active: true,
        version: 1,
    })
    .unwrap();

    let date = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: "Hosting provider invoice".into(),
        evidence: vec![EvidenceRef {
            hash: "inv-2026-0001".into(),
            uri: None,
            kind: Some("invoice".into()),
        }],
        counterparty_id: Some(supplier_id),
        external_ref: Some("INV-2026-0001".into()),
        idempotency_key: Some("e2e-inv-0001".into()),
        created_by: "test-suite".into(),
        metadata: BTreeMap::new(),
    };
    let mut dims = BTreeMap::new();
    dims.insert("cost_center".into(), "infra".into());
    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Common,
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 3).unwrap(),
        entry_kind: EntryKind::Standard,
        description: "March hosting".into(),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "6290000".into(),
                side: Side::Debit,
                original_amount: Money::new(10_000, "EUR", 2),
                functional_amount: Money::new(10_000, "EUR", 2),
                fx_rate: None,
                counterparty_id: None,
                dimensions: dims,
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
                account_id: "4100000".into(),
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
    };

    let draft = repo.save_draft("default", event, entry).unwrap();
    let seals = repo.seal_draft(&draft, None).unwrap();
    assert_eq!(seals.len(), 2);

    let audit_pgc = repo.audit_book("pgc-es").unwrap();
    assert!(audit_pgc.valid, "errors: {:?}", audit_pgc.errors);
    assert_eq!(audit_pgc.total_entries, 1);

    let rebuilt = repo.rebuild_index().unwrap();
    assert_eq!(rebuilt, 2);

    // Master Data (accounts, counterparties, dimensions, tax plan) must survive a full redb index rebuild.
    assert!(repo.get_account("pgc-es", "6290000").unwrap().is_some());
    assert!(repo.get_counterparty(supplier_id).unwrap().is_some());
    assert!(
        repo.get_dimension("cost_center", "infra")
            .unwrap()
            .is_some()
    );
    assert!(repo.get_tax_code("pgc-es", "IVA21").unwrap().is_some());

    let tb = repo.trial_balance("pgc-es", Some("2026-03")).unwrap();
    assert_eq!(tb.len(), 3);
    assert!(
        repo.has_evidence("pgc-es", "inv-2026-0001")
            .unwrap()
            .is_some()
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn seal_batch_chains_and_audits_cleanly() {
    let dir = temp_dir("batch");
    let mut repo = LibroRepo::init(
        &dir,
        "Batch Corp SL".into(),
        "EUR",
        vec![("pgc-es".into(), "es-pgc-2026".into())],
    )
    .unwrap();

    seed_subaccount(
        &repo,
        "pgc-es",
        "6290001",
        "Hosting Services",
        AccountKind::Expense,
        Side::Debit,
        false,
    );
    seed_subaccount(
        &repo,
        "pgc-es",
        "4720000",
        "Input VAT 21%",
        AccountKind::Asset,
        Side::Debit,
        false,
    );
    seed_subaccount(
        &repo,
        "pgc-es",
        "4100001",
        "Hosting Supplier Payable",
        AccountKind::Liability,
        Side::Credit,
        true,
    );
    let supplier_id = seed_supplier(&repo);

    let mut batch = Vec::new();
    let date = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
    for idx in 0..50usize {
        let event = EconomicEvent {
            event_id: Uuid::now_v7(),
            document_date: date,
            accrual_date: date,
            description: format!("Batch invoice #{idx}"),
            evidence: vec![EvidenceRef {
                hash: format!("blake3:batch-inv-{idx}"),
                uri: None,
                kind: Some("invoice".into()),
            }],
            counterparty_id: Some(supplier_id),
            external_ref: Some(format!("BATCH-{idx:04}")),
            idempotency_key: Some(format!("batch-key-{idx}")),
            created_by: "test-suite".into(),
            metadata: BTreeMap::new(),
        };
        let entry = JournalEntry {
            event_id: event.event_id,
            book_scope: BookScope::Specific("pgc-es".into()),
            posting_date: date,
            fiscal_period: FiscalPeriod::month(2026, 3).unwrap(),
            entry_kind: EntryKind::Standard,
            description: format!("Batch entry #{idx}"),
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
        };
        batch.push((event, entry));
    }

    let draft_batch = repo
        .save_draft_batch("payroll", Some("March 2026 Payroll".into()), batch)
        .unwrap();
    assert_eq!(draft_batch.entries.len(), 50);
    assert_eq!(repo.list_drafts().unwrap().len(), 1);

    let seals = repo.seal_draft(&draft_batch, Some("pgc-es")).unwrap();
    assert_eq!(seals.len(), 50);
    assert_eq!(seals[0].seq_no, 1);
    assert_eq!(seals[49].seq_no, 50);
    assert_eq!(repo.list_drafts().unwrap(), []);

    let audit = repo.audit_book("pgc-es").unwrap();
    assert!(audit.valid, "errors: {:?}", audit.errors);
    assert_eq!(audit.total_entries, 50);

    let rebuilt = repo.rebuild_index().unwrap();
    assert_eq!(rebuilt, 50);

    let _ = fs::remove_dir_all(&dir);
}
