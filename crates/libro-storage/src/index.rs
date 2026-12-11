use crate::StorageError;
use libro_core::{
    AccountRecord, CounterpartyRecord, DimensionRecord, EconomicEvent, HashHex, JournalEntry,
    MasterDataEvent, SealRecord, Side, TaxCodeRecord, from_cbor, to_canonical_cbor,
};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use uuid::Uuid;

const ACCOUNT_BALANCES: TableDefinition<&str, &[u8]> = TableDefinition::new("account_balances");
const EVIDENCE_INDEX: TableDefinition<&str, &str> = TableDefinition::new("evidence_index");
const IDEMPOTENCY_INDEX: TableDefinition<&str, &str> = TableDefinition::new("idempotency_index");
const SEAL_BY_SEQ: TableDefinition<&str, &[u8]> = TableDefinition::new("seal_by_seq");
const ENTRY_BY_HASH: TableDefinition<&str, &[u8]> = TableDefinition::new("entry_by_hash");
const EVENT_BY_ID: TableDefinition<&str, &[u8]> = TableDefinition::new("event_by_id");
const ACCOUNTS: TableDefinition<&str, &[u8]> = TableDefinition::new("accounts");
const COUNTERPARTIES: TableDefinition<&str, &[u8]> = TableDefinition::new("counterparties");
const DIMENSIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("dimensions");
const DIMENSION_KEYS: TableDefinition<&str, u8> = TableDefinition::new("dimension_keys");
const TAX_CODES: TableDefinition<&str, &[u8]> = TableDefinition::new("tax_codes");
const TAX_PLAN_BOOKS: TableDefinition<&str, u8> = TableDefinition::new("tax_plan_books");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceRow {
    pub account_id: String,
    pub debit: i128,
    pub credit: i128,
    pub net: i128,
}

pub(crate) fn open_or_create_redb(path: &Path) -> Result<Database, StorageError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let db = Database::create(path).map_err(|e| StorageError::Redb(e.to_string()))?;
    let txn = db
        .begin_write()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    {
        let _ = txn.open_table(ACCOUNT_BALANCES);
        let _ = txn.open_table(EVIDENCE_INDEX);
        let _ = txn.open_table(IDEMPOTENCY_INDEX);
        let _ = txn.open_table(SEAL_BY_SEQ);
        let _ = txn.open_table(ENTRY_BY_HASH);
        let _ = txn.open_table(EVENT_BY_ID);
        let _ = txn.open_table(ACCOUNTS);
        let _ = txn.open_table(COUNTERPARTIES);
        let _ = txn.open_table(DIMENSIONS);
        let _ = txn.open_table(DIMENSION_KEYS);
        let _ = txn.open_table(TAX_CODES);
        let _ = txn.open_table(TAX_PLAN_BOOKS);
    }
    txn.commit()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    Ok(db)
}

pub(crate) fn posted_books(
    db: &Database,
    hashes: &std::collections::BTreeSet<&str>,
) -> Result<BTreeMap<String, std::collections::BTreeSet<String>>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let entries = txn
        .open_table(ENTRY_BY_HASH)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let mut posted = BTreeMap::new();
    for hash in hashes {
        if entries
            .get(*hash)
            .map_err(|e| StorageError::Redb(e.to_string()))?
            .is_some()
        {
            posted.insert((*hash).to_owned(), std::collections::BTreeSet::new());
        }
    }
    if !posted.is_empty() {
        let seals = txn
            .open_table(SEAL_BY_SEQ)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        for row in seals
            .iter()
            .map_err(|e| StorageError::Redb(e.to_string()))?
        {
            let (_, bytes) = row.map_err(|e| StorageError::Redb(e.to_string()))?;
            let seal: SealRecord = from_cbor(bytes.value())?;
            if let Some(books) = posted.get_mut(&seal.entry_hash) {
                books.insert(seal.book_id);
            }
        }
    }
    Ok(posted)
}

pub(crate) fn last_sequence(db: &Database, book: &str, year: u16) -> Result<u64, StorageError> {
    let err = |e: redb::StorageError| StorageError::Redb(e.to_string());
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let table = txn
        .open_table(SEAL_BY_SEQ)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let prefix = format!("{book}|{year:04}|");
    let end = format!("{prefix}~");
    let last = table
        .range(prefix.as_str()..end.as_str())
        .map_err(err)?
        .next_back()
        .transpose()
        .map_err(err)?;
    last.map_or(Ok(0), |(_, value)| {
        Ok(from_cbor::<SealRecord>(value.value())?.seq_no)
    })
}

/// Prepare and check the whole index update before publishing the official book tip.
pub(crate) fn prepare_sealed_batch(
    db: &Database,
    rows: &[(&EconomicEvent, &JournalEntry, &SealRecord)],
) -> Result<redb::WriteTransaction, StorageError> {
    let txn = db
        .begin_write()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    write_rows(&txn, rows)?;
    Ok(txn)
}

pub(crate) fn replace_index(
    db: &Database,
    rows: &[(&EconomicEvent, &JournalEntry, &SealRecord)],
) -> Result<(), StorageError> {
    let txn = db
        .begin_write()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    for table in [
        EVENT_BY_ID,
        ENTRY_BY_HASH,
        SEAL_BY_SEQ,
        ACCOUNT_BALANCES,
        ACCOUNTS,
        COUNTERPARTIES,
        DIMENSIONS,
    ] {
        txn.delete_table(table)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
    }
    for table in [EVIDENCE_INDEX, IDEMPOTENCY_INDEX] {
        txn.delete_table(table)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
    }
    txn.delete_table(DIMENSION_KEYS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let _ = txn.open_table(ACCOUNTS);
    let _ = txn.open_table(COUNTERPARTIES);
    let _ = txn.open_table(DIMENSIONS);
    let _ = txn.open_table(DIMENSION_KEYS);
    write_rows(&txn, rows)?;
    txn.commit().map_err(|e| StorageError::Redb(e.to_string()))
}

fn write_rows(
    txn: &redb::WriteTransaction,
    rows: &[(&EconomicEvent, &JournalEntry, &SealRecord)],
) -> Result<(), StorageError> {
    {
        let mut ev_tbl = txn
            .open_table(EVENT_BY_ID)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut entry_tbl = txn
            .open_table(ENTRY_BY_HASH)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut seal_tbl = txn
            .open_table(SEAL_BY_SEQ)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut evid_tbl = txn
            .open_table(EVIDENCE_INDEX)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut idemp_tbl = txn
            .open_table(IDEMPOTENCY_INDEX)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut bal_tbl = txn
            .open_table(ACCOUNT_BALANCES)
            .map_err(|e| StorageError::Redb(e.to_string()))?;

        let mut balance_deltas: BTreeMap<String, (i128, i128)> = BTreeMap::new();

        for (event, entry, seal) in rows {
            let ev_key = event.event_id.to_string();
            let ev_bytes = to_canonical_cbor(event)?;
            ev_tbl
                .insert(ev_key.as_str(), ev_bytes.as_slice())
                .map_err(|e| StorageError::Redb(e.to_string()))?;

            let entry_bytes = to_canonical_cbor(entry)?;
            entry_tbl
                .insert(seal.entry_hash.as_str(), entry_bytes.as_slice())
                .map_err(|e| StorageError::Redb(e.to_string()))?;

            let seq_key = format!(
                "{}|{:04}|{:020}",
                seal.book_id, seal.fiscal_year, seal.seq_no
            );
            let seal_bytes = to_canonical_cbor(seal)?;
            if seal_tbl
                .insert(seq_key.as_str(), seal_bytes.as_slice())
                .map_err(|e| StorageError::Redb(e.to_string()))?
                .is_some()
            {
                return Err(StorageError::History(format!(
                    "Duplicate sequence {seq_key}"
                )));
            }

            for ev in &event.evidence {
                let k = format!("{}|{}", seal.book_id, ev.hash);
                evid_tbl
                    .insert(k.as_str(), seal.entry_hash.as_str())
                    .map_err(|e| StorageError::Redb(e.to_string()))?;
            }

            if let Some(key) = &event.idempotency_key {
                let k = format!("{}|{key}", seal.book_id);
                idemp_tbl
                    .insert(k.as_str(), seal.entry_hash.as_str())
                    .map_err(|e| StorageError::Redb(e.to_string()))?;
            }

            let period_str = entry.fiscal_period.as_canonical_str();
            for line in &entry.lines {
                let k = format!("{}|{}|{}", seal.book_id, period_str, line.account_id);
                let slot = balance_deltas.entry(k).or_insert((0, 0));
                match line.side {
                    Side::Debit => {
                        slot.0 = slot
                            .0
                            .checked_add(line.functional_amount.minor_units)
                            .ok_or(StorageError::ArithmeticOverflow)?;
                    }
                    Side::Credit => {
                        slot.1 = slot
                            .1
                            .checked_add(line.functional_amount.minor_units)
                            .ok_or(StorageError::ArithmeticOverflow)?;
                    }
                }
            }
        }

        for (bal_key, (delta_d, delta_c)) in balance_deltas {
            let (existing_d, existing_c): (i128, i128) = match bal_tbl
                .get(bal_key.as_str())
                .map_err(|e| StorageError::Redb(e.to_string()))?
            {
                Some(v) => from_cbor(v.value())?,
                None => (0, 0),
            };
            let debit = existing_d
                .checked_add(delta_d)
                .ok_or(StorageError::ArithmeticOverflow)?;
            let credit = existing_c
                .checked_add(delta_c)
                .ok_or(StorageError::ArithmeticOverflow)?;
            let updated = to_canonical_cbor(&(debit, credit))?;
            bal_tbl
                .insert(bal_key.as_str(), updated.as_slice())
                .map_err(|e| StorageError::Redb(e.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn has_evidence(
    db: &Database,
    book_id: &str,
    evidence_hash: &str,
) -> Result<Option<HashHex>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(EVIDENCE_INDEX)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = format!("{book_id}|{evidence_hash}");
    let res = tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
        .map(|v| v.value().to_string());
    Ok(res)
}

pub(crate) fn account_prefix_balance(
    db: &Database,
    book_id: &str,
    account_prefix: &str,
    up_to_period: Option<&str>,
) -> Result<(i128, i128), StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(ACCOUNT_BALANCES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;

    let book_prefix = format!("{book_id}|");
    let mut total_d = 0i128;
    let mut total_c = 0i128;

    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (k, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        let key = k.value();
        if !key.starts_with(&book_prefix) {
            continue;
        }
        let parts: Vec<&str> = key.split('|').collect();
        if parts.len() != 3 {
            continue;
        }
        let period = parts[1];
        let acct = parts[2];
        if let Some(max_p) = up_to_period
            && period > max_p
        {
            continue;
        }
        if acct.starts_with(account_prefix) {
            let (d, c): (i128, i128) = from_cbor(v.value())?;
            total_d = total_d
                .checked_add(d)
                .ok_or(StorageError::ArithmeticOverflow)?;
            total_c = total_c
                .checked_add(c)
                .ok_or(StorageError::ArithmeticOverflow)?;
        }
    }
    Ok((total_d, total_c))
}

pub(crate) fn trial_balance(
    db: &Database,
    book_id: &str,
    up_to_period: Option<&str>,
) -> Result<Vec<BalanceRow>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(ACCOUNT_BALANCES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;

    let book_prefix = format!("{book_id}|");
    let mut agg: BTreeMap<String, (i128, i128)> = BTreeMap::new();

    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (key_guard, val_guard) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        let key = key_guard.value();
        if !key.starts_with(&book_prefix) {
            continue;
        }
        let parts: Vec<&str> = key.split('|').collect();
        if parts.len() != 3 {
            continue;
        }
        let period = parts[1];
        let acct = parts[2];
        if let Some(max_p) = up_to_period
            && period > max_p
        {
            continue;
        }
        let (debit, credit): (i128, i128) = from_cbor(val_guard.value())?;
        let slot = agg.entry(acct.to_string()).or_insert((0, 0));
        slot.0 = slot
            .0
            .checked_add(debit)
            .ok_or(StorageError::ArithmeticOverflow)?;
        slot.1 = slot
            .1
            .checked_add(credit)
            .ok_or(StorageError::ArithmeticOverflow)?;
    }

    let mut rows = Vec::with_capacity(agg.len());
    for (account_id, (debit, credit)) in agg {
        let net = debit
            .checked_sub(credit)
            .ok_or(StorageError::ArithmeticOverflow)?;
        rows.push(BalanceRow {
            account_id,
            debit,
            credit,
            net,
        });
    }
    Ok(rows)
}

pub(crate) fn list_journal(
    db: &Database,
    book_id: &str,
    period_filter: Option<&str>,
) -> Result<Vec<(SealRecord, JournalEntry)>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let seal_tbl = txn
        .open_table(SEAL_BY_SEQ)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let entry_tbl = txn
        .open_table(ENTRY_BY_HASH)
        .map_err(|e| StorageError::Redb(e.to_string()))?;

    let prefix = format!("{book_id}|");
    let mut out = Vec::new();

    for item in seal_tbl
        .iter()
        .map_err(|e| StorageError::Redb(e.to_string()))?
    {
        let (k, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        if !k.value().starts_with(&prefix) {
            continue;
        }
        let seal: SealRecord = from_cbor(v.value())?;
        if let Some(entry_val) = entry_tbl
            .get(seal.entry_hash.as_str())
            .map_err(|e| StorageError::Redb(e.to_string()))?
        {
            let entry: JournalEntry = from_cbor(entry_val.value())?;
            if let Some(pf) = period_filter
                && entry.fiscal_period.as_canonical_str() != pf
            {
                continue;
            }
            out.push((seal, entry));
        }
    }
    Ok(out)
}

pub(crate) fn get_sealed_by_seq(
    db: &Database,
    book_id: &str,
    fiscal_year: u16,
    seq_no: u64,
) -> Result<(SealRecord, JournalEntry, EconomicEvent), StorageError> {
    let missing = || StorageError::EntryNotFound {
        book_id: book_id.to_string(),
        fiscal_year,
        seq_no,
    };
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let read = |table: TableDefinition<&str, &[u8]>, key: &str| -> Result<Vec<u8>, StorageError> {
        let tbl = txn
            .open_table(table)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let bytes = tbl
            .get(key)
            .map_err(|e| StorageError::Redb(e.to_string()))?
            .ok_or_else(missing)?;
        Ok(bytes.value().to_vec())
    };
    let seal: SealRecord = from_cbor(&read(
        SEAL_BY_SEQ,
        &format!("{book_id}|{fiscal_year:04}|{seq_no:020}"),
    )?)?;
    let entry: JournalEntry = from_cbor(&read(ENTRY_BY_HASH, &seal.entry_hash)?)?;
    let event = from_cbor(&read(EVENT_BY_ID, &entry.event_id.to_string())?)?;
    Ok((seal, entry, event))
}

pub(crate) fn has_idempotency_key(
    db: &Database,
    book_id: &str,
    key: &str,
) -> Result<Option<HashHex>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(IDEMPOTENCY_INDEX)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = format!("{book_id}|{key}");
    let res = tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
        .map(|v| v.value().to_string());
    Ok(res)
}

pub(crate) fn apply_master_events(
    db: &Database,
    events: &[MasterDataEvent],
) -> Result<(), StorageError> {
    if events.is_empty() {
        return Ok(());
    }
    let txn = db
        .begin_write()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    {
        let mut acct_tbl = txn
            .open_table(ACCOUNTS)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut cp_tbl = txn
            .open_table(COUNTERPARTIES)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut dim_tbl = txn
            .open_table(DIMENSIONS)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut dim_keys_tbl = txn
            .open_table(DIMENSION_KEYS)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut tax_tbl = txn
            .open_table(TAX_CODES)
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        let mut tax_books_tbl = txn
            .open_table(TAX_PLAN_BOOKS)
            .map_err(|e| StorageError::Redb(e.to_string()))?;

        for ev in events {
            match ev {
                MasterDataEvent::UpsertAccount(acct) => {
                    let k = format!("{}|{}", acct.book_id, acct.code);
                    let bytes = to_canonical_cbor(acct)?;
                    acct_tbl
                        .insert(k.as_str(), bytes.as_slice())
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                }
                MasterDataEvent::UpsertCounterparty(cp) => {
                    let k = cp.counterparty_id.to_string();
                    let bytes = to_canonical_cbor(cp)?;
                    cp_tbl
                        .insert(k.as_str(), bytes.as_slice())
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                }
                MasterDataEvent::UpsertDimension(dim) => {
                    let k = format!("{}|{}", dim.key, dim.value);
                    let bytes = to_canonical_cbor(dim)?;
                    dim_tbl
                        .insert(k.as_str(), bytes.as_slice())
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                    dim_keys_tbl
                        .insert(dim.key.as_str(), 1u8)
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                }
                MasterDataEvent::UpsertTaxCode(tax) => {
                    let k = format!("{}|{}", tax.book_id, tax.code);
                    let bytes = to_canonical_cbor(tax)?;
                    tax_tbl
                        .insert(k.as_str(), bytes.as_slice())
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                    tax_books_tbl
                        .insert(tax.book_id.as_str(), 1u8)
                        .map_err(|e| StorageError::Redb(e.to_string()))?;
                }
            }
        }
    }
    txn.commit()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    Ok(())
}

pub(crate) fn get_account(
    db: &Database,
    book_id: &str,
    code: &str,
) -> Result<Option<AccountRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(ACCOUNTS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = format!("{book_id}|{code}");
    match tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
    {
        Some(v) => Ok(Some(from_cbor(v.value())?)),
        None => Ok(None),
    }
}

pub(crate) fn list_accounts(
    db: &Database,
    book_id: &str,
) -> Result<Vec<AccountRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(ACCOUNTS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let prefix = format!("{book_id}|");
    let mut out = Vec::new();
    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (k, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        if k.value().starts_with(&prefix) {
            out.push(from_cbor(v.value())?);
        }
    }
    Ok(out)
}

pub(crate) fn get_counterparty(
    db: &Database,
    id: Uuid,
) -> Result<Option<CounterpartyRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(COUNTERPARTIES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = id.to_string();
    match tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
    {
        Some(v) => Ok(Some(from_cbor(v.value())?)),
        None => Ok(None),
    }
}

pub(crate) fn list_counterparties(db: &Database) -> Result<Vec<CounterpartyRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(COUNTERPARTIES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let mut out = Vec::new();
    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (_, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        out.push(from_cbor(v.value())?);
    }
    Ok(out)
}

pub(crate) fn get_dimension(
    db: &Database,
    key: &str,
    value: &str,
) -> Result<Option<DimensionRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(DIMENSIONS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = format!("{key}|{value}");
    match tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
    {
        Some(v) => Ok(Some(from_cbor(v.value())?)),
        None => Ok(None),
    }
}

pub(crate) fn has_dimension_key(db: &Database, key: &str) -> Result<bool, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(DIMENSION_KEYS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    Ok(tbl
        .get(key)
        .map_err(|e| StorageError::Redb(e.to_string()))?
        .is_some())
}

pub(crate) fn list_dimensions(db: &Database) -> Result<Vec<DimensionRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(DIMENSIONS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let mut out = Vec::new();
    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (_, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        out.push(from_cbor(v.value())?);
    }
    Ok(out)
}

pub(crate) fn get_tax_code(
    db: &Database,
    book_id: &str,
    code: &str,
) -> Result<Option<TaxCodeRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(TAX_CODES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let k = format!("{book_id}|{code}");
    match tbl
        .get(k.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
    {
        Some(v) => Ok(Some(from_cbor(v.value())?)),
        None => Ok(None),
    }
}

pub(crate) fn has_tax_plan(db: &Database, book_id: &str) -> Result<bool, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(TAX_PLAN_BOOKS)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    Ok(tbl
        .get(book_id)
        .map_err(|e| StorageError::Redb(e.to_string()))?
        .is_some())
}

pub(crate) fn list_tax_codes(
    db: &Database,
    book_id: &str,
) -> Result<Vec<TaxCodeRecord>, StorageError> {
    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let tbl = txn
        .open_table(TAX_CODES)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let prefix = format!("{book_id}|");
    let mut out = Vec::new();
    for item in tbl.iter().map_err(|e| StorageError::Redb(e.to_string()))? {
        let (k, v) = item.map_err(|e| StorageError::Redb(e.to_string()))?;
        if k.value().starts_with(&prefix) {
            out.push(from_cbor(v.value())?);
        }
    }
    Ok(out)
}
