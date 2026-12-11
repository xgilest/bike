use crate::{FrameType, StorageError, decode_frames};
use libro_core::{EconomicEvent, JournalEntry, SealRecord, from_cbor};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(crate) type Record = (EconomicEvent, JournalEntry, SealRecord);

pub(super) fn verify_segment(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if path.file_stem().and_then(|s| s.to_str()) != Some(blake3::hash(bytes).to_hex().as_str()) {
        return Err(StorageError::CorruptedFrame {
            path: path.into(),
            reason: "segment digest mismatch".into(),
        });
    }
    Ok(())
}

/// Packs contain the original segment frames, including during interrupted compaction.
pub(crate) fn read_records(root: &Path) -> Result<BTreeMap<String, Record>, StorageError> {
    let mut records = BTreeMap::new();
    for (dir, extension) in [("objects/packs", "pack"), ("objects/batches", "seg")] {
        for item in fs::read_dir(root.join(dir))? {
            let path = item?.path();
            if path.extension().and_then(|s| s.to_str()) != Some(extension) {
                continue;
            }
            let bytes = fs::read(&path)?;
            let corrupt = |reason: &str| StorageError::CorruptedFrame {
                path: path.clone(),
                reason: reason.into(),
            };
            if extension == "seg" {
                verify_segment(&path, &bytes)?;
            }
            let frames = decode_frames(&bytes, &path)?;
            for triple in frames.chunks(3) {
                let [
                    (FrameType::EconomicEvent, event),
                    (FrameType::JournalEntry, entry),
                    (FrameType::SealRecord, seal),
                ] = triple
                else {
                    return Err(corrupt("incomplete or misordered posting records"));
                };
                let record: Record = (from_cbor(event)?, from_cbor(entry)?, from_cbor(seal)?);
                if record.0.event_id != record.1.event_id
                    || record.1.canonical_hash()? != record.2.entry_hash
                {
                    return Err(corrupt("posting references do not match"));
                }
                match records.entry(record.2.chain_hash.clone()) {
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert(record);
                    }
                    std::collections::btree_map::Entry::Occupied(slot) if slot.get() != &record => {
                        return Err(corrupt("conflicting copies of posting"));
                    }
                    std::collections::btree_map::Entry::Occupied(_) => {}
                }
            }
        }
    }
    Ok(records)
}

/// Reconstruct commit order from each confirmed book tip, independent of fiscal dates.
pub(crate) fn committed_records(repo: &crate::LibroRepo) -> Result<Vec<Record>, StorageError> {
    let mut objects = read_records(&repo.root)?;
    let mut result = Vec::with_capacity(objects.len());
    for book in repo.config.books.keys() {
        let start = result.len();
        if let Some(head) = repo.read_head(book)? {
            let mut hash = head.chain_hash;
            while hash != libro_core::GENESIS_HASH {
                let record = objects.remove(&hash).ok_or_else(|| {
                    StorageError::History(format!("Missing seal {hash} for book {book}"))
                })?;
                if record.2.book_id != *book {
                    return Err(StorageError::History(format!(
                        "Unexpected book at seal {hash}"
                    )));
                }
                hash.clone_from(&record.2.prev_chain_hash);
                result.push(record);
            }
        }
        result[start..].reverse();
    }
    if !objects.is_empty() {
        return Err(StorageError::History(
            "Stored postings outside confirmed book history".into(),
        ));
    }
    Ok(result)
}
