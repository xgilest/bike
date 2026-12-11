use crate::{
    AccountRecord, CounterpartyRecord, DimensionRecord, EconomicEvent, FiscalPeriod, HashHex,
    JournalEntry, Side,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// Hexagonal read-only ledger view decoupling rule evaluation (`libro-rules`)
/// from concrete persistence (`libro-storage`).
pub trait LedgerReadView {
    fn functional_currency_code(&self) -> &str;
    fn is_period_closed(&self, book_id: &str, period: &FiscalPeriod) -> bool;
    fn has_evidence(&self, book_id: &str, evidence_hash: &str) -> Result<Option<HashHex>, String>;
    fn has_idempotency_key(&self, book_id: &str, key: &str) -> Result<Option<HashHex>, String>;
    fn account_prefix_balance(
        &self,
        book_id: &str,
        account_prefix: &str,
        up_to_period: Option<&FiscalPeriod>,
    ) -> Result<(i128, i128), String>;
    fn get_account(&self, book_id: &str, code: &str) -> Result<Option<AccountRecord>, String>;
    fn get_counterparty(&self, id: Uuid) -> Result<Option<CounterpartyRecord>, String>;
    fn get_dimension(&self, key: &str, value: &str) -> Result<Option<DimensionRecord>, String>;
    fn has_dimension_key(&self, key: &str) -> Result<bool, String>;
}

/// Overlay view projecting uncommitted entries from an in-flight `DraftBatch`
/// on top of a base `LedgerReadView`.
///
/// Prevents intra-batch bugs such as duplicate invoice hashes, duplicate idempotency keys,
/// or cumulative negative cash balances within the same batch before sealing.
pub struct ProjectedLedgerView<'a> {
    base: &'a dyn LedgerReadView,
    pending_evidence: BTreeSet<(String, String)>,
    pending_idempotency: BTreeSet<(String, String)>,
    /// `(book_id, period_canonical, account_id) -> (debit_delta, credit_delta)`
    pending_balances: BTreeMap<(String, String, String), (i128, i128)>,
}

impl<'a> ProjectedLedgerView<'a> {
    pub fn new(base: &'a dyn LedgerReadView) -> Self {
        Self {
            base,
            pending_evidence: BTreeSet::new(),
            pending_idempotency: BTreeSet::new(),
            pending_balances: BTreeMap::new(),
        }
    }

    /// Applies an already-validated entry from the current batch into the projected overlay
    /// so subsequent entries in the same batch see its effects.
    pub fn apply_entry(&mut self, book_id: &str, event: &EconomicEvent, entry: &JournalEntry) {
        for ev in &event.evidence {
            self.pending_evidence
                .insert((book_id.to_string(), ev.hash.clone()));
        }
        if let Some(key) = &event.idempotency_key {
            self.pending_idempotency
                .insert((book_id.to_string(), key.clone()));
        }
        let period_str = entry.fiscal_period.as_canonical_str();
        for line in &entry.lines {
            let slot = self
                .pending_balances
                .entry((
                    book_id.to_string(),
                    period_str.clone(),
                    line.account_id.clone(),
                ))
                .or_insert((0, 0));
            match line.side {
                Side::Debit => slot.0 = slot.0.saturating_add(line.functional_amount.minor_units),
                Side::Credit => slot.1 = slot.1.saturating_add(line.functional_amount.minor_units),
            }
        }
    }
}

impl LedgerReadView for ProjectedLedgerView<'_> {
    fn functional_currency_code(&self) -> &str {
        self.base.functional_currency_code()
    }

    fn is_period_closed(&self, book_id: &str, period: &FiscalPeriod) -> bool {
        self.base.is_period_closed(book_id, period)
    }

    fn has_evidence(&self, book_id: &str, evidence_hash: &str) -> Result<Option<HashHex>, String> {
        if self
            .pending_evidence
            .contains(&(book_id.to_string(), evidence_hash.to_string()))
        {
            return Ok(Some("pending:intra-batch".to_string()));
        }
        self.base.has_evidence(book_id, evidence_hash)
    }

    fn has_idempotency_key(&self, book_id: &str, key: &str) -> Result<Option<HashHex>, String> {
        if self
            .pending_idempotency
            .contains(&(book_id.to_string(), key.to_string()))
        {
            return Ok(Some("pending:intra-batch".to_string()));
        }
        self.base.has_idempotency_key(book_id, key)
    }

    fn account_prefix_balance(
        &self,
        book_id: &str,
        account_prefix: &str,
        up_to_period: Option<&FiscalPeriod>,
    ) -> Result<(i128, i128), String> {
        let (mut d, mut c) =
            self.base
                .account_prefix_balance(book_id, account_prefix, up_to_period)?;
        let max_p = up_to_period.map(FiscalPeriod::as_canonical_str);
        for ((b, p, acct), (dd, dc)) in &self.pending_balances {
            if b != book_id || !acct.starts_with(account_prefix) {
                continue;
            }
            if let Some(ref max) = max_p
                && p > max
            {
                continue;
            }
            d = d.saturating_add(*dd);
            c = c.saturating_add(*dc);
        }
        Ok((d, c))
    }

    fn get_account(&self, book_id: &str, code: &str) -> Result<Option<AccountRecord>, String> {
        self.base.get_account(book_id, code)
    }

    fn get_counterparty(&self, id: Uuid) -> Result<Option<CounterpartyRecord>, String> {
        self.base.get_counterparty(id)
    }

    fn get_dimension(&self, key: &str, value: &str) -> Result<Option<DimensionRecord>, String> {
        self.base.get_dimension(key, value)
    }

    fn has_dimension_key(&self, key: &str) -> Result<bool, String> {
        self.base.has_dimension_key(key)
    }
}
