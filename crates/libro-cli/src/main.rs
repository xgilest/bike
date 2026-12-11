mod mcp;

use anyhow::{Context, Result, bail};
use chrono::{NaiveDate, Utc};
use clap::{Parser, Subcommand};
use libro_core::{
    BookScope, EconomicEvent, EvidenceRef, JournalEntry, Money, PostingLine, Severity, Side,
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
        /// Functional currency (ISO-4217, e.g. EUR, USD)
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
    /// Propose a new journal entry (from a JSON file or stdin) and validate it immediately
    Add {
        /// Path to a JSON file describing the entry (reads from stdin if omitted)
        #[arg(short, long)]
        file: Option<PathBuf>,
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
            EntryAction::Add { file } => {
                let repo = LibroRepo::open(&workspace)?;
                let raw = if let Some(p) = file {
                    fs::read_to_string(&p)
                        .with_context(|| format!("Failed to read {}", p.display()))?
                } else {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                };
                let input: EntryInput =
                    serde_json::from_str(&raw).context("Invalid entry JSON payload")?;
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
                    let curr = l
                        .currency
                        .unwrap_or_else(|| repo.config.functional_currency.clone());
                    let orig = match (l.amount.as_deref(), l.amount_minor) {
                        (Some(dec), None) => Money::parse_decimal(dec, &curr, 2)?,
                        (None, Some(minor)) => Money::new(minor, &curr, 2),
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
                    let func = Money::new(
                        orig.minor_units,
                        &repo.config.functional_currency,
                        orig.scale,
                    );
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

                let draft = repo.save_draft("default", event, entry)?;
                let mut reports = Vec::new();
                for (book_id, cfg) in &repo.config.books {
                    if draft.entry.book_scope.applies_to(book_id) {
                        let pack = JurisdictionPack::load(&cfg.pack_id)?;
                        reports.push(pack.validate_entry(
                            &repo,
                            book_id,
                            &draft.event,
                            &draft.entry,
                            Some(&format!("draft:{}", draft.draft_id)),
                        )?);
                    }
                }

                let all_valid = reports.iter().all(|r| r.valid);
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "draft_id": draft.draft_id,
                            "valid": all_valid,
                            "validations": reports
                        }))?
                    );
                } else {
                    let short_id = &draft.draft_id.to_string()[..8];
                    println!("Draft recorded [{short_id}] — {}", draft.entry.description);
                    for r in &reports {
                        let status = if r.valid { "OK" } else { "ERROR" };
                        println!(
                            "  Book '{}' ({}): {status} ({} µs)",
                            r.book, r.pack, r.duration_us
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
                    if all_valid {
                        println!("Ready to approve with: libro approve {short_id}");
                    }
                }
            }
        },

        Commands::Pending => {
            let repo = LibroRepo::open(&workspace)?;
            let drafts = repo.list_drafts()?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&drafts)?);
            } else if drafts.is_empty() {
                println!("No pending entries awaiting approval.");
            } else {
                println!("Pending entries ({}):", drafts.len());
                for d in drafts {
                    let short = &d.draft_id.to_string()[..8];
                    let scope = match &d.entry.book_scope {
                        BookScope::Common => "all books".to_string(),
                        BookScope::Specific(b) => format!("book {b}"),
                    };
                    println!(
                        "  [{short}] {} | {} | {scope} ({} lines)",
                        d.entry.posting_date,
                        d.entry.description,
                        d.entry.lines.len()
                    );
                }
            }
        }

        Commands::Check => {
            let repo = LibroRepo::open(&workspace)?;
            let drafts = repo.list_drafts()?;
            let mut out = Vec::new();
            let mut any_error = false;
            let mut detailed = Vec::new();
            for d in &drafts {
                let mut reports = Vec::new();
                for (book_id, cfg) in &repo.config.books {
                    if d.entry.book_scope.applies_to(book_id) {
                        let pack = JurisdictionPack::load(&cfg.pack_id)?;
                        let rep = pack.validate_entry(
                            &repo,
                            book_id,
                            &d.event,
                            &d.entry,
                            Some(&format!("draft:{}", d.draft_id)),
                        )?;
                        if !rep.valid {
                            any_error = true;
                        }
                        reports.push(rep);
                    }
                }
                out.push(json!({
                    "draft_id": d.draft_id,
                    "description": d.entry.description,
                    "validations": reports
                }));
                detailed.push((d, reports));
            }

            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": !any_error,
                        "checked": drafts.len(),
                        "results": out
                    }))?
                );
            } else if drafts.is_empty() {
                println!("No pending entries to validate.");
            } else {
                for (d, reports) in &detailed {
                    let short_id = &d.draft_id.to_string()[..8];
                    println!("Draft [{short_id}] — {}", d.entry.description);
                    for r in reports {
                        let status = if r.valid { "OK" } else { "ERROR" };
                        println!(
                            "  Book '{}' ({}): {status} ({} µs)",
                            r.book, r.pack, r.duration_us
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
                println!(
                    "Validated {} pending entries: {}",
                    drafts.len(),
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
            let drafts = if all {
                repo.list_drafts()?
            } else if let Some(prefix) = id {
                vec![repo.get_draft(&prefix)?]
            } else {
                bail!("Specify a draft ID (`libro discard <id>`) or pass `--all`.");
            };

            let mut discarded_ids = Vec::new();
            for d in drafts {
                repo.remove_draft(d.draft_id)?;
                discarded_ids.push(d.draft_id);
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
                    println!("Discarded draft [{}].", &id.to_string()[..8]);
                }
            }
        }

        Commands::Approve { id, all, book } => {
            let repo = LibroRepo::open(&workspace)?;
            let drafts = if all {
                repo.list_drafts()?
            } else if let Some(prefix) = id {
                vec![repo.get_draft(&prefix)?]
            } else {
                bail!("Specify a draft ID (`libro approve <id>`) or pass `--all`.");
            };

            for d in &drafts {
                for (book_id, cfg) in &repo.config.books {
                    if let Some(target) = book.as_deref()
                        && target != book_id
                    {
                        continue;
                    }
                    if d.entry.book_scope.applies_to(book_id) {
                        let pack = JurisdictionPack::load(&cfg.pack_id)?;
                        let rep = pack.validate_entry(
                            &repo,
                            book_id,
                            &d.event,
                            &d.entry,
                            Some(&format!("draft:{}", d.draft_id)),
                        )?;
                        if !rep.valid {
                            bail!(
                                "Draft {} failed validation for book '{book_id}'. Run `libro check` for details.",
                                &d.draft_id.to_string()[..8]
                            );
                        }
                    }
                }
            }
            let all_seals = repo.seal_drafts(&drafts, book.as_deref())?;

            if cli.json {
                println!("{}", serde_json::to_string_pretty(&all_seals)?);
            } else {
                for s in &all_seals {
                    println!(
                        "Posted entry #{} in '{}' ({}) — hash {}...",
                        s.seq_no,
                        s.book_id,
                        s.fiscal_year,
                        &s.chain_hash[..12]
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
                    let d = Money::new(r.debit, &repo.config.functional_currency, 2);
                    let c = Money::new(r.credit, &repo.config.functional_currency, 2);
                    let n = Money::new(r.net, &repo.config.functional_currency, 2);
                    println!(
                        "{:<12} {:>14} {:>14} {:>14}",
                        r.account_id,
                        d.format_decimal(),
                        c.format_decimal(),
                        n.format_decimal()
                    );
                }
                let td = Money::new(sum_d, &repo.config.functional_currency, 2);
                let tc = Money::new(sum_c, &repo.config.functional_currency, 2);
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
                            "running_balance": Money::new(running, &repo.config.functional_currency, 2).format_decimal()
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
