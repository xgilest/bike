use crate::cbor::hash_cbor;
use crate::currency::Currency;
use crate::master::AccountStatus;
use crate::money::{FixedRate, Money};
use crate::period::FiscalPeriod;
use crate::view::LedgerReadView;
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

/// Nature of a journal entry within the fiscal lifecycle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// Opening balances carried forward (typically Period 0).
    Opening,
    /// Normal day-to-day operational journal entry.
    #[default]
    Standard,
    /// Period-end or audit adjustment.
    Adjustment,
    /// Accrual / deferral entry (periodificación).
    Accrual,
    /// Statutory reversing entry linked to an original `entry_hash`.
    Reversal,
    /// Fiscal year-end P&L closing / balance sheet closing entry.
    Closing,
}

/// Structured tax metadata on a tax posting line (enables statutory tax ledgers & SAF-T).
///
/// Completely jurisdiction-agnostic: valid `tax_code`s, statutory rates, and `regime` identifiers
/// are defined by each book's active Jurisdiction Pack tax plan (and event-sourced `TaxCodeRecord`s),
/// never hardcoded in `libro-core`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxDetail {
    pub tax_code: String,
    pub tax_base: Money,
    /// Tax rate as an exact rational (e.g. `21/100` for 21% VAT or `725/10000` for 7.25% sales tax).
    pub rate: FixedRate,
    /// Optional jurisdiction-defined regime tag (e.g. `"general"`, `"exempt"`, `"reverse_charge"`, `"sales_tax"`).
    #[serde(default)]
    pub regime: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenItemAction {
    /// Opens a new receivable/payable/bank item (e.g. an issued invoice).
    Open,
    /// Clears (partially or fully) an existing open item (e.g. a bank payment).
    Clear,
}

/// Optional open-item reconciliation link for subledger accounts (customers, suppliers, banks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenItemRef {
    pub open_item_id: Uuid,
    pub action: OpenItemAction,
}

/// A real-world economic event (invoice, payroll, lease contract, bank transfer)
/// carrying complete temporal and audit-trail metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EconomicEvent {
    pub event_id: Uuid,
    /// Date printed on the source legal document (invoice/receipt issue date).
    pub document_date: NaiveDate,
    /// Economic accrual/value date (when the economic obligation or right arose).
    pub accrual_date: NaiveDate,
    pub description: String,
    /// External document identifier (e.g. supplier invoice number `"INV-2026-0042"`).
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Deterministic idempotency key preventing duplicate postings from retrying agents.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// Surrogate UUID referencing a registered `CounterpartyRecord` in the Master Data catalog.
    #[serde(default)]
    pub counterparty_id: Option<Uuid>,
    /// Actor who proposed the event (agent ID or accountant identifier).
    #[serde(default = "default_actor")]
    pub created_by: String,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

fn default_actor() -> String {
    "local".to_string()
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
    /// Optional line-level counterparty UUID (overrides `event.counterparty_id` when set).
    #[serde(default)]
    pub counterparty_id: Option<Uuid>,
    #[serde(default)]
    pub dimensions: BTreeMap<String, String>,
    /// Lightweight tax code tag (e.g. `"IVA21"`, `"IRPF15"`).
    #[serde(default)]
    pub tax_code: Option<String>,
    /// Optional structured tax breakdown (`tax_base`, `rate`, `regime`).
    #[serde(default)]
    pub tax_detail: Option<TaxDetail>,
    /// Optional open-item reconciliation link (open/clear receivable or payable).
    #[serde(default)]
    pub open_item: Option<OpenItemRef>,
}

/// Double-entry journal entry linked to an `EconomicEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub event_id: Uuid,
    #[serde(default)]
    pub book_scope: BookScope,
    #[serde(default)]
    pub entry_kind: EntryKind,
    /// Accounting date on which the entry impacts the General Ledger.
    pub posting_date: NaiveDate,
    /// Typed fiscal period (`Opening`, `Month(1..12)`, `Quarter(1..4)`, `Adjustment(13..16)`).
    pub fiscal_period: FiscalPeriod,
    pub description: String,
    #[serde(default)]
    pub reverses: Option<HashHex>,
    pub lines: Vec<PostingLine>,
}

impl JournalEntry {
    pub fn fiscal_year(&self) -> u16 {
        self.fiscal_period.fiscal_year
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
        fiscal_period: FiscalPeriod,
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
            entry_kind: EntryKind::Reversal,
            posting_date,
            fiscal_period,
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

/// Universal accounting kernel validation (pure, jurisdiction-agnostic, zero I/O).
pub fn validate_kernel_entry(
    entry: &JournalEntry,
    functional_currency: &str,
    entry_ref: Option<&str>,
) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let eref = entry_ref.map(str::to_string);

    if entry.entry_kind == EntryKind::Reversal && entry.reverses.is_none() {
        diags.push(Diagnostic {
            rule_id: "KERNEL-012".into(),
            severity: Severity::Error,
            entry_ref: eref.clone(),
            line_index: None,
            account: None,
            message: "A reversal entry must reference the original entry's hash in `reverses`."
                .into(),
            hint: Some("Use `libro reverse <seq_no>` or populate `reverses`.".into()),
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

        if let Some(tax) = &line.tax_detail {
            let target_curr = Currency {
                code: line.functional_amount.currency.clone(),
                scale: line.functional_amount.scale,
                symbol: String::new(),
            };
            match tax.tax_base.convert_to(&target_curr, &tax.rate) {
                Ok(expected_tax) if expected_tax != line.functional_amount => {
                    diags.push(Diagnostic {
                        rule_id: "KERNEL-013".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!(
                            "Tax detail mismatch: base {} * ({}/{}) = {}, but line amount is {}.",
                            tax.tax_base,
                            tax.rate.numerator,
                            tax.rate.denominator,
                            expected_tax,
                            line.functional_amount
                        ),
                        hint: Some(format!(
                            "Adjust line amount to {} or fix tax_detail.tax_base/rate.",
                            expected_tax.format_decimal()
                        )),
                    });
                }
                Err(_) => {
                    diags.push(Diagnostic {
                        rule_id: "KERNEL-013".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: "Invalid tax rate in tax_detail.".into(),
                        hint: Some("Provide a positive rational tax rate (e.g. 21/100).".into()),
                    });
                }
                Ok(_) => {}
            }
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

/// Validates Master Data referential integrity and idempotency against a `LedgerReadView`.
pub fn validate_referential_integrity(
    view: &dyn LedgerReadView,
    book_id: &str,
    event: &EconomicEvent,
    entry: &JournalEntry,
    entry_ref: Option<&str>,
) -> Result<Vec<Diagnostic>, String> {
    let mut diags = Vec::new();
    let eref = entry_ref.map(str::to_string);

    // 1. Idempotency check
    if let Some(key) = &event.idempotency_key
        && view.has_idempotency_key(book_id, key)?.is_some()
    {
        diags.push(Diagnostic {
            rule_id: "REF-007".into(),
            severity: Severity::Error,
            entry_ref: eref.clone(),
            line_index: None,
            account: None,
            message: format!(
                "Duplicate idempotency_key '{key}' already exists in book '{book_id}'."
            ),
            hint: Some(
                "This event was already posted or staged. Use a new idempotency_key for distinct events."
                    .into(),
            ),
        });
    }

    // 2. Event-level counterparty check
    if let Some(cp_id) = event.counterparty_id {
        match view.get_counterparty(cp_id)? {
            None => diags.push(Diagnostic {
                rule_id: "REF-004".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: None,
                account: None,
                message: format!(
                    "Counterparty '{cp_id}' is not registered in the Master Data catalog."
                ),
                hint: Some("Register the counterparty first via `libro counterparty add`.".into()),
            }),
            Some(cp) if !cp.active => diags.push(Diagnostic {
                rule_id: "REF-004".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: None,
                account: None,
                message: format!("Counterparty '{}' ({cp_id}) is inactive.", cp.legal_name),
                hint: Some("Reactivate the counterparty or select an active counterparty.".into()),
            }),
            Some(_) => {}
        }
    }

    // 3. Per-line Account, Counterparty, and Dimension referential integrity
    for (idx, line) in entry.lines.iter().enumerate() {
        let acct_opt = view.get_account(book_id, &line.account_id)?;
        match acct_opt {
            None => diags.push(Diagnostic {
                rule_id: "REF-001".into(),
                severity: Severity::Error,
                entry_ref: eref.clone(),
                line_index: Some(idx),
                account: Some(line.account_id.clone()),
                message: format!(
                    "Account '{}' is not registered in book '{book_id}'.",
                    line.account_id
                ),
                hint: Some(format!(
                    "Register the account first with `libro account add {} --book {book_id}`.",
                    line.account_id
                )),
            }),
            Some(acct) => {
                if !acct.is_postable {
                    diags.push(Diagnostic {
                        rule_id: "REF-002".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!(
                            "Account '{}' ({}) is a header/group account and cannot receive direct postings.",
                            acct.code, acct.name
                        ),
                        hint: Some(
                            "Post to a registered postable subaccount under this group.".into(),
                        ),
                    });
                }
                if acct.status != AccountStatus::Active || !acct.is_valid_on(entry.posting_date) {
                    diags.push(Diagnostic {
                        rule_id: "REF-003".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!(
                            "Account '{}' is {:?} or not valid on posting_date {}.",
                            acct.code, acct.status, entry.posting_date
                        ),
                        hint: Some("Use an active account valid for the posting date.".into()),
                    });
                }
                if acct.requires_counterparty {
                    let effective_cp = line.counterparty_id.or(event.counterparty_id);
                    if effective_cp.is_none() {
                        diags.push(Diagnostic {
                            rule_id: "REF-005".into(),
                            severity: Severity::Error,
                            entry_ref: eref.clone(),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Account '{}' ({}) requires a registered counterparty_id.",
                                acct.code, acct.name
                            ),
                            hint: Some(
                                "Set counterparty_id on the event or posting line referencing a registered counterparty UUID."
                                    .into(),
                            ),
                        });
                    }
                }
            }
        }

        if let Some(line_cp) = line.counterparty_id {
            match view.get_counterparty(line_cp)? {
                None => diags.push(Diagnostic {
                    rule_id: "REF-004".into(),
                    severity: Severity::Error,
                    entry_ref: eref.clone(),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: format!("Line counterparty '{line_cp}' is not registered."),
                    hint: Some("Register the counterparty via `libro counterparty add`.".into()),
                }),
                Some(cp) if !cp.active => diags.push(Diagnostic {
                    rule_id: "REF-004".into(),
                    severity: Severity::Error,
                    entry_ref: eref.clone(),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: format!(
                        "Line counterparty '{}' ({line_cp}) is inactive.",
                        cp.legal_name
                    ),
                    hint: Some("Select an active counterparty.".into()),
                }),
                Some(_) => {}
            }
        }

        for (dim_key, dim_val) in &line.dimensions {
            if view.has_dimension_key(dim_key)? {
                match view.get_dimension(dim_key, dim_val)? {
                    None => diags.push(Diagnostic {
                        rule_id: "REF-006".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!(
                            "Dimension '{dim_key}={dim_val}' is not registered in the dimension catalog."
                        ),
                        hint: Some(format!(
                            "Register it via `libro dimension add {dim_key} {dim_val}` or use an existing value."
                        )),
                    }),
                    Some(d) if !d.active => diags.push(Diagnostic {
                        rule_id: "REF-006".into(),
                        severity: Severity::Error,
                        entry_ref: eref.clone(),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!("Dimension '{dim_key}={dim_val}' is inactive."),
                        hint: Some("Use an active dimension value.".into()),
                    }),
                    Some(_) => {}
                }
            }
        }
    }

    Ok(diags)
}
