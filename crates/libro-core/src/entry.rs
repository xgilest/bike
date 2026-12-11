use crate::cbor::hash_cbor;
use crate::currency::Currency;
use crate::money::{FixedRate, Money};
use crate::{CoreError, HashHex};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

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
    /// Applies only to a specific book (e.g., `"pgc-es"` or `"ifrs"`).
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
    /// Format: `YYYY-MM` (e.g., `"2026-03"`).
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

/// A single pending entry inside a `DraftBatch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftEntry {
    pub entry_id: Uuid,
    pub event: EconomicEvent,
    pub entry: JournalEntry,
    pub entry_hash: HashHex,
    /// Recomputed from sealed records when reading a pending batch.
    #[serde(skip)]
    pub posted_books: std::collections::BTreeSet<String>,
}

impl DraftEntry {
    /// A common draft remains actionable until each applicable book has a seal.
    pub fn pending_for(&self, book: &str) -> bool {
        self.entry.book_scope.applies_to(book) && !self.posted_books.contains(book)
    }
}

/// Pending draft batch stored as a single mutable `.cbor` file before approval/sealing.
/// Works uniformly for both a single entry (`entries.len() == 1`) and bulk batches (e.g. payroll).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftBatch {
    pub batch_id: Uuid,
    pub workspace: String,
    #[serde(default)]
    pub label: Option<String>,
    pub entries: Vec<DraftEntry>,
    pub created_at: i64,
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
/// - Exact double-entry balance (`sum(Debit) == sum(Credit)`) with checked integer arithmetic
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

        if line.original_amount.currency != line.functional_amount.currency {
            if let Some(rate) = &line.fx_rate {
                let target_curr = Currency {
                    code: line.functional_amount.currency.clone(),
                    scale: line.functional_amount.scale,
                    symbol: String::new(),
                };
                match line.original_amount.convert_to(&target_curr, rate) {
                    Ok(expected) if expected != line.functional_amount => {
                        diags.push(Diagnostic {
                            rule_id: "KERNEL-010".into(),
                            severity: Severity::Error,
                            entry_ref: eref.clone(),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "FX conversion mismatch: {} * ({}/{}) = {}, but functional_amount is {}.",
                                line.original_amount,
                                rate.numerator,
                                rate.denominator,
                                expected,
                                line.functional_amount
                            ),
                            hint: Some(format!(
                                "Set functional_amount to {} or adjust fx_rate.",
                                expected.format_decimal()
                            )),
                        });
                    }
                    Err(_) => {
                        diags.push(Diagnostic {
                            rule_id: "KERNEL-010".into(),
                            severity: Severity::Error,
                            entry_ref: eref.clone(),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: "Invalid exchange rate on foreign-currency posting line."
                                .into(),
                            hint: Some(
                                "Provide a strictly positive numerator and denominator in fx_rate."
                                    .into(),
                            ),
                        });
                    }
                    Ok(_) => {}
                }
            } else {
                diags.push(Diagnostic {
                    rule_id: "KERNEL-009".into(),
                    severity: Severity::Error,
                    entry_ref: eref.clone(),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: format!(
                        "Foreign-currency line ({} -> {}) requires an explicit fx_rate.",
                        line.original_amount.currency, line.functional_amount.currency
                    ),
                    hint: Some(
                        "Attach fx_rate (e.g. \"0.92\" or {numerator, denominator}) to the line."
                            .into(),
                    ),
                });
            }
        } else if line.original_amount != line.functional_amount {
            diags.push(Diagnostic {
                rule_id: "KERNEL-011".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: Some(line.account_id.clone()),
                message: format!(
                    "Same-currency line has mismatched original_amount ({}) and functional_amount ({}).",
                    line.original_amount, line.functional_amount
                ),
                hint: Some(
                    "Ensure original_amount and functional_amount match when currencies are identical."
                        .into(),
                ),
            });
        }

        let updated = match line.side {
            Side::Debit => total_debit.checked_add(line.functional_amount.minor_units),
            Side::Credit => total_credit.checked_add(line.functional_amount.minor_units),
        };
        match (line.side, updated) {
            (Side::Debit, Some(v)) => total_debit = v,
            (Side::Credit, Some(v)) => total_credit = v,
            (_, None) => diags.push(Diagnostic {
                rule_id: "KERNEL-008".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: Some(line.account_id.clone()),
                message: "Integer arithmetic overflow while summing entry totals.".into(),
                hint: Some("Split excessively large amounts or verify minor unit scaling.".into()),
            }),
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
