use crate::{LibroRepo, StorageError};
use libro_core::{
    AccountRecord, CounterpartyRecord, DimensionRecord, DraftBatch, EconomicEvent, FiscalCalendar,
    JournalEntry, TaxCodeRecord,
};
use libro_rules::{BatchValidation, JurisdictionPack, LedgerFacts, RuleError, ValidationReport};
use serde::Serialize;
use uuid::Uuid;

impl LedgerFacts for LibroRepo {
    fn exact_reversal(
        &self,
        book: &str,
        hash: &str,
        event: &EconomicEvent,
        entry: &JournalEntry,
    ) -> Result<bool, RuleError> {
        let map_err = |e: StorageError| RuleError::Facts(e.to_string());
        let Some((seal, original)) = self
            .list_journal(book, None)
            .map_err(map_err)?
            .into_iter()
            .find(|(s, _)| s.entry_hash == hash)
        else {
            return Ok(false);
        };
        let (_, _, source) = self
            .get_sealed_by_seq(book, seal.fiscal_year, seal.seq_no)
            .map_err(map_err)?;
        let expected = original.build_reversal(
            hash.into(),
            entry.posting_date,
            entry.fiscal_period,
            entry.description.clone(),
        );
        Ok(
            source == *event
                && expected.lines == entry.lines
                && expected.event_id == entry.event_id,
        )
    }
    fn currency_code(&self) -> &str {
        &self.config.functional_currency.code
    }
    fn fiscal_calendar(&self) -> &FiscalCalendar {
        &self.config.fiscal_calendar
    }
    fn period_closed(&self, book: &str, period: &str) -> bool {
        self.config
            .books
            .get(book)
            .is_some_and(|b| b.closed_periods.contains(period))
    }
    fn evidence_posted(&self, book: &str, hash: &str) -> Result<bool, RuleError> {
        self.has_evidence(book, hash)
            .map(|found| found.is_some())
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn idempotency_posted(&self, book: &str, key: &str) -> Result<bool, RuleError> {
        self.has_idempotency_key(book, key)
            .map(|found| found.is_some())
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn balance_through(
        &self,
        book: &str,
        prefix: &str,
        period: &str,
    ) -> Result<(i128, i128), RuleError> {
        self.account_prefix_balance(book, prefix, Some(period))
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn account(&self, book: &str, code: &str) -> Result<Option<AccountRecord>, RuleError> {
        self.get_account(book, code)
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn counterparty(&self, id: Uuid) -> Result<Option<CounterpartyRecord>, RuleError> {
        self.get_counterparty(id)
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn dimension(&self, key: &str, value: &str) -> Result<Option<DimensionRecord>, RuleError> {
        self.get_dimension(key, value)
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn has_dimension_key(&self, key: &str) -> Result<bool, RuleError> {
        LibroRepo::has_dimension_key(self, key).map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn tax_code(&self, book: &str, code: &str) -> Result<Option<TaxCodeRecord>, RuleError> {
        self.get_tax_code(book, code)
            .map_err(|e| RuleError::Facts(e.to_string()))
    }
    fn has_tax_plan(&self, book: &str) -> Result<bool, RuleError> {
        LibroRepo::has_tax_plan(self, book).map_err(|e| RuleError::Facts(e.to_string()))
    }
}

pub(super) struct BookValidator {
    book: String,
    pack: JurisdictionPack,
    projection: BatchValidation,
}

impl LibroRepo {
    pub(super) fn validator(&self, book: &str) -> Result<BookValidator, StorageError> {
        Ok(BookValidator {
            book: book.into(),
            pack: self.pack(book)?,
            projection: BatchValidation::default(),
        })
    }

    /// Load the policy selected for this book.
    pub fn pack(&self, book: &str) -> Result<JurisdictionPack, StorageError> {
        let config = self
            .config
            .books
            .get(book)
            .ok_or_else(|| StorageError::UnknownBook(book.into()))?;
        Ok(JurisdictionPack::load(&config.pack_id)?)
    }

    fn book_validators(&self) -> Result<Vec<BookValidator>, StorageError> {
        self.config
            .books
            .keys()
            .map(|b| self.validator(b))
            .collect()
    }

    /// Check a single proposed batch against the applicable books.
    pub fn check_draft(&self, batch: &DraftBatch) -> Result<BatchReport, StorageError> {
        self.review(batch, &mut self.book_validators()?)
    }

    /// Evaluate pending projections in the same posting order used by approval.
    pub fn check_drafts(&self, batches: &[DraftBatch]) -> Result<Vec<BatchReport>, StorageError> {
        let mut validators = self.book_validators()?;
        batches
            .iter()
            .map(|batch| self.review(batch, &mut validators))
            .collect()
    }

    fn review(
        &self,
        batch: &DraftBatch,
        validators: &mut [BookValidator],
    ) -> Result<BatchReport, StorageError> {
        let mut entries = Vec::with_capacity(batch.entries.len());
        for item in &batch.entries {
            self.check_scope(&item.entry)?;
            let mut validations = Vec::new();
            for validator in validators.iter_mut().filter(|v| item.pending_for(&v.book)) {
                validations.push(validator.check(
                    self,
                    &item.event,
                    &item.entry,
                    Some(&format!("draft:{}", item.entry_id)),
                )?);
            }
            entries.push(EntryReport {
                entry_id: item.entry_id,
                description: item.entry.description.clone(),
                valid: validations.iter().all(|r| r.valid),
                validations,
            });
        }
        Ok(BatchReport {
            batch_id: batch.batch_id,
            label: batch.label.clone(),
            count: entries.len(),
            valid: entries.iter().all(|r| r.valid),
            entries,
        })
    }

    /// Reverse the identified posting in its own book, applying the policy in force at posting time.
    pub fn reverse(
        &self,
        book: &str,
        fiscal_year: u16,
        sequence: u64,
        date: chrono::NaiveDate,
        reason: String,
    ) -> Result<Vec<libro_core::SealRecord>, StorageError> {
        let (seal, entry, event) = self.get_sealed_by_seq(book, fiscal_year, sequence)?;
        let rev_period = self.config.fiscal_calendar.period_for_date(date);
        let mut reversal = entry.build_reversal(seal.entry_hash, date, rev_period, reason);
        reversal.book_scope = libro_core::BookScope::Specific(book.into());
        self.seal_batch(&[(event, reversal)], Some(book))
    }
}

impl BookValidator {
    pub(super) fn check(
        &mut self,
        repo: &LibroRepo,
        event: &EconomicEvent,
        entry: &JournalEntry,
        reference: Option<&str>,
    ) -> Result<ValidationReport, StorageError> {
        Ok(self
            .projection
            .validate(&self.pack, repo, &self.book, event, entry, reference)?)
    }
}

#[derive(Serialize)]
pub struct EntryReport {
    pub entry_id: Uuid,
    pub description: String,
    pub valid: bool,
    pub validations: Vec<ValidationReport>,
}

#[derive(Serialize)]
pub struct BatchReport {
    pub batch_id: Uuid,
    pub label: Option<String>,
    pub count: usize,
    pub valid: bool,
    pub entries: Vec<EntryReport>,
}
