#![allow(clippy::cast_precision_loss)] // Benchmark rate display and threshold comparison only

use anyhow::{Result, bail};
use chrono::NaiveDate;
use clap::Parser;
use libro_core::{
    AccountKind, AccountRecord, AccountStatus, BookScope, CounterpartyRecord, CounterpartyRole,
    EconomicEvent, EntryKind, EvidenceRef, FiscalPeriod, JournalEntry, Money, PostingLine, Side,
};
use libro_rules::JurisdictionPack;
use libro_storage::LibroRepo;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::time::Instant;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "bench_throughput",
    about = "End-to-end throughput benchmark and CI performance gate for Libro Book Keeping Engine"
)]
struct Args {
    /// Number of journal entries to generate, validate, seal, audit, and re-index
    #[arg(long, default_value_t = 10_000)]
    count: usize,

    /// Emit machine-readable JSON metrics
    #[arg(long)]
    json: bool,

    /// Enforce minimum throughput/latency thresholds (exits non-zero on regression)
    #[arg(long)]
    check: bool,

    /// Minimum validation throughput (entries/s) when --check is enabled
    #[arg(long, default_value_t = 20_000.0)]
    min_validate_rate: f64,

    /// Minimum atomic batch seal throughput (entries/s) when --check is enabled
    #[arg(long, default_value_t = 5_000.0)]
    min_seal_rate: f64,

    /// Minimum cryptographic audit throughput (entries/s) when --check is enabled
    #[arg(long, default_value_t = 5_000.0)]
    min_audit_rate: f64,

    /// Minimum redb index rebuild throughput (entries/s) when --check is enabled
    #[arg(long, default_value_t = 10_000.0)]
    min_rebuild_rate: f64,

    /// Maximum trial balance query latency (milliseconds) when --check is enabled
    #[arg(long, default_value_t = 10.0)]
    max_balance_ms: f64,
}

#[derive(Serialize)]
struct BenchMetrics {
    count: usize,
    validate_ms: f64,
    validate_entries_per_sec: f64,
    seal_ms: f64,
    seal_entries_per_sec: f64,
    trial_balance_us: f64,
    audit_ms: f64,
    audit_entries_per_sec: f64,
    rebuild_ms: f64,
    rebuild_entries_per_sec: f64,
    audit_valid: bool,
    passed_gate: bool,
    failures: Vec<String>,
}

fn build_sample(idx: usize, supplier_id: Uuid) -> Result<(EconomicEvent, JournalEntry)> {
    let day = ((idx % 28) + 1) as u32;
    let date = NaiveDate::from_ymd_opt(2026, 3, day)
        .ok_or_else(|| anyhow::anyhow!("invalid benchmark date"))?;
    let base = 10_000 + (idx as i128 % 50_000);
    let vat = (base * 21) / 100;
    let total = base + vat;

    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: format!("Supplier invoice #{idx}"),
        evidence: vec![EvidenceRef {
            hash: format!("blake3:bench-inv-{idx:06}"),
            uri: None,
            kind: Some("invoice".into()),
        }],
        counterparty_id: Some(supplier_id),
        external_ref: Some(format!("BENCH-{idx:06}")),
        idempotency_key: None,
        created_by: "bench".into(),
        metadata: BTreeMap::new(),
    };

    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Specific("pgc-es".into()),
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 3)?,
        entry_kind: EntryKind::Standard,
        description: format!("Cloud services #{idx}"),
        reverses: None,
        lines: vec![
            PostingLine {
                account_id: "6290001".into(),
                side: Side::Debit,
                original_amount: Money::new(base, "EUR", 2),
                functional_amount: Money::new(base, "EUR", 2),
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
                original_amount: Money::new(vat, "EUR", 2),
                functional_amount: Money::new(vat, "EUR", 2),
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
                original_amount: Money::new(total, "EUR", 2),
                functional_amount: Money::new(total, "EUR", 2),
                fx_rate: None,
                counterparty_id: Some(supplier_id),
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            },
        ],
    };

    Ok((event, entry))
}

fn main() -> Result<()> {
    let args = Args::parse();
    let count = args.count;

    let dir = std::env::temp_dir().join(format!("libro_bench_{}", Uuid::now_v7()));
    fs::create_dir_all(&dir)?;

    let mut repo = LibroRepo::init(
        &dir,
        "Benchmark Corp SL".into(),
        "EUR",
        vec![("pgc-es".into(), "es-pgc-2026".into())],
    )?;
    let pack = JurisdictionPack::load("es-pgc-2026")?;

    let epoch =
        NaiveDate::from_ymd_opt(2020, 1, 1).ok_or_else(|| anyhow::anyhow!("invalid epoch date"))?;
    for (code, name, kind, side, req_cp) in [
        (
            "6290001",
            "Cloud Services",
            AccountKind::Expense,
            Side::Debit,
            false,
        ),
        (
            "4720000",
            "Input VAT 21%",
            AccountKind::Asset,
            Side::Debit,
            false,
        ),
        (
            "4100001",
            "Cloud Supplier Payable",
            AccountKind::Liability,
            Side::Credit,
            true,
        ),
    ] {
        repo.register_account(AccountRecord {
            book_id: "pgc-es".into(),
            code: code.into(),
            name: name.into(),
            kind,
            normal_side: side,
            parent_code: None,
            is_postable: true,
            requires_counterparty: req_cp,
            status: AccountStatus::Active,
            valid_from: Some(epoch),
            valid_to: None,
            version: 1,
        })?;
    }
    let supplier_id = Uuid::now_v7();
    repo.register_counterparty(CounterpartyRecord {
        counterparty_id: supplier_id,
        tax_id: Some("B12345678".into()),
        legal_name: "Benchmark Supplier SL".into(),
        roles: BTreeSet::from([CounterpartyRole::Supplier]),
        active: true,
        effective_from: epoch,
        version: 1,
    })?;

    let mut items = Vec::with_capacity(count);
    for i in 0..count {
        items.push(build_sample(i, supplier_id)?);
    }

    // 1. Validate all N entries against es-pgc-2026 (Kernel + COA + CEL + redb)
    let t1 = Instant::now();
    for (event, entry) in &items {
        let rep = pack.validate_entry(&repo, "pgc-es", event, entry, None)?;
        if !rep.valid {
            bail!("unexpected validation failure: {:?}", rep.diagnostics);
        }
    }
    let val_dur = t1.elapsed();
    let val_rate = count as f64 / val_dur.as_secs_f64();

    // 2. Atomic Batch Seal (1 .seg + 1 HEAD + 1 redb txn)
    let t2 = Instant::now();
    let seals = repo.seal_batch(&items, Some("pgc-es"))?;
    let seal_dur = t2.elapsed();
    let seal_rate = seals.len() as f64 / seal_dur.as_secs_f64();

    // 3. Trial Balance query
    let t3 = Instant::now();
    let tb = repo.trial_balance("pgc-es", Some("2026-03"))?;
    let bal_dur = t3.elapsed();

    // 4. Full cryptographic audit (CBOR re-hash + BLAKE3 chain + Ed25519 verify)
    let t4 = Instant::now();
    let audit = repo.audit_book("pgc-es")?;
    let audit_dur = t4.elapsed();
    let audit_rate = count as f64 / audit_dur.as_secs_f64();

    // 5. Rebuild redb index from scratch in 1 single transaction
    let t5 = Instant::now();
    let rebuilt = repo.rebuild_index()?;
    let rebuild_dur = t5.elapsed();
    let rebuild_rate = rebuilt as f64 / rebuild_dur.as_secs_f64();

    let _ = fs::remove_dir_all(&dir);

    let mut failures = Vec::new();
    if !audit.valid {
        failures.push(format!("cryptographic audit failed: {:?}", audit.errors));
    }
    if args.check {
        if val_rate < args.min_validate_rate {
            failures.push(format!(
                "validate throughput {val_rate:.0}/s < minimum {:.0}/s",
                args.min_validate_rate
            ));
        }
        if seal_rate < args.min_seal_rate {
            failures.push(format!(
                "seal throughput {seal_rate:.0}/s < minimum {:.0}/s",
                args.min_seal_rate
            ));
        }
        if audit_rate < args.min_audit_rate {
            failures.push(format!(
                "audit throughput {audit_rate:.0}/s < minimum {:.0}/s",
                args.min_audit_rate
            ));
        }
        if rebuild_rate < args.min_rebuild_rate {
            failures.push(format!(
                "rebuild throughput {rebuild_rate:.0}/s < minimum {:.0}/s",
                args.min_rebuild_rate
            ));
        }
        let bal_ms = bal_dur.as_secs_f64() * 1_000.0;
        if bal_ms > args.max_balance_ms {
            failures.push(format!(
                "trial balance latency {bal_ms:.2}ms > maximum {:.2}ms",
                args.max_balance_ms
            ));
        }
    }

    let metrics = BenchMetrics {
        count,
        validate_ms: val_dur.as_secs_f64() * 1_000.0,
        validate_entries_per_sec: val_rate,
        seal_ms: seal_dur.as_secs_f64() * 1_000.0,
        seal_entries_per_sec: seal_rate,
        trial_balance_us: bal_dur.as_secs_f64() * 1_000_000.0,
        audit_ms: audit_dur.as_secs_f64() * 1_000.0,
        audit_entries_per_sec: audit_rate,
        rebuild_ms: rebuild_dur.as_secs_f64() * 1_000.0,
        rebuild_entries_per_sec: rebuild_rate,
        audit_valid: audit.valid,
        passed_gate: failures.is_empty(),
        failures,
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&metrics)?);
    } else {
        println!("=== Libro Book Keeping Engine Benchmark ({count} entries, --release) ===");
        println!(
            "1. Validate ({count} entries, es-pgc-2026): {:.2}ms ({:.0} entries/s, {:.1} µs/entry)",
            metrics.validate_ms,
            metrics.validate_entries_per_sec,
            metrics.validate_ms * 1_000.0 / count as f64
        );
        println!(
            "2. Atomic Batch Seal ({count} entries): {:.2}ms ({:.0} entries/s)",
            metrics.seal_ms, metrics.seal_entries_per_sec
        );
        println!(
            "3. Trial Balance ({} accounts): {:.2}µs",
            tb.len(),
            metrics.trial_balance_us
        );
        println!(
            "4. Full Cryptographic Audit ({count} entries, valid={}): {:.2}ms ({:.0} entries/s)",
            metrics.audit_valid, metrics.audit_ms, metrics.audit_entries_per_sec
        );
        println!(
            "5. Rebuild redb Index ({rebuilt} entries): {:.2}ms ({:.0} entries/s)",
            metrics.rebuild_ms, metrics.rebuild_entries_per_sec
        );
        if args.check {
            if metrics.passed_gate {
                println!("Performance Gate: PASSED");
            } else {
                println!("Performance Gate: FAILED");
                for f in &metrics.failures {
                    println!("  - {f}");
                }
            }
        }
    }

    if !metrics.passed_gate {
        std::process::exit(1);
    }
    Ok(())
}
