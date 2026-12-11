use crate::{FixedRate, Side};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    Asset,
    Liability,
    Equity,
    Revenue,
    Expense,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountStatus {
    /// Open for normal postings.
    #[default]
    Active,
    /// Temporarily blocked from new postings (e.g. under audit).
    Frozen,
    /// Permanently closed; historical entries remain valid but new postings are rejected.
    Closed,
}

/// First-class, event-sourced Chart of Accounts record (SCD Type 2).
///
/// Enforces strict referential integrity: journal lines can only post to registered,
/// postable (leaf), active accounts valid on the entry's `posting_date`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub book_id: String,
    pub code: String,
    pub name: String,
    pub kind: AccountKind,
    pub normal_side: Side,
    /// Header/group summary accounts have `is_postable = false` and cannot receive direct postings.
    pub is_postable: bool,
    #[serde(default)]
    pub parent_code: Option<String>,
    /// When true (e.g. receivables 430 / payables 400/410), posting lines must carry a valid `counterparty_id`.
    #[serde(default)]
    pub requires_counterparty: bool,
    #[serde(default)]
    pub status: AccountStatus,
    #[serde(default)]
    pub valid_from: Option<NaiveDate>,
    #[serde(default)]
    pub valid_to: Option<NaiveDate>,
    pub version: u32,
}

impl AccountRecord {
    pub fn is_valid_on(&self, date: NaiveDate) -> bool {
        if let Some(from) = self.valid_from
            && date < from
        {
            return false;
        }
        if let Some(to) = self.valid_to
            && date > to
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CounterpartyRole {
    Customer,
    Supplier,
    Employee,
    Bank,
    TaxAuthority,
    Intercompany,
    Other,
}

/// First-class, event-sourced Counterparty entity (SCD Type 2) with immutable surrogate UUID.
///
/// Renaming a legal entity creates a new version while preserving historical referential integrity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterpartyRecord {
    pub counterparty_id: Uuid,
    #[serde(default)]
    pub tax_id: Option<String>,
    pub legal_name: String,
    #[serde(default)]
    pub roles: BTreeSet<CounterpartyRole>,
    pub active: bool,
    pub effective_from: NaiveDate,
    pub version: u32,
}

/// First-class analytical dimension value (e.g. `cost_center = "ENG"`, `project = "BIKE-2026"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DimensionRecord {
    pub key: String,
    pub value: String,
    pub label: String,
    pub active: bool,
    pub version: u32,
}

/// First-class, event-sourced Tax Plan record (SCD Type 2) seeded from a Jurisdiction Pack
/// or extended per book.
///
/// Keeps `libro-core` strictly jurisdiction-agnostic: VAT, GST, US sales tax, or withholding
/// codes, statutory rates, regimes, and validity windows are all data-driven per book.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaxCodeRecord {
    pub book_id: String,
    pub code: String,
    pub name: String,
    /// Exact statutory tax rate as a rational (`numerator / denominator`, e.g. `21 / 100`).
    pub rate: FixedRate,
    /// Jurisdiction-defined regime identifier (e.g. `"general"`, `"exempt"`, `"reverse_charge"`, `"withholding"`).
    pub regime: String,
    /// Optional statutory ledger account prefix associated with this tax (e.g. `"472"`, `"477"`, `"4751"`).
    #[serde(default)]
    pub account_prefix: Option<String>,
    pub active: bool,
    #[serde(default)]
    pub valid_from: Option<NaiveDate>,
    #[serde(default)]
    pub valid_to: Option<NaiveDate>,
    pub version: u32,
}

impl TaxCodeRecord {
    pub fn is_valid_on(&self, date: NaiveDate) -> bool {
        if let Some(from) = self.valid_from
            && date < from
        {
            return false;
        }
        if let Some(to) = self.valid_to
            && date > to
        {
            return false;
        }
        true
    }

    /// Exact cross-multiplication equality check between two rational rates (`a/b == c/d`).
    pub fn matches_rate(&self, other: &FixedRate) -> bool {
        self.rate
            .numerator
            .checked_mul(other.denominator)
            .zip(other.numerator.checked_mul(self.rate.denominator))
            .is_some_and(|(lhs, rhs)| lhs == rhs)
    }
}

/// Immutable event-sourced Master Data mutation stored directly in the CBOR object log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MasterDataEvent {
    UpsertAccount(AccountRecord),
    UpsertCounterparty(CounterpartyRecord),
    UpsertDimension(DimensionRecord),
    UpsertTaxCode(TaxCodeRecord),
}
