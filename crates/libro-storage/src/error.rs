use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error(transparent)]
    Rules(#[from] libro_rules::RuleError),
    #[error("posting rejected in book {book}: {diagnostics:?}", book=.0.book, diagnostics=.0.diagnostics)]
    Rejected(libro_rules::ValidationReport),
    #[error("repository not found at {0} (run `libro init` first)")]
    RepoNotFound(PathBuf),
    #[error("repository already exists at {0}")]
    RepoAlreadyExists(PathBuf),
    #[error("book '{0}' is not configured in this repository")]
    UnknownBook(String),
    #[error("period '{0}' is closed for book '{1}'")]
    PeriodClosed(String, String),
    #[error("concurrent seal conflict on book '{0}': retry after sync")]
    LockContention(String),
    #[error("corrupted binary frame in {path}: {reason}")]
    CorruptedFrame { path: PathBuf, reason: String },
    #[error("inconsistent sealed history: {0}")]
    History(String),
    #[error("archive already exists: {0}")]
    PackExists(PathBuf),
    #[error("invalid draft: {0}")]
    InvalidDraft(String),
    #[error("draft '{0}' not found")]
    DraftNotFound(String),
    #[error("entry sequence #{seq_no} not found in book '{book_id}' for fiscal year {fiscal_year}")]
    EntryNotFound {
        book_id: String,
        fiscal_year: u16,
        seq_no: u64,
    },
    #[error("integer arithmetic overflow while aggregating balances")]
    ArithmeticOverflow,
    #[error("core error: {0}")]
    Core(#[from] libro_core::CoreError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("redb error: {0}")]
    Redb(String),
    #[error("cryptographic signature error: {0}")]
    Crypto(String),
}
