pub mod cbor;
pub mod currency;
mod currency_data;
pub mod entry;
pub mod master;
pub mod money;
pub mod period;
pub mod seal;
pub mod view;

pub use cbor::{from_cbor, hash_cbor, to_canonical_cbor};
pub use currency::Currency;
pub use entry::{
    BookScope, Diagnostic, DraftBatch, DraftEntry, EconomicEvent, EntryKind, EvidenceRef,
    JournalEntry, OpenItemAction, OpenItemRef, PostingLine, Severity, Side, TaxDetail,
    validate_kernel_entry, validate_referential_integrity,
};
pub use master::{
    AccountKind, AccountRecord, AccountStatus, CounterpartyRecord, CounterpartyRole,
    DimensionRecord, MasterDataEvent, TaxCodeRecord,
};
pub use money::{FixedRate, Money};
pub use period::{FiscalCalendar, FiscalPeriod, PeriodGranularity, PeriodKind};
pub use seal::{GENESIS_HASH, HashHex, SealRecord};
pub use view::{LedgerReadView, ProjectedLedgerView};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("canonical CBOR serialization failed: {0}")]
    CborEncode(String),
    #[error("canonical CBOR deserialization failed: {0}")]
    CborDecode(String),
    #[error("invalid fiscal period '{0}': expected YYYY-MM, YYYY-Q1..Q4, YYYY-00, or YYYY-13..16")]
    InvalidFiscalPeriod(String),
    #[error("invalid currency code '{0}': expected 1-12 uppercase ASCII alphanumeric characters")]
    InvalidCurrency(String),
    #[error(
        "unknown currency '{0}': pass an ISO-4217 code (e.g. EUR, USD, JPY), name (e.g. euro, yen), or unambiguous symbol"
    )]
    UnknownCurrency(String),
    #[error("ambiguous currency '{input}': specify one of {candidates}")]
    AmbiguousCurrency { input: String, candidates: String },
    #[error("invalid exchange rate: denominator must be strictly positive")]
    InvalidExchangeRate,
    #[error("invalid decimal amount '{input}': {reason}")]
    InvalidDecimalAmount { input: String, reason: String },
    #[error("cannot combine money with mismatched currency or scale: {left} vs {right}")]
    CurrencyMismatch { left: String, right: String },
    #[error("integer arithmetic overflow")]
    ArithmeticOverflow,
}
