mod commands;
mod mcp;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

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
        /// Fiscal year start month (1=Jan, 4=Apr, 7=Jul, 10=Oct)
        #[arg(long, default_value_t = 1)]
        fiscal_start_month: u8,
        /// Use quarterly operating periods (Q1..Q4) instead of monthly (01..12)
        #[arg(long)]
        quarterly: bool,
        /// Additional parallel books as `<book>:<pack>` (e.g. `--book ifrs:ifrs-core`)
        #[arg(long = "book")]
        extra_books: Vec<String>,
    },

    /// Search registered accounts in the repository's Master Data catalog
    Accounts {
        /// Filter by account code prefix or name (e.g. 472, VAT, 629)
        query: Option<String>,
        /// Book ID to inspect
        #[arg(long)]
        book: Option<String>,
    },

    /// Manage Chart of Accounts Master Data
    Account {
        #[command(subcommand)]
        action: AccountAction,
    },

    /// Manage Counterparties Master Data (customers, suppliers, employees, banks)
    Counterparty {
        #[command(subcommand)]
        action: CounterpartyAction,
    },

    /// Manage Analytical Dimensions Master Data (cost centers, projects)
    Dimension {
        #[command(subcommand)]
        action: DimensionAction,
    },

    /// List registered tax codes in a book's Tax Plan
    Taxes {
        /// Filter by tax code, name, or regime
        query: Option<String>,
        /// Book ID to inspect
        #[arg(long)]
        book: Option<String>,
    },

    /// Manage Tax Plan Master Data (VAT, GST, sales tax, withholdings)
    Tax {
        #[command(subcommand)]
        action: TaxAction,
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
        /// Batch ID (or unique prefix) to discard
        id: Option<String>,
        /// Discard all pending drafts
        #[arg(long)]
        all: bool,
    },

    /// Approve and cryptographically seal pending entries into the official General Ledger
    Approve {
        /// Batch ID (or unique prefix) to approve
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
        /// Fiscal year of the original numbered entry
        #[arg(long, alias = "year")]
        fiscal_year: u16,
        /// Book containing the entry
        #[arg(long)]
        book: Option<String>,
        /// Reason for the reversal
        #[arg(long)]
        reason: Option<String>,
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
enum AccountAction {
    /// Register a new account or subaccount in a book's Chart of Accounts
    Add {
        code: String,
        name: String,
        #[arg(long, default_value = "expense")]
        kind: String,
        #[arg(long)]
        book: Option<String>,
        #[arg(long)]
        header: bool,
        #[arg(long)]
        requires_counterparty: bool,
    },
}

#[derive(Subcommand)]
enum CounterpartyAction {
    /// Register a new counterparty (customer, supplier, employee, bank, tax authority)
    Add {
        legal_name: String,
        #[arg(long)]
        tax_id: Option<String>,
        #[arg(long, default_value = "supplier")]
        role: String,
    },
    /// List registered counterparties
    List,
}

#[derive(Subcommand)]
enum DimensionAction {
    /// Register a valid analytical dimension value (e.g. `cost_center` ENG)
    Add {
        key: String,
        value: String,
        #[arg(long)]
        label: Option<String>,
    },
    /// List registered analytical dimensions
    List,
}

#[derive(Subcommand)]
enum TaxAction {
    /// Register a tax code in a book's Tax Plan (e.g. `libro tax add US-CA "CA Sales Tax" --rate 0.0725 --regime sales_tax`)
    Add {
        code: String,
        name: String,
        /// Exact decimal rate (e.g. "0.21" for 21%, "0.0725" for 7.25%)
        #[arg(long)]
        rate: String,
        /// Jurisdiction-defined regime identifier (e.g. `general`, `exempt`, `reverse_charge`, `sales_tax`)
        #[arg(long, default_value = "general")]
        regime: String,
        /// Optional ledger account prefix associated with this tax (e.g. 472, 4751)
        #[arg(long)]
        account_prefix: Option<String>,
        /// Target book ID (defaults to repo default book)
        #[arg(long)]
        book: Option<String>,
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
            fiscal_start_month,
            quarterly,
            extra_books,
        } => commands::cmd_init(
            &workspace,
            cli.json,
            entity,
            standard,
            &currency,
            fiscal_start_month,
            quarterly,
            extra_books,
        ),
        Commands::Accounts { query, book } => {
            commands::cmd_accounts(&workspace, cli.json, query.as_deref(), book.as_deref())
        }
        Commands::Account { action } => match action {
            AccountAction::Add {
                code,
                name,
                kind,
                book,
                header,
                requires_counterparty,
            } => commands::cmd_account_add(
                &workspace,
                cli.json,
                code,
                name,
                &kind,
                book.as_deref(),
                header,
                requires_counterparty,
            ),
        },
        Commands::Counterparty { action } => match action {
            CounterpartyAction::Add {
                legal_name,
                tax_id,
                role,
            } => commands::cmd_counterparty_add(&workspace, cli.json, legal_name, tax_id, &role),
            CounterpartyAction::List => commands::cmd_counterparty_list(&workspace, cli.json),
        },
        Commands::Dimension { action } => match action {
            DimensionAction::Add { key, value, label } => {
                commands::cmd_dimension_add(&workspace, cli.json, key, value, label)
            }
            DimensionAction::List => commands::cmd_dimension_list(&workspace, cli.json),
        },
        Commands::Taxes { query, book } => {
            commands::cmd_taxes(&workspace, cli.json, query.as_deref(), book.as_deref())
        }
        Commands::Tax { action } => match action {
            TaxAction::Add {
                code,
                name,
                rate,
                regime,
                account_prefix,
                book,
            } => commands::cmd_tax_add(
                &workspace,
                cli.json,
                code,
                name,
                &rate,
                regime,
                account_prefix,
                book.as_deref(),
            ),
        },
        Commands::Entry { action } => match action {
            EntryAction::Add { file, batch } => {
                commands::cmd_entry_add(&workspace, cli.json, file, batch)
            }
        },
        Commands::Pending => commands::cmd_pending(&workspace, cli.json),
        Commands::Check => commands::cmd_check(&workspace, cli.json),
        Commands::Discard { id, all } => {
            commands::cmd_discard(&workspace, cli.json, id.as_deref(), all)
        }
        Commands::Approve { id, all, book } => {
            commands::cmd_approve(&workspace, cli.json, id.as_deref(), all, book.as_deref())
        }
        Commands::Reverse {
            seq_no,
            fiscal_year,
            book,
            reason,
        } => commands::cmd_reverse(
            &workspace,
            cli.json,
            seq_no,
            fiscal_year,
            book.as_deref(),
            reason,
        ),
        Commands::Balance { book, period } => {
            commands::cmd_balance(&workspace, cli.json, book.as_deref(), period.as_deref())
        }
        Commands::Ledger { account, book } => {
            commands::cmd_ledger(&workspace, cli.json, &account, book.as_deref())
        }
        Commands::Journal { book, period } => {
            commands::cmd_journal(&workspace, cli.json, book.as_deref(), period.as_deref())
        }
        Commands::Close { period, book } => {
            commands::cmd_close(&workspace, cli.json, &period, book)
        }
        Commands::Audit { book } => commands::cmd_audit(&workspace, cli.json, book),
        Commands::Mcp => mcp::serve_stdio(&workspace),
        Commands::Advanced { action } => match action {
            AdvancedAction::Compact { name } => commands::cmd_compact(&workspace, &name),
            AdvancedAction::RebuildIndex => commands::cmd_rebuild_index(&workspace),
        },
    }
}
