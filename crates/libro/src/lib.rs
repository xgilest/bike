//! Shared accounting operations for applications, CLI commands and MCP tools.
mod input;
mod reports;
pub use input::{
    EntryInput, EntryPayload, FxRateInput, LineInput, OpenItemInput, TaxDetailInput,
    parse_entry_input,
};
pub use libro_core;
use libro_core::{DraftBatch, SealRecord};
pub use libro_storage::{LibroRepo, StorageError};
pub use reports::{
    BatchReport, EntryReport, LedgerLine, account_ledger, balance_totals, check, propose,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Core(#[from] libro_core::CoreError),
    #[error("Invalid posting date (expected YYYY-MM-DD): {0}")]
    Date(chrono::ParseError),
    #[error("{0}")]
    Input(String),
}

/// Select pending batches by unique prefix, or all pending work when omitted.
pub fn select(repo: &LibroRepo, id: Option<&str>) -> Result<Vec<DraftBatch>, StorageError> {
    match id {
        Some(id) => Ok(vec![repo.get_draft(id)?]),
        None => repo.list_drafts(),
    }
}

/// Approve the selection after checking every applicable book under the publication lock.
pub fn approve(
    repo: &LibroRepo,
    id: Option<&str>,
    book: Option<&str>,
) -> Result<Vec<SealRecord>, StorageError> {
    repo.seal_drafts(&select(repo, id)?, book)
}

/// Discard the selected drafts without changing the official books.
pub fn discard(repo: &LibroRepo, id: Option<&str>) -> Result<Vec<uuid::Uuid>, StorageError> {
    select(repo, id)?
        .into_iter()
        .map(|b| {
            repo.remove_draft(b.batch_id)?;
            Ok(b.batch_id)
        })
        .collect()
}

/// Reverse one annual sequence in the selected book. The posting date defaults to today in UTC.
pub fn reverse(
    repo: &LibroRepo,
    book: Option<&str>,
    fiscal_year: u16,
    seq_no: u64,
    date: Option<chrono::NaiveDate>,
    reason: Option<String>,
) -> Result<Vec<SealRecord>, StorageError> {
    repo.reverse(
        book.unwrap_or(&repo.config().default_book),
        fiscal_year,
        seq_no,
        date.unwrap_or_else(|| chrono::Utc::now().date_naive()),
        reason.unwrap_or_else(|| "Statutory reversing entry".into()),
    )
}

/// Initialize the primary book and optional parallel reporting books with default calendar.
pub fn initialize(
    workspace: &std::path::Path,
    entity: String,
    standard: String,
    currency: &str,
    additional: Vec<(String, String)>,
) -> Result<LibroRepo, StorageError> {
    initialize_with_calendar(
        workspace,
        entity,
        standard,
        currency,
        libro_core::FiscalCalendar::default(),
        additional,
    )
}

/// Initialize the primary book and optional parallel reporting books with a custom `FiscalCalendar`.
pub fn initialize_with_calendar(
    workspace: &std::path::Path,
    entity: String,
    standard: String,
    currency: &str,
    calendar: libro_core::FiscalCalendar,
    additional: Vec<(String, String)>,
) -> Result<LibroRepo, StorageError> {
    let primary = if standard.starts_with("es-pgc") {
        "pgc-es".to_owned()
    } else {
        standard.clone()
    };
    let mut books = vec![(primary, standard)];
    books.extend(additional);
    LibroRepo::init_with_calendar(workspace, entity, currency, calendar, books)
}
