use crate::{EntryPayload, Error, LibroRepo, StorageError, parse_entry_input};
use libro_core::{Money, Side};
pub use libro_storage::{BatchReport, EntryReport};
use serde::Serialize;

/// Save unnumbered work and report what would pass approval against the current books.
pub fn propose(
    repo: &LibroRepo,
    workspace: &str,
    payload: EntryPayload,
    label: Option<String>,
) -> Result<BatchReport, Error> {
    let (label, inputs) = match payload {
        EntryPayload::Single(input) => (label, vec![*input]),
        EntryPayload::Array(inputs) => (label, inputs),
        EntryPayload::BatchObject {
            label: embedded,
            entries,
        } => (label.or(embedded), entries),
    };
    let items = inputs
        .into_iter()
        .map(|input| {
            parse_entry_input(
                input,
                &repo.config().functional_currency,
                &repo.config().fiscal_calendar,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let batch = repo.save_draft_batch(workspace, label, items)?;
    Ok(repo.check_draft(&batch)?)
}

/// Check pending work in the exact order used by approval.
pub fn check(repo: &LibroRepo) -> Result<Vec<BatchReport>, StorageError> {
    repo.check_drafts(&repo.list_drafts()?)
}

#[derive(Serialize)]
pub struct LedgerLine {
    pub fiscal_year: u16,
    pub seq_no: u64,
    pub date: chrono::NaiveDate,
    pub account: String,
    pub description: String,
    pub side: Side,
    pub amount: String,
    pub running_balance: String,
}

/// Return the general ledger extract with the running functional balance of the selected prefix.
pub fn account_ledger(
    repo: &LibroRepo,
    book: &str,
    prefix: &str,
) -> Result<Vec<LedgerLine>, StorageError> {
    let mut rows = Vec::new();
    let mut net = 0_i128;
    for (seal, entry) in repo.list_journal(book, None)? {
        for line in entry
            .lines
            .into_iter()
            .filter(|l| l.account_id.starts_with(prefix))
        {
            let amount = line.functional_amount;
            net = match line.side {
                Side::Debit => net.checked_add(amount.minor_units),
                Side::Credit => net.checked_sub(amount.minor_units),
            }
            .ok_or(StorageError::ArithmeticOverflow)?;
            rows.push(LedgerLine {
                fiscal_year: seal.fiscal_year,
                seq_no: seal.seq_no,
                date: entry.posting_date,
                account: line.account_id,
                description: entry.description.clone(),
                side: line.side,
                amount: amount.format_decimal(),
                running_balance: Money::from_minor(net, &repo.config().functional_currency)
                    .format_decimal(),
            });
        }
    }
    Ok(rows)
}

/// Aggregate each side of the trial balance with checked minor-unit arithmetic.
pub fn balance_totals(rows: &[libro_storage::BalanceRow]) -> Result<(i128, i128), StorageError> {
    rows.iter()
        .try_fold((0_i128, 0_i128), |(debit, credit), r| {
            Ok((
                debit
                    .checked_add(r.debit)
                    .ok_or(StorageError::ArithmeticOverflow)?,
                credit
                    .checked_add(r.credit)
                    .ok_or(StorageError::ArithmeticOverflow)?,
            ))
        })
}
