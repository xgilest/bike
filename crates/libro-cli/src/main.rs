mod mcp;

use anyhow::{Context, Result, bail};
use chrono::{NaiveDate, Utc};
use clap::{Parser, Subcommand};
use libro_core::{
    BookScope, Currency, EconomicEvent, EvidenceRef, JournalEntry, Money, PostingLine, Severity,
    Side,
};
use libro_rules::JurisdictionPack;
use libro_storage::LibroRepo;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "libro",
    version,
    about = "Libro Book Keeping Engine — Distributed accounting repository, System of Record, and regulatory validator"
)]
struct Cli {
    /// Repository directory (defaults to current working directory)
    #[arg(short = 'C', long, global = true)]
    dir: Option<PathBuf>,

    /// Emit deterministic JSON output (ideal for AI agents and automation)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a new accounting repository in the target directory
    Init {
        /// Legal entity or company name
        #[arg(long, default_value = "My Company")]
        entity: String,
        /// Primary accounting standard pack (e.g. es-pgc-2026 or ifrs-core)
        #[arg(long, default_value = "es-pgc-2026")]
        standard: String,
        /// Functional currency (ISO code, name, or unambiguous symbol: e.g. EUR, euro, €, JPY, yen)
        #[arg(long, default_value = "EUR")]
        currency: String,
        /// Additional parallel books as `<book>:<pack>` (e.g. `--book ifrs:ifrs-core`)
        #[arg(long = "book")]
        extra_books: Vec<String>,
    },

    /// Search the active Chart of Accounts
    Accounts {
        /// Filter by account code prefix or name (e.g. 472, VAT, 629)
        query: Option<String>,
        /// Book ID to inspect
        #[arg(long)]
        book: Option<String>,
    },

    /// Manage accounting journal entries
    Entry {
        #[command(subcommand)]
        action: EntryAction,
    },

    /// List pending draft entries awaiting approval
    Pending,

    /// Validate all pending entries against active regulatory standards
    Check,

    /// Discard pending draft entries without posting them to the official ledger
    Discard {
        /// Draft ID (or unique prefix) to discard
        id: Option<String>,
        /// Discard all pending drafts
        #[arg(long)]
        all: bool,
    },

    /// Approve and cryptographically seal pending entries into the official General Ledger
    Approve {
        /// Draft ID (or unique prefix) to approve
        id: Option<String>,
        /// Approve all valid pending drafts
        #[arg(long)]
        all: bool,
        /// Restrict approval to a single book
        #[arg(long)]
        book: Option<String>,
    },

    /// Reverse a sealed official entry by generating a legal reversing entry
    Reverse {
        /// Sequential number of the official entry to reverse
        seq_no: u64,
        /// Book containing the entry
        #[arg(long)]
        book: Option<String>,
        /// Reason for the reversal
        #[arg(long, default_value = "Statutory reversing entry")]
        reason: String,
    },

    /// Display the Trial Balance
    Balance {
        #[arg(long)]
        book: Option<String>,
        /// Optional cutoff period (YYYY-MM)
        #[arg(long)]
        period: Option<String>,
    },

    /// Display the General Ledger extract for an account (or account prefix)
    Ledger {
        /// Account code or prefix (e.g. 430 or 6290001)
        account: String,
        #[arg(long)]
        book: Option<String>,
    },

    /// Display the official numbered General Journal
    Journal {
        #[arg(long)]
        book: Option<String>,
        #[arg(long)]
        period: Option<String>,
    },

    /// Close a fiscal period (prevents further postings to that month)
    Close {
        /// Fiscal period in YYYY-MM format
        period: String,
        #[arg(long)]
        book: Option<String>,
    },

    /// Audit full statutory and cryptographic integrity of the General Ledger
    Audit {
        #[arg(long)]
        book: Option<String>,
    },

    /// Start the native MCP server over stdio for AI agents
    Mcp,

    /// Low-level maintenance and internal storage inspection commands
    Advanced {
        #[command(subcommand)]
        action: AdvancedAction,
    },
}

#[derive(Subcommand)]
enum EntryAction {
    /// Propose one entry or a batch of entries (single JSON object, JSON array, or `{label, entries}`)
    Add {
        /// Path to a JSON file describing the entry or batch (reads from stdin if omitted)
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Optional human-readable batch label (e.g. "March 2026 Payroll")
        #[arg(long)]
        batch: Option<String>,
    },
}

#[derive(Subcommand)]
enum AdvancedAction {
    /// Compact immutable binary batch segments into a single .pack archive
    Compact {
        /// Archive name (e.g. 2026-Q1)
        name: String,
    },
    /// Rebuild the local redb index from scratch using immutable CBOR segments
    RebuildIndex,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EntryPayload {
    BatchObject {
        label: Option<String>,
        entries: Vec<EntryInput>,
    },
    Array(Vec<EntryInput>),
    Single(EntryInput),
}

#[derive(Deserialize)]
struct EntryInput {
    date: String,
    description: String,
    #[serde(default)]
    book: Option<String>,
    #[serde(default)]
    counterparty_id: Option<String>,
    #[serde(default)]
    evidence_hash: Option<String>,
    lines: Vec<LineInput>,
}

#[derive(Deserialize)]
struct LineInput {
    account: String,
    side: Side,
    /// Exact decimal string (e.g. `"100.50"`). Mutually exclusive with `amount_minor`.
    #[serde(default)]
    amount: Option<String>,
    /// Integer minor units (e.g. `10050` for 100.50 EUR). Mutually exclusive with `amount`.
    #[serde(default)]
    amount_minor: Option<i128>,
    #[serde(default)]
    currency: Option<String>,
    #[serde(default)]
    tax_code: Option<String>,
    #[serde(default)]
    dimensions: BTreeMap<String, String>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let workspace = match cli.dir {
        Some(p) => p,
        None => std::env::current_dir()?,
    };

    match cli.command {
        Commands::Init {
            entity,
            standard,
            currency,
            extra_books,
        } => {
            let _ = JurisdictionPack::load(&standard)?;
            let primary_book_id = if standard.starts_with("es-pgc") {
                "pgc-es".to_string()
            } else {
                standard.clone()
            };
            let mut books = vec![(primary_book_id, standard)];
            for item in extra_books {
                let (b_id, p_id) = item
                    .split_once(':')
                    .context("Use --book <book_id>:<pack_id> format (e.g. ifrs:ifrs-core)")?;
                let _ = JurisdictionPack::load(p_id)?;
                books.push((b_id.to_string(), p_id.to_string()));
            }

            let repo = LibroRepo::init(&workspace, entity, &currency, books)?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&repo.config)?);
            } else {
                println!(
                    "Initialized accounting repository for '{}' ({}) at {}",
                    repo.config.entity_name,
                    repo.config.functional_currency,
                    repo.root.display()
                );
                for b in repo.config.books.values() {
                    println!("  - Book '{}': standard {}", b.book_id, b.pack_id);
                }
            }
        }

        Commands::Accounts { query, book } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_id = book.as_deref().unwrap_or(&repo.config.default_book);
            let cfg = repo
                .config
                .books
                .get(book_id)
                .with_context(|| format!("Book '{book_id}' is not configured"))?;
            let pack = JurisdictionPack::load(&cfg.pack_id)?;
            let results = pack.search_accounts(query.as_deref().unwrap_or(""));

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                println!("Chart of Accounts — {} (book '{book_id}'):", pack.spec.name);
                for a in results {
                    println!("  {:<8} {:<10} {}", a.code, a.kind, a.name);
                }
            }
        }

        Commands::Entry { action } => match action {
            EntryAction::Add { file, batch } => {
                let repo = LibroRepo::open(&workspace)?;
                let raw = if let Some(p) = file {
                    fs::read_to_string(&p)
                        .with_context(|| format!("Failed to read {}", p.display()))?
                } else {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                };
                let payload: EntryPayload =
                    serde_json::from_str(&raw).context("Invalid entry or batch JSON payload")?;
                let (payload_label, raw_entries) = match payload {
                    EntryPayload::BatchObject { label, entries } => (label, entries),
                    EntryPayload::Array(entries) => (None, entries),
                    EntryPayload::Single(one) => (None, vec![one]),
                };
                if raw_entries.is_empty() {
                    bail!("Entry batch cannot be empty.");
                }
                let final_label = batch.or(payload_label);

                let mut pairs = Vec::with_capacity(raw_entries.len());
                for input in raw_entries {
                    pairs.push(parse_entry_input(input, &repo.config.functional_currency)?);
                }

                let draft_batch = repo.save_draft_batch("default", final_label, pairs)?;
                let packs = load_repo_packs(&repo)?;
                let mut all_valid = true;
                let mut entry_reports = Vec::with_capacity(draft_batch.entries.len());

                for item in &draft_batch.entries {
                    let mut reports = Vec::new();
                    for (book_id, pack) in &packs {
                        if item.entry.book_scope.applies_to(book_id) {
                            let rep = pack.validate_entry(
                                &repo,
                                book_id,
                                &item.event,
                                &item.entry,
                                Some(&format!("draft:{}", item.entry_id)),
                            )?;
                            if !rep.valid {
                                all_valid = false;
                            }
                            reports.push(rep);
                        }
                    }
                    entry_reports.push((item, reports));
                }

                if cli.json {
                    let results: Vec<_> = entry_reports
                        .iter()
                        .map(|(item, reps)| {
                            json!({
                                "entry_id": item.entry_id,
                                "description": item.entry.description,
                                "valid": reps.iter().all(|r| r.valid),
                                "validations": reps
                            })
                        })
                        .collect();
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "batch_id": draft_batch.batch_id,
                            "label": draft_batch.label,
                            "count": draft_batch.entries.len(),
                            "valid": all_valid,
                            "entries": results
                        }))?
                    );
                } else {
                    let short_id = &draft_batch.batch_id.to_string()[..8];
                    let title = draft_batch.label.as_deref().unwrap_or_else(|| {
                        draft_batch
                            .entries
                            .first()
                            .map_or("Batch", |e| e.entry.description.as_str())
                    });
                    println!(
                        "Draft batch recorded [{short_id}] — {title} ({} {})",
                        draft_batch.entries.len(),
                        if draft_batch.entries.len() == 1 {
                            "entry"
                        } else {
                            "entries"
                        }
                    );
                    let mut error_entries = 0usize;
                    let mut total_us = 0u128;
                    for (item, reps) in &entry_reports {
                        let entry_ok = reps.iter().all(|r| r.valid);
                        if !entry_ok {
                            error_entries += 1;
                        }
                        for r in reps {
                            total_us += r.duration_us;
                            if !r.valid
                                || !r.diagnostics.is_empty()
                                || draft_batch.entries.len() == 1
                            {
                                let status = if r.valid { "OK" } else { "ERROR" };
                                println!(
                                    "  [{}] Book '{}' ({}): {status} ({} µs)",
                                    item.entry.description, r.book, r.pack, r.duration_us
                                );
                                for d in &r.diagnostics {
                                    let tag = match d.severity {
                                        Severity::Error => "ERROR",
                                        Severity::Warning => "WARN",
                                        Severity::Info => "INFO",
                                    };
                                    println!("    [{tag} {}] {}", d.rule_id, d.message);
                                    if let Some(hint) = &d.hint {
                                        println!("      Hint: {hint}");
                                    }
                                }
                            }
                        }
                    }
                    if all_valid {
                        println!(
                            "All {} entries valid ({total_us} µs total). Ready to approve with: libro approve {short_id}",
                            draft_batch.entries.len()
                        );
                    } else {
                        println!(
                            "{error_entries} of {} entries have regulatory errors.",
                            draft_batch.entries.len()
                        );
                    }
                }
            }
        },

        Commands::Pending => {
            let repo = LibroRepo::open(&workspace)?;
            let batches = repo.list_drafts()?;
            if cli.json {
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
        }

        Commands::Check => {
            let repo = LibroRepo::open(&workspace)?;
            let batches = repo.list_drafts()?;
            let packs = load_repo_packs(&repo)?;
            let mut out = Vec::new();
            let mut any_error = false;
            let mut total_entries = 0usize;
            let mut detailed = Vec::new();

            for b in &batches {
                let mut batch_entry_results = Vec::new();
                for item in &b.entries {
                    total_entries += 1;
                    let mut reports = Vec::new();
                    for (book_id, pack) in &packs {
                        if item.entry.book_scope.applies_to(book_id) {
                            let rep = pack.validate_entry(
                                &repo,
                                book_id,
                                &item.event,
                                &item.entry,
                                Some(&format!("draft:{}", item.entry_id)),
                            )?;
                            if !rep.valid {
                                any_error = true;
                            }
                            reports.push(rep);
                        }
                    }
                    batch_entry_results.push((item, reports));
                }
                let entries_json: Vec<_> = batch_entry_results
                    .iter()
                    .map(|(item, reps)| {
                        json!({
                            "entry_id": item.entry_id,
                            "description": item.entry.description,
                            "validations": reps
                        })
                    })
                    .collect();
                out.push(json!({
                    "batch_id": b.batch_id,
                    "label": b.label,
                    "count": b.entries.len(),
                    "entries": entries_json
                }));
                detailed.push((b, batch_entry_results));
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": !any_error,
                        "checked_batches": batches.len(),
                        "checked_entries": total_entries,
                        "results": out
                    }))?
                );
            } else if batches.is_empty() {
                println!("No pending entries to validate.");
            } else {
                for (b, entry_results) in &detailed {
                    let short_id = &b.batch_id.to_string()[..8];
                    let title = b.label.as_deref().unwrap_or_else(|| {
                        b.entries
                            .first()
                            .map_or("Batch", |e| e.entry.description.as_str())
                    });
                    println!("Batch [{short_id}] — {title} ({} entries)", b.entries.len());
                    for (item, reps) in entry_results {
                        for r in reps {
                            if !r.valid || !r.diagnostics.is_empty() || b.entries.len() == 1 {
                                let status = if r.valid { "OK" } else { "ERROR" };
                                println!(
                                    "  [{}] Book '{}' ({}): {status} ({} µs)",
                                    item.entry.description, r.book, r.pack, r.duration_us
                                );
                                for diag in &r.diagnostics {
                                    let tag = match diag.severity {
                                        Severity::Error => "ERROR",
                                        Severity::Warning => "WARN",
                                        Severity::Info => "INFO",
                                    };
                                    println!("    [{tag} {}] {}", diag.rule_id, diag.message);
                                    if let Some(hint) = &diag.hint {
                                        println!("      Hint: {hint}");
                                    }
                                }
                            }
                        }
                    }
                }
                println!(
                    "Validated {total_entries} pending entries across {} batches: {}",
                    batches.len(),
                    if any_error {
                        "REGULATORY ERRORS FOUND"
                    } else {
                        "ALL VALID"
                    }
                );
            }
            if any_error {
                std::process::exit(1);
            }
        }

        Commands::Discard { id, all } => {
            let repo = LibroRepo::open(&workspace)?;
            let batches = if all {
                repo.list_drafts()?
            } else if let Some(prefix) = id {
                vec![repo.get_draft(&prefix)?]
            } else {
                bail!("Specify a batch ID (`libro discard <id>`) or pass `--all`.");
            };

            let mut discarded_ids = Vec::new();
            for b in batches {
                repo.remove_draft(b.batch_id)?;
                discarded_ids.push(b.batch_id);
            }

            if cli.json {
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
        }

        Commands::Approve { id, all, book } => {
            let repo = LibroRepo::open(&workspace)?;
            let batches = if all {
                repo.list_drafts()?
            } else if let Some(prefix) = id {
                vec![repo.get_draft(&prefix)?]
            } else {
                bail!("Specify a batch ID (`libro approve <id>`) or pass `--all`.");
            };

            let packs = load_repo_packs(&repo)?;
            for b in &batches {
                for item in &b.entries {
                    for (book_id, pack) in &packs {
                        if let Some(target) = book.as_deref()
                            && target != book_id
                        {
                            continue;
                        }
                        if item.entry.book_scope.applies_to(book_id) {
                            let rep = pack.validate_entry(
                                &repo,
                                book_id,
                                &item.event,
                                &item.entry,
                                Some(&format!("draft:{}", item.entry_id)),
                            )?;
                            if !rep.valid {
                                bail!(
                                    "Batch {} entry '{}' failed validation for book '{book_id}'. Run `libro check` for details.",
                                    &b.batch_id.to_string()[..8],
                                    item.entry.description
                                );
                            }
                        }
                    }
                }
            }
            let all_seals = repo.seal_drafts(&batches, book.as_deref())?;

            if cli.json {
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
        }

        Commands::Reverse {
            seq_no,
            book,
            reason,
        } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_id = book.as_deref().unwrap_or(&repo.config.default_book);
            let (orig_seal, orig_entry, orig_event) = repo.get_sealed_by_seq(book_id, seq_no)?;
            let today = Utc::now().date_naive();
            let rev_entry = orig_entry.build_reversal(orig_seal.entry_hash, today, reason);
            let draft = repo.save_draft("reversal", orig_event, rev_entry)?;
            let seals = repo.seal_draft(&draft, Some(book_id))?;

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&seals)?);
            } else if let Some(s) = seals.first() {
                println!(
                    "Reversed entry #{seq_no} in '{book_id}' via reversing entry #{} (hash {}...)",
                    s.seq_no,
                    &s.chain_hash[..12]
                );
            }
        }

        Commands::Balance { book, period } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_id = book.as_deref().unwrap_or(&repo.config.default_book);
            let rows = repo.trial_balance(book_id, period.as_deref())?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                println!(
                    "Trial Balance — book '{book_id}' ({}):",
                    repo.config.functional_currency
                );
                println!(
                    "{:<12} {:>14} {:>14} {:>14}",
                    "Account", "Debit", "Credit", "Balance"
                );
                let mut sum_d = 0i128;
                let mut sum_c = 0i128;
                for r in &rows {
                    sum_d += r.debit;
                    sum_c += r.credit;
                    let d = Money::from_minor(r.debit, &repo.config.functional_currency);
                    let c = Money::from_minor(r.credit, &repo.config.functional_currency);
                    let n = Money::from_minor(r.net, &repo.config.functional_currency);
                    println!(
                        "{:<12} {:>14} {:>14} {:>14}",
                        r.account_id,
                        d.format_decimal(),
                        c.format_decimal(),
                        n.format_decimal()
                    );
                }
                let td = Money::from_minor(sum_d, &repo.config.functional_currency);
                let tc = Money::from_minor(sum_c, &repo.config.functional_currency);
                println!(
                    "{:<12} {:>14} {:>14}",
                    "TOTAL",
                    td.format_decimal(),
                    tc.format_decimal()
                );
            }
        }

        Commands::Ledger { account, book } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_id = book.as_deref().unwrap_or(&repo.config.default_book);
            let journal = repo.list_journal(book_id, None)?;
            let mut rows = Vec::new();
            let mut running = 0i128;
            for (seal, entry) in journal {
                for line in entry.lines {
                    if line.account_id.starts_with(&account) {
                        match line.side {
                            Side::Debit => running += line.functional_amount.minor_units,
                            Side::Credit => running -= line.functional_amount.minor_units,
                        }
                        rows.push(json!({
                            "seq_no": seal.seq_no,
                            "date": entry.posting_date,
                            "account": line.account_id,
                            "description": entry.description,
                            "side": line.side,
                            "amount": line.functional_amount.format_decimal(),
                            "running_balance": Money::from_minor(running, &repo.config.functional_currency).format_decimal()
                        }));
                    }
                }
            }
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else {
                println!("General Ledger — account '{account}' (book '{book_id}'):");
                for r in rows {
                    println!(
                        "  #{:<4} {} | {:<8} | {:<6} {:>10} | bal {:>10} | {}",
                        r["seq_no"],
                        r["date"].as_str().unwrap_or(""),
                        r["account"].as_str().unwrap_or(""),
                        r["side"].as_str().unwrap_or(""),
                        r["amount"].as_str().unwrap_or(""),
                        r["running_balance"].as_str().unwrap_or(""),
                        r["description"].as_str().unwrap_or("")
                    );
                }
            }
        }

        Commands::Journal { book, period } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_id = book.as_deref().unwrap_or(&repo.config.default_book);
            let entries = repo.list_journal(book_id, period.as_deref())?;
            if cli.json {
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
        }

        Commands::Close { period, book } => {
            let mut repo = LibroRepo::open(&workspace)?;
            let book_id = book
                .clone()
                .unwrap_or_else(|| repo.config.default_book.clone());
            repo.close_period(&book_id, &period)?;
            if cli.json {
                println!(
                    "{}",
                    json!({"book": book_id, "closed_period": period, "status": "closed"})
                );
            } else {
                println!("Closed fiscal period '{period}' in book '{book_id}'.");
            }
        }

        Commands::Audit { book } => {
            let repo = LibroRepo::open(&workspace)?;
            let book_ids: Vec<String> = match book {
                Some(b) => vec![b],
                None => repo.config.books.keys().cloned().collect(),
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
            if cli.json {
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
        }

        Commands::Mcp => {
            mcp::serve_stdio(&workspace)?;
        }

        Commands::Advanced { action } => match action {
            AdvancedAction::Compact { name } => {
                let repo = LibroRepo::open(&workspace)?;
                let (pack_path, count) = repo.compact_batches(&name)?;
                println!(
                    "Compacted {count} binary batch segments into {}",
                    pack_path.display()
                );
            }
            AdvancedAction::RebuildIndex => {
                let mut repo = LibroRepo::open(&workspace)?;
                let count = repo.rebuild_index()?;
                println!("Rebuilt redb index from CBOR segments ({count} sealed records indexed).");
            }
        },
    }

    Ok(())
}

fn load_repo_packs(repo: &LibroRepo) -> Result<Vec<(String, JurisdictionPack)>> {
    let mut packs = Vec::with_capacity(repo.config.books.len());
    for (book_id, cfg) in &repo.config.books {
        packs.push((book_id.clone(), JurisdictionPack::load(&cfg.pack_id)?));
    }
    Ok(packs)
}

fn parse_entry_input(
    input: EntryInput,
    functional_currency: &Currency,
) -> Result<(EconomicEvent, JournalEntry)> {
    let date = NaiveDate::parse_from_str(&input.date, "%Y-%m-%d")
        .context("Invalid date format (expected YYYY-MM-DD)")?;

    let mut evidence = Vec::new();
    if let Some(h) = input.evidence_hash {
        evidence.push(EvidenceRef {
            hash: h,
            uri: None,
            kind: Some("document".into()),
        });
    }

    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        occurred_at: date,
        description: input.description.clone(),
        evidence,
        counterparty_id: input.counterparty_id,
        metadata: BTreeMap::new(),
    };

    let mut lines = Vec::with_capacity(input.lines.len());
    for l in input.lines {
        let line_currency = match l.currency.as_deref() {
            Some(c) => Currency::resolve(c)?,
            None => functional_currency.clone(),
        };
        let orig = match (l.amount.as_deref(), l.amount_minor) {
            (Some(dec), None) => Money::from_decimal(dec, &line_currency)?,
            (None, Some(minor)) => Money::from_minor(minor, &line_currency),
            (Some(_), Some(_)) => {
                bail!(
                    "Line for account '{}' cannot set both 'amount' and 'amount_minor'",
                    l.account
                );
            }
            (None, None) => {
                bail!(
                    "Line for account '{}' must specify either 'amount' (e.g. \"100.50\") or 'amount_minor'",
                    l.account
                );
            }
        };
        let func = Money::from_minor(orig.minor_units, functional_currency);
        lines.push(PostingLine {
            account_id: l.account,
            side: l.side,
            original_amount: orig,
            functional_amount: func,
            fx_rate: None,
            dimensions: l.dimensions,
            tax_code: l.tax_code,
        });
    }

    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: match input.book {
            Some(b) => BookScope::Specific(b),
            None => BookScope::Common,
        },
        posting_date: date,
        fiscal_period: date.format("%Y-%m").to_string(),
        description: input.description,
        reverses: None,
        lines,
    };

    Ok((event, entry))
}
