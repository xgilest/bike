pub mod cbor;
pub mod currency;
mod currency_data;
pub mod entry;
pub mod money;
pub mod seal;

pub use cbor::{from_cbor, hash_cbor, to_canonical_cbor};
pub use currency::Currency;
pub use entry::{
    BookScope, Diagnostic, DraftBatch, DraftEntry, EconomicEvent, EvidenceRef, JournalEntry,
    PostingLine, Severity, Side, parse_fiscal_year, validate_kernel_entry,
};
pub use money::{FixedRate, Money};
pub use seal::{GENESIS_HASH, HashHex, SealRecord};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("canonical CBOR serialization failed: {0}")]
    CborEncode(String),
    #[error("canonical CBOR deserialization failed: {0}")]
    CborDecode(String),
    #[error("invalid fiscal period '{0}': expected YYYY-MM")]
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
