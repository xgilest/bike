use anyhow::{Context, Result, bail};
use chrono::Utc;
use libro::{BatchReport, EntryPayload, LibroRepo};
use libro_core::{
    AccountKind, AccountRecord, AccountStatus, CounterpartyRecord, CounterpartyRole,
    DimensionRecord, FiscalCalendar, FixedRate, Money, PeriodGranularity, Severity, Side,
    TaxCodeRecord,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use uuid::Uuid;

fn print_report(batch: &BatchReport) {
    println!(
        "Draft [{}]: {} entries",
        &batch.batch_id.to_string()[..8],
        batch.count
    );
    for entry in &batch.entries {
        for report in &entry.validations {
            println!(
                "  [{}] Book '{}': {}",
                entry.description,
                report.book,
                if report.valid { "OK" } else { "ERROR" }
            );
            for diagnostic in &report.diagnostics {
                let tag = match diagnostic.severity {
                    Severity::Error => "ERROR",
                    Severity::Warning => "WARN",
                    Severity::Info => "INFO",
                };
                println!("    [{tag} {}] {}", diagnostic.rule_id, diagnostic.message);
                if let Some(hint) = &diagnostic.hint {
                    println!("      Hint: {hint}");
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)] // Direct CLI subcommand flag forwarding
pub(crate) fn cmd_init(
    workspace: &Path,
    json_out: bool,
    entity: String,
    standard: String,
    currency: &str,
    fiscal_start_month: u8,
    quarterly: bool,
    extra_books: Vec<String>,
) -> Result<()> {
    let mut additional = Vec::new();
    for spec in extra_books {
        let (book, pack) = spec
            .split_once(':')
            .context("Use --book <book_id>:<pack_id>")?;
        additional.push((book.to_owned(), pack.to_owned()));
    }
    let granularity = if quarterly {
        PeriodGranularity::Quarterly
    } else {
        PeriodGranularity::Monthly
    };
    let calendar = FiscalCalendar::new(fiscal_start_month, granularity, 1)?;
    let repo = libro::initialize_with_calendar(
        workspace, entity, standard, currency, calendar, additional,
    )?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&repo.config())?);
    } else {
        println!(
            "Initialized accounting repository for '{}' ({}) at {}",
            repo.config().entity_name,
            repo.config().functional_currency,
            repo.root().display()
        );
        for b in repo.config().books.values() {
            println!("  - Book '{}': standard {}", b.book_id, b.pack_id);
        }
    }
    Ok(())
}

pub(crate) fn cmd_accounts(
    workspace: &Path,
    json_out: bool,
    query: Option<&str>,
    book: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let q = query.unwrap_or("").to_lowercase();
    let results: Vec<_> = repo
        .list_accounts(book_id)?
        .into_iter()
        .filter(|a| {
            q.is_empty() || a.code.to_lowercase().contains(&q) || a.name.to_lowercase().contains(&q)
        })
        .collect();

    if json_out {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else {
        println!(
            "Chart of Accounts — book '{book_id}' ({} accounts):",
            results.len()
        );
        for a in results {
            let postable = if a.is_postable {
                "postable"
            } else {
                "header  "
            };
            println!("  {:<10} {:?} | {postable} | {}", a.code, a.kind, a.name);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Direct CLI subcommand flag forwarding
pub(crate) fn cmd_account_add(
    workspace: &Path,
    json_out: bool,
    code: String,
    name: String,
    kind: &str,
    book: Option<&str>,
    header: bool,
    requires_counterparty: bool,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book).to_string();
    let (acct_kind, normal_side) = match kind.to_lowercase().as_str() {
        "asset" => (AccountKind::Asset, Side::Debit),
        "liability" => (AccountKind::Liability, Side::Credit),
        "equity" => (AccountKind::Equity, Side::Credit),
        "revenue" => (AccountKind::Revenue, Side::Credit),
        "expense" => (AccountKind::Expense, Side::Debit),
        other => bail!(
            "Invalid account kind '{other}' (expected asset|liability|equity|revenue|expense)"
        ),
    };
    let record = repo.register_account(AccountRecord {
        book_id,
        code,
        name,
        kind: acct_kind,
        normal_side,
        is_postable: !header,
        parent_code: None,
        requires_counterparty,
        status: AccountStatus::Active,
        valid_from: None,
        valid_to: None,
        version: 1,
    })?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        println!(
            "Registered account '{}' ({}) in book '{}' (v{})",
            record.code, record.name, record.book_id, record.version
        );
    }
    Ok(())
}

pub(crate) fn cmd_counterparty_add(
    workspace: &Path,
    json_out: bool,
    legal_name: String,
    tax_id: Option<String>,
    role: &str,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let cp_role = match role.to_lowercase().as_str() {
        "customer" => CounterpartyRole::Customer,
        "supplier" => CounterpartyRole::Supplier,
        "employee" => CounterpartyRole::Employee,
        "bank" => CounterpartyRole::Bank,
        "tax_authority" => CounterpartyRole::TaxAuthority,
        "intercompany" => CounterpartyRole::Intercompany,
        _ => CounterpartyRole::Other,
    };
    let mut roles = BTreeSet::new();
    roles.insert(cp_role);
    let record = repo.register_counterparty(CounterpartyRecord {
        counterparty_id: Uuid::now_v7(),
        tax_id,
        legal_name,
        roles,
        active: true,
        effective_from: Utc::now().date_naive(),
        version: 1,
    })?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        println!(
            "Registered counterparty '{}' — ID: {} (v{})",
            record.legal_name, record.counterparty_id, record.version
        );
    }
    Ok(())
}

pub(crate) fn cmd_counterparty_list(workspace: &Path, json_out: bool) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let list = repo.list_counterparties()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&list)?);
    } else if list.is_empty() {
        println!("No counterparties registered.");
    } else {
        for cp in list {
            println!(
                "  {} | {} | tax_id={}",
                cp.counterparty_id,
                cp.legal_name,
                cp.tax_id.as_deref().unwrap_or("-")
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_dimension_add(
    workspace: &Path,
    json_out: bool,
    key: String,
    value: String,
    label: Option<String>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let record = repo.register_dimension(DimensionRecord {
        label: label.unwrap_or_else(|| value.clone()),
        key,
        value,
        active: true,
        version: 1,
    })?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        println!(
            "Registered dimension '{}={}' ({}) v{}",
            record.key, record.value, record.label, record.version
        );
    }
    Ok(())
}

pub(crate) fn cmd_dimension_list(workspace: &Path, json_out: bool) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let list = repo.list_dimensions()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&list)?);
    } else if list.is_empty() {
        println!("No dimensions registered.");
    } else {
        for d in list {
            println!("  {}={} ({})", d.key, d.value, d.label);
        }
    }
    Ok(())
}

pub(crate) fn cmd_taxes(
    workspace: &Path,
    json_out: bool,
    query: Option<&str>,
    book: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let q = query.unwrap_or("").to_lowercase();
    let results: Vec<_> = repo
        .list_tax_codes(book_id)?
        .into_iter()
        .filter(|t| {
            q.is_empty()
                || t.code.to_lowercase().contains(&q)
                || t.name.to_lowercase().contains(&q)
                || t.regime.to_lowercase().contains(&q)
        })
        .collect();
    if json_out {
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else if results.is_empty() {
        println!("No tax codes registered for book '{book_id}'.");
    } else {
        println!("Tax Plan — book '{book_id}' ({} codes):", results.len());
        for t in results {
            println!(
                "  {:<10} {}/{} | {:<14} | {}",
                t.code, t.rate.numerator, t.rate.denominator, t.regime, t.name
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Direct CLI subcommand flag forwarding
pub(crate) fn cmd_tax_add(
    workspace: &Path,
    json_out: bool,
    code: String,
    name: String,
    rate: &str,
    regime: String,
    account_prefix: Option<String>,
    book: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book).to_string();
    let parsed_rate = FixedRate::parse_decimal(rate, None)?;
    let record = repo.register_tax_code(TaxCodeRecord {
        book_id,
        code,
        name,
        rate: parsed_rate,
        regime,
        account_prefix,
        active: true,
        valid_from: None,
        valid_to: None,
        version: 1,
    })?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        println!(
            "Registered tax code '{}' ({}/{}, regime '{}') in book '{}' v{}",
            record.code,
            record.rate.numerator,
            record.rate.denominator,
            record.regime,
            record.book_id,
            record.version
        );
    }
    Ok(())
}

pub(crate) fn cmd_entry_add(
    workspace: &Path,
    json_out: bool,
    file: Option<PathBuf>,
    batch: Option<String>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let raw = if let Some(p) = file {
        fs::read_to_string(&p).with_context(|| format!("Failed to read {}", p.display()))?
    } else {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        buf
    };
    let payload: EntryPayload =
        serde_json::from_str(&raw).context("Invalid entry or batch JSON payload")?;
    let report = libro::propose(&repo, "default", payload, batch)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(())
}

pub(crate) fn cmd_pending(workspace: &Path, json_out: bool) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let batches = repo.list_drafts()?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&batches)?);
    } else if batches.is_empty() {
        println!("No pending entries awaiting approval.");
    } else {
        let total_entries: usize = batches.iter().map(|b| b.entries.len()).sum();
        println!(
            "Pending batches ({}, {total_entries} total entries):",
            batches.len()
        );
        for b in batches {
            let short = &b.batch_id.to_string()[..8];
            let title = b.label.as_deref().unwrap_or_else(|| {
                b.entries
                    .first()
                    .map_or("Untitled batch", |e| e.entry.description.as_str())
            });
            let date = b
                .entries
                .first()
                .map_or_else(|| "-".to_string(), |e| e.entry.posting_date.to_string());
            println!(
                "  [{short}] {date} | {title} ({} {})",
                b.entries.len(),
                if b.entries.len() == 1 {
                    "entry"
                } else {
                    "entries"
                }
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_check(workspace: &Path, json_out: bool) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let results = libro::check(&repo)?;
    let valid = results.iter().all(|b| b.valid);
    let count: usize = results.iter().map(|b| b.count).sum();
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(
                &json!({"valid":valid,"checked_batches":results.len(),"checked_entries":count,"results":results})
            )?
        );
    } else {
        for batch in &results {
            print_report(batch);
        }
        println!(
            "Checked {count} entries in {} pending batches.",
            results.len()
        );
    }
    if !valid {
        std::process::exit(1);
    }
    Ok(())
}

pub(crate) fn cmd_discard(
    workspace: &Path,
    json_out: bool,
    id: Option<&str>,
    all: bool,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    if !all && id.is_none() {
        bail!("Specify a batch ID or pass --all.");
    }
    let discarded_ids = libro::discard(&repo, if all { None } else { id })?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "discarded": discarded_ids }))?
        );
    } else if discarded_ids.is_empty() {
        println!("No pending drafts to discard.");
    } else {
        for id in discarded_ids {
            println!("Discarded draft batch [{}].", &id.to_string()[..8]);
        }
    }
    Ok(())
}

pub(crate) fn cmd_approve(
    workspace: &Path,
    json_out: bool,
    id: Option<&str>,
    all: bool,
    book: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    if !all && id.is_none() {
        bail!("Specify a batch ID or pass --all.");
    }
    let all_seals = libro::approve(&repo, if all { None } else { id }, book)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&all_seals)?);
    } else if all_seals.len() <= 10 {
        for s in &all_seals {
            println!(
                "Posted entry #{} in '{}' ({}) — hash {}...",
                s.seq_no,
                s.book_id,
                s.fiscal_year,
                &s.chain_hash[..12]
            );
        }
    } else {
        let mut by_book: BTreeMap<&str, (u64, u64, usize, &str)> = BTreeMap::new();
        for s in &all_seals {
            let slot = by_book.entry(s.book_id.as_str()).or_insert((
                s.seq_no,
                s.seq_no,
                0,
                s.chain_hash.as_str(),
            ));
            slot.1 = s.seq_no;
            slot.2 += 1;
            slot.3 = s.chain_hash.as_str();
        }
        for (book_id, (first, last, count, head_hash)) in by_book {
            println!(
                "Posted {count} entries (#{first}..#{last}) in '{book_id}' — HEAD {}...",
                &head_hash[..12]
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_reverse(
    workspace: &Path,
    json_out: bool,
    seq_no: u64,
    fiscal_year: u16,
    book: Option<&str>,
    reason: Option<String>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let seals = libro::reverse(&repo, book, fiscal_year, seq_no, None, reason)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&seals)?);
    } else if let Some(s) = seals.first() {
        println!(
            "Reversed {fiscal_year} entry #{seq_no} in '{book_id}' via reversing entry #{} (hash {}...)",
            s.seq_no,
            &s.chain_hash[..12]
        );
    }
    Ok(())
}

pub(crate) fn cmd_balance(
    workspace: &Path,
    json_out: bool,
    book: Option<&str>,
    period: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let rows = repo.trial_balance(book_id, period)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        println!(
            "Trial Balance — book '{book_id}' ({}):",
            repo.config().functional_currency
        );
        println!(
            "{:<12} {:>14} {:>14} {:>14}",
            "Account", "Debit", "Credit", "Balance"
        );
        let (sum_d, sum_c) = libro::balance_totals(&rows)?;
        for r in &rows {
            let d = Money::from_minor(r.debit, &repo.config().functional_currency);
            let c = Money::from_minor(r.credit, &repo.config().functional_currency);
            let n = Money::from_minor(r.net, &repo.config().functional_currency);
            println!(
                "{:<12} {:>14} {:>14} {:>14}",
                r.account_id,
                d.format_decimal(),
                c.format_decimal(),
                n.format_decimal()
            );
        }
        let td = Money::from_minor(sum_d, &repo.config().functional_currency);
        let tc = Money::from_minor(sum_c, &repo.config().functional_currency);
        println!(
            "{:<12} {:>14} {:>14}",
            "TOTAL",
            td.format_decimal(),
            tc.format_decimal()
        );
    }
    Ok(())
}

pub(crate) fn cmd_ledger(
    workspace: &Path,
    json_out: bool,
    account: &str,
    book: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let rows = libro::account_ledger(&repo, book_id, account)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        println!("General Ledger — account '{account}' (book '{book_id}'):");
        for r in rows {
            println!(
                "  #{:<4} {} | {:<8} | {:<6} {:>10} | bal {:>10} | {}",
                r.seq_no,
                r.date,
                r.account,
                if r.side == Side::Debit {
                    "debit"
                } else {
                    "credit"
                },
                r.amount,
                r.running_balance,
                r.description
            );
        }
    }
    Ok(())
}

pub(crate) fn cmd_journal(
    workspace: &Path,
    json_out: bool,
    book: Option<&str>,
    period: Option<&str>,
) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or(&repo.config().default_book);
    let entries = repo.list_journal(book_id, period)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&entries)?);
    } else {
        println!("Official General Journal — '{book_id}':");
        for (seal, entry) in entries {
            println!(
                "Entry #{} ({}) | {} | hash {}...",
                seal.seq_no,
                entry.posting_date,
                entry.description,
                &seal.chain_hash[..12]
            );
            for l in entry.lines {
                let side = match l.side {
                    Side::Debit => "D",
                    Side::Credit => "C",
                };
                println!(
                    "    {side} {:<10} {:>12} {}",
                    l.account_id,
                    l.functional_amount.format_decimal(),
                    l.functional_amount.currency
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn cmd_close(
    workspace: &Path,
    json_out: bool,
    period: &str,
    book: Option<String>,
) -> Result<()> {
    let mut repo = LibroRepo::open(workspace)?;
    let book_id = book.unwrap_or_else(|| repo.config().default_book.clone());
    repo.close_period(&book_id, period)?;
    if json_out {
        println!(
            "{}",
            json!({"book": book_id, "closed_period": period, "status": "closed"})
        );
    } else {
        println!("Closed fiscal period '{period}' in book '{book_id}'.");
    }
    Ok(())
}

pub(crate) fn cmd_audit(workspace: &Path, json_out: bool, book: Option<String>) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let book_ids: Vec<String> = match book {
        Some(b) => vec![b],
        None => repo.config().books.keys().cloned().collect(),
    };
    let mut reports = Vec::new();
    let mut all_ok = true;
    for b in book_ids {
        let rep = repo.audit_book(&b)?;
        if !rep.valid {
            all_ok = false;
        }
        reports.push(rep);
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        for r in &reports {
            println!(
                "Audit '{}': {} ({} entries, HEAD {}...)",
                r.book_id,
                if r.valid { "VALID" } else { "CORRUPTED" },
                r.total_entries,
                &r.head_chain_hash[..12]
            );
            for e in &r.errors {
                println!("  - {e}");
            }
        }
    }
    if !all_ok {
        std::process::exit(1);
    }
    Ok(())
}

pub(crate) fn cmd_compact(workspace: &Path, name: &str) -> Result<()> {
    let repo = LibroRepo::open(workspace)?;
    let (pack_path, count) = repo.compact_batches(name)?;
    println!(
        "Compacted {count} binary batch segments into {}",
        pack_path.display()
    );
    Ok(())
}

pub(crate) fn cmd_rebuild_index(workspace: &Path) -> Result<()> {
    let mut repo = LibroRepo::open(workspace)?;
    let count = repo.rebuild_index()?;
    println!("Rebuilt redb index from CBOR segments ({count} sealed records indexed).");
    Ok(())
}
