use crate::StorageError;
use libro_core::{
    EconomicEvent, HashHex, JournalEntry, SealRecord, Side, from_cbor, to_canonical_cbor,
};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const ACCOUNT_BALANCES: TableDefinition<&str, &[u8]> = TableDefinition::new("account_balances");
const EVIDENCE_INDEX: TableDefinition<&str, &str> = TableDefinition::new("evidence_index");
const SEAL_BY_SEQ: TableDefinition<&str, &[u8]> = TableDefinition::new("seal_by_seq");
const ENTRY_BY_HASH: TableDefinition<&str, &[u8]> = TableDefinition::new("entry_by_hash");
const EVENT_BY_ID: TableDefinition<&str, &[u8]> = TableDefinition::new("event_by_id");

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
        let _ = txn.open_table(SEAL_BY_SEQ);
        let _ = txn.open_table(ENTRY_BY_HASH);
        let _ = txn.open_table(EVENT_BY_ID);
    }
    txn.commit()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    Ok(db)
}

pub(crate) fn index_sealed_batch(
    db: &Database,
    rows: &[(&EconomicEvent, &JournalEntry, &SealRecord)],
) -> Result<(), StorageError> {
    if rows.is_empty() {
        return Ok(());
    }

    let txn = db
        .begin_write()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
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
            seal_tbl
                .insert(seq_key.as_str(), seal_bytes.as_slice())
                .map_err(|e| StorageError::Redb(e.to_string()))?;

            for ev in &event.evidence {
                let k = format!("{}|{}", seal.book_id, ev.hash);
                evid_tbl
                    .insert(k.as_str(), seal.entry_hash.as_str())
                    .map_err(|e| StorageError::Redb(e.to_string()))?;
            }

            for line in &entry.lines {
                let k = format!(
                    "{}|{}|{}",
                    seal.book_id, entry.fiscal_period, line.account_id
                );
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
    txn.commit()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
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
                && entry.fiscal_period != pf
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
    seq_no: u64,
) -> Result<(SealRecord, JournalEntry, EconomicEvent), StorageError> {
    let journal = list_journal(db, book_id, None)?;
    let (seal, entry) = journal
        .into_iter()
        .find(|(s, _)| s.seq_no == seq_no)
        .ok_or_else(|| StorageError::EntryNotFound {
            book_id: book_id.to_string(),
            seq_no,
        })?;

    let txn = db
        .begin_read()
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let ev_tbl = txn
        .open_table(EVENT_BY_ID)
        .map_err(|e| StorageError::Redb(e.to_string()))?;
    let ev_key = entry.event_id.to_string();
    let ev_bytes = ev_tbl
        .get(ev_key.as_str())
        .map_err(|e| StorageError::Redb(e.to_string()))?
        .ok_or_else(|| StorageError::EntryNotFound {
            book_id: book_id.to_string(),
            seq_no,
        })?;
    let event: EconomicEvent = from_cbor(ev_bytes.value())?;
    Ok((seal, entry, event))
}
