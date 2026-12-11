use crate::LedgerFacts;
use crate::{JurisdictionPack, RuleError, ValidationReport};
use libro_core::{EconomicEvent, JournalEntry, Side};
use std::collections::{BTreeMap, BTreeSet};

/// Validation state of preceding accepted proposals, isolated per book and operation.
#[derive(Default)]
pub struct BatchValidation {
    books: BTreeMap<String, Projection>,
}

#[derive(Default)]
pub(super) struct Projection {
    pub(super) evidence: BTreeSet<String>,
    pub(super) idempotency: BTreeSet<String>,
    movements: BTreeMap<String, BTreeMap<String, i128>>,
}

impl Projection {
    pub(super) fn net(&self, prefix: &str, through: &str) -> Result<i128, RuleError> {
        let mut net = 0_i128;
        for (account, periods) in self.movements.range(prefix.to_owned()..) {
            if !account.starts_with(prefix) {
                break;
            }
            for (_, delta) in periods
                .iter()
                .take_while(|(period, _)| period.as_str() <= through)
            {
                net = net
                    .checked_add(*delta)
                    .ok_or(RuleError::ArithmeticOverflow)?;
            }
        }
        Ok(net)
    }

    fn record(&mut self, entry: &JournalEntry) -> Result<(), RuleError> {
        let period = entry.fiscal_period.as_canonical_str();
        for line in &entry.lines {
            let net = self
                .movements
                .entry(line.account_id.clone())
                .or_default()
                .entry(period.clone())
                .or_default();
            *net = match line.side {
                Side::Debit => net.checked_add(line.functional_amount.minor_units),
                Side::Credit => net.checked_sub(line.functional_amount.minor_units),
            }
            .ok_or(RuleError::ArithmeticOverflow)?;
        }
        Ok(())
    }
}

impl BatchValidation {
    /// Evaluate in posting order and expose valid entries to subsequent rules in this book.
    pub fn validate(
        &mut self,
        pack: &JurisdictionPack,
        repo: &impl LedgerFacts,
        book: &str,
        event: &EconomicEvent,
        entry: &JournalEntry,
        entry_ref: Option<&str>,
    ) -> Result<ValidationReport, RuleError> {
        let projection = self.books.entry(book.to_owned()).or_default();
        let report = pack.validate_projected(repo, book, event, entry, entry_ref, projection)?;
        if report.valid {
            projection.record(entry)?;
            projection
                .evidence
                .extend(event.evidence.iter().map(|ev| ev.hash.clone()));
            if let Some(key) = &event.idempotency_key {
                projection.idempotency.insert(key.clone());
            }
        }
        Ok(report)
    }
}
