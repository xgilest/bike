use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use thiserror::Error;
use uuid::Uuid;

pub type HashHex = String;

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("canonical CBOR serialization failed: {0}")]
    CborEncode(String),
    #[error("canonical CBOR deserialization failed: {0}")]
    CborDecode(String),
    #[error("invalid fiscal period '{0}': expected YYYY-MM")]
    InvalidFiscalPeriod(String),
    #[error("invalid currency code '{0}': expected 3 uppercase ASCII letters")]
    InvalidCurrency(String),
    #[error("invalid decimal amount '{input}': {reason}")]
    InvalidDecimalAmount { input: String, reason: String },
}

/// Exact fixed-point monetary amount (never uses floating point).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    /// Amount in minor units (e.g., cents for scale=2). Must be > 0 in posting lines.
    pub minor_units: i128,
    /// ISO-4217 3-letter currency code (e.g., "EUR", "USD").
    pub currency: String,
    /// Decimal places (usually 2 for EUR/USD, 0 for JPY).
    #[serde(default = "default_scale")]
    pub scale: u8,
}

fn default_scale() -> u8 {
    2
}

impl Money {
    pub fn new(minor_units: i128, currency: impl Into<String>, scale: u8) -> Self {
        Self {
            minor_units,
            currency: currency.into().to_uppercase(),
            scale,
        }
    }

    pub fn eur(cents: i128) -> Self {
        Self::new(cents, "EUR", 2)
    }

    /// Parses an exact base-10 decimal string (e.g. `"100.50"`, `"42"`, `"0.05"`) into
    /// fixed-point minor units without ever using floating-point arithmetic.
    ///
    /// Rejects inputs with more fractional digits than `scale` to prevent silent rounding.
    pub fn parse_decimal(
        raw: &str,
        currency: impl Into<String>,
        scale: u8,
    ) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "amount cannot be empty".into(),
            });
        }

        let (negative, unsigned) = if let Some(rest) = trimmed.strip_prefix('-') {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            (false, rest)
        } else {
            (false, trimmed)
        };

        let mut parts = unsigned.split('.');
        let whole_str = parts.next().unwrap_or("");
        let frac_str = parts.next();
        if parts.next().is_some() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "multiple decimal separators".into(),
            });
        }

        let frac = frac_str.unwrap_or("");
        if whole_str.is_empty() && frac.is_empty() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "no digits found".into(),
            });
        }
        if !whole_str.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "expected ASCII digits with optional single '.' separator".into(),
            });
        }
        if frac.len() > usize::from(scale) {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: format!(
                    "too many decimal places (got {}, max {scale} for this currency)",
                    frac.len()
                ),
            });
        }

        let whole: i128 = if whole_str.is_empty() {
            0
        } else {
            whole_str
                .parse()
                .map_err(|_| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "integer part overflow".into(),
                })?
        };

        let factor = 10i128.checked_pow(u32::from(scale)).ok_or_else(|| {
            CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "scale overflow".into(),
            }
        })?;

        let mut frac_val: i128 = 0;
        for b in frac.bytes() {
            frac_val = frac_val
                .checked_mul(10)
                .and_then(|v| v.checked_add(i128::from(b - b'0')))
                .ok_or_else(|| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "fractional part overflow".into(),
                })?;
        }
        let pad_exp = u32::from(scale) - frac.len() as u32;
        if pad_exp > 0 {
            let pad =
                10i128
                    .checked_pow(pad_exp)
                    .ok_or_else(|| CoreError::InvalidDecimalAmount {
                        input: raw.to_string(),
                        reason: "scale padding overflow".into(),
                    })?;
            frac_val =
                frac_val
                    .checked_mul(pad)
                    .ok_or_else(|| CoreError::InvalidDecimalAmount {
                        input: raw.to_string(),
                        reason: "fractional scaling overflow".into(),
                    })?;
        }

        let abs_minor = whole
            .checked_mul(factor)
            .and_then(|v| v.checked_add(frac_val))
            .ok_or_else(|| CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "amount overflow".into(),
            })?;

        let minor_units = if negative {
            abs_minor
                .checked_neg()
                .ok_or_else(|| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "negation overflow".into(),
                })?
        } else {
            abs_minor
        };

        Ok(Self::new(minor_units, currency, scale))
    }

    pub fn format_decimal(&self) -> String {
        let sign = if self.minor_units < 0 { "-" } else { "" };
        let abs = self.minor_units.unsigned_abs();
        if self.scale == 0 {
            return format!("{sign}{abs}");
        }
        let factor = 10u128.pow(u32::from(self.scale));
        let whole = abs / factor;
        let frac = abs % factor;
        format!("{sign}{whole}.{frac:0width$}", width = self.scale as usize)
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.format_decimal(), self.currency)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedRate {
    pub numerator: i128,
    pub denominator: i128,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    /// BLAKE3 hash (or external SHA256/content digest) of the source invoice/receipt.
    pub hash: String,
    pub uri: Option<String>,
    pub kind: Option<String>,
}

/// A real-world economic event (invoice, payroll, lease contract, bank transfer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EconomicEvent {
    pub event_id: Uuid,
    pub occurred_at: NaiveDate,
    pub description: String,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    #[serde(default)]
    pub counterparty_id: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BookScope {
    /// Applies identically to every configured book in the repository.
    #[default]
    Common,
    /// Applies only to a specific book (e.g., "pgc-es" or "ifrs").
    Specific(String),
}

impl BookScope {
    pub fn applies_to(&self, book_id: &str) -> bool {
        match self {
            BookScope::Common => true,
            BookScope::Specific(target) => target == book_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Debit,
    Credit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostingLine {
    pub account_id: String,
    pub side: Side,
    pub original_amount: Money,
    pub functional_amount: Money,
    #[serde(default)]
    pub fx_rate: Option<FixedRate>,
    #[serde(default)]
    pub dimensions: BTreeMap<String, String>,
    #[serde(default)]
    pub tax_code: Option<String>,
}

/// Double-entry journal entry linked to an `EconomicEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub event_id: Uuid,
    #[serde(default)]
    pub book_scope: BookScope,
    pub posting_date: NaiveDate,
    /// Format: YYYY-MM (e.g., "2026-03")
    pub fiscal_period: String,
    pub description: String,
    #[serde(default)]
    pub reverses: Option<HashHex>,
    pub lines: Vec<PostingLine>,
}

impl JournalEntry {
    pub fn fiscal_year(&self) -> Result<u16, CoreError> {
        parse_fiscal_year(&self.fiscal_period)
    }

    pub fn canonical_hash(&self) -> Result<HashHex, CoreError> {
        hash_cbor(self)
    }

    /// Generates an exact legal reversing entry (swapping Debit <-> Credit) referencing `original_hash`.
    #[must_use]
    pub fn build_reversal(
        &self,
        original_hash: HashHex,
        posting_date: NaiveDate,
        reason: String,
    ) -> Self {
        let reversed_lines = self
            .lines
            .iter()
            .map(|l| {
                let mut cloned = l.clone();
                cloned.side = match l.side {
                    Side::Debit => Side::Credit,
                    Side::Credit => Side::Debit,
                };
                cloned
            })
            .collect();

        Self {
            event_id: self.event_id,
            book_scope: self.book_scope.clone(),
            posting_date,
            fiscal_period: posting_date.format("%Y-%m").to_string(),
            description: reason,
            reverses: Some(original_hash),
            lines: reversed_lines,
        }
    }
}

/// Pending draft stored before approval/sealing into an official book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub draft_id: Uuid,
    pub workspace: String,
    pub event: EconomicEvent,
    pub entry: JournalEntry,
    pub entry_hash: HashHex,
    pub created_at: i64,
}

/// Immutable statutory seal record chaining an entry into a specific book's General Ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealRecord {
    pub book_id: String,
    pub fiscal_year: u16,
    pub seq_no: u64,
    pub entry_hash: HashHex,
    pub prev_chain_hash: HashHex,
    pub chain_hash: HashHex,
    pub sealed_at: i64,
    pub signer_pubkey: String,
    pub signature: String,
}

impl SealRecord {
    /// Deterministic payload hashed to compute `chain_hash` and signed with Ed25519.
    pub fn compute_chain_hash(
        book_id: &str,
        fiscal_year: u16,
        seq_no: u64,
        entry_hash: &str,
        prev_chain_hash: &str,
        sealed_at: i64,
    ) -> HashHex {
        let mut hasher = blake3::Hasher::new();
        hasher.update(book_id.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(&fiscal_year.to_be_bytes());
        hasher.update(&seq_no.to_be_bytes());
        hasher.update(entry_hash.as_bytes());
        hasher.update(prev_chain_hash.as_bytes());
        hasher.update(&sealed_at.to_be_bytes());
        hasher.finalize().to_hex().to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// Structured, deterministic diagnostic designed for both accountants and AI agent self-healing loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub rule_id: String,
    pub severity: Severity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Serialize any serde type into canonical deterministic CBOR bytes.
/// Because all maps use `BTreeMap` and structs serialize fields in fixed declaration order,
/// ciborium produces deterministic canonical CBOR (RFC 8949) bytes.
pub fn to_canonical_cbor<T: Serialize>(value: &T) -> Result<Vec<u8>, CoreError> {
    let mut buf = Vec::new();
    ciborium::into_writer(value, &mut buf).map_err(|e| CoreError::CborEncode(e.to_string()))?;
    Ok(buf)
}

pub fn from_cbor<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, CoreError> {
    ciborium::from_reader(bytes).map_err(|e| CoreError::CborDecode(e.to_string()))
}

pub fn hash_cbor<T: Serialize>(value: &T) -> Result<HashHex, CoreError> {
    let bytes = to_canonical_cbor(value)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn parse_fiscal_year(period: &str) -> Result<u16, CoreError> {
    let parts: Vec<&str> = period.split('-').collect();
    if parts.len() != 2 || parts[0].len() != 4 || parts[1].len() != 2 {
        return Err(CoreError::InvalidFiscalPeriod(period.to_string()));
    }
    let year: u16 = parts[0]
        .parse()
        .map_err(|_| CoreError::InvalidFiscalPeriod(period.to_string()))?;
    let month: u8 = parts[1]
        .parse()
        .map_err(|_| CoreError::InvalidFiscalPeriod(period.to_string()))?;
    if !(1..=12).contains(&month) {
        return Err(CoreError::InvalidFiscalPeriod(period.to_string()));
    }
    Ok(year)
}

/// Universal accounting kernel validation (jurisdiction-agnostic):
/// - Valid fiscal period
/// - At least 2 lines
/// - Strictly positive line amounts
/// - Functional currency matches repository functional currency
/// - Exact double-entry balance (sum(Debit) == sum(Credit))
pub fn validate_kernel_entry(
    entry: &JournalEntry,
    functional_currency: &str,
    entry_ref: Option<&str>,
) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let eref = entry_ref.map(str::to_string);

    if parse_fiscal_year(&entry.fiscal_period).is_err() {
        diags.push(Diagnostic {
            rule_id: "KERNEL-001".into(),
            severity: Severity::Error,
            entry_ref: eref.clone(),
            line_index: None,
            account: None,
            message: format!("Invalid fiscal period '{}'", entry.fiscal_period),
            hint: Some("Use YYYY-MM format (e.g., 2026-03).".into()),
        });
    }

    if entry.lines.len() < 2 {
        diags.push(Diagnostic {
            rule_id: "KERNEL-002".into(),
            severity: Severity::Error,
            entry_ref: eref.clone(),
            line_index: None,
            account: None,
            message: "A journal entry requires at least 2 posting lines (Debit and Credit).".into(),
            hint: Some("Add balancing counterpart lines so Debits equal Credits.".into()),
        });
    }

    let mut total_debit: i128 = 0;
    let mut total_credit: i128 = 0;
    let mut expected_scale: Option<u8> = None;

    for (idx, line) in entry.lines.iter().enumerate() {
        if line.account_id.trim().is_empty() {
            diags.push(Diagnostic {
                rule_id: "KERNEL-003".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: None,
                message: "Account code cannot be empty.".into(),
                hint: Some(
                    "Specify a valid account code from the active Chart of Accounts.".into(),
                ),
            });
        }

        if line.functional_amount.minor_units <= 0 || line.original_amount.minor_units <= 0 {
            diags.push(Diagnostic {
                rule_id: "KERNEL-004".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: Some(line.account_id.clone()),
                message: "Line amounts must be strictly positive (> 0).".into(),
                hint: Some("Use side='debit' or side='credit' instead of negative amounts.".into()),
            });
        }

        if line.functional_amount.currency != functional_currency {
            diags.push(Diagnostic {
                rule_id: "KERNEL-005".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: Some(line.account_id.clone()),
                message: format!(
                    "Functional currency '{}' does not match repository currency '{}'.",
                    line.functional_amount.currency, functional_currency
                ),
                hint: Some(format!(
                    "Convert functional_amount to {functional_currency} and record original_amount and fx_rate."
                )),
            });
        }

        if let Some(scale) = expected_scale {
            if line.functional_amount.scale != scale {
                diags.push(Diagnostic {
                    rule_id: "KERNEL-006".into(),
                    severity: Severity::Error,
                    entry_ref: eref.clone(),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: "Inconsistent decimal scale in functional_amount within the entry."
                        .into(),
                    hint: Some(format!(
                        "Use scale={scale} across all functional_amount lines."
                    )),
                });
            }
        } else {
            expected_scale = Some(line.functional_amount.scale);
        }

        match line.side {
            Side::Debit => total_debit += line.functional_amount.minor_units,
            Side::Credit => total_credit += line.functional_amount.minor_units,
        }
    }

    if total_debit != total_credit {
        let diff = (total_debit - total_credit).abs();
        let scale = expected_scale.unwrap_or(2);
        let diff_money = Money::new(diff, functional_currency, scale);
        diags.push(Diagnostic {
            rule_id: "KERNEL-007".into(),
            severity: Severity::Error,
            entry_ref: eref,
            line_index: None,
            account: None,
            message: format!(
                "Unbalanced entry: Debit ({}) != Credit ({}) — difference of {}.",
                Money::new(total_debit, functional_currency, scale),
                Money::new(total_credit, functional_currency, scale),
                diff_money
            ),
            hint: Some("Adjust line amounts so total Debits strictly equal total Credits.".into()),
        });
    }

    diags
}
