use crate::{BookHead, FrameType, LibroRepo, StorageError, encode_frame, index};
use chrono::Utc;
use ed25519_dalek::Signer;
use libro_core::{EconomicEvent, GENESIS_HASH, JournalEntry, SealRecord};
use std::collections::{BTreeMap, BTreeSet};

impl LibroRepo {
    /// Seal each distinct entry once per applicable book. Retrying an identical batch
    /// returns only seals that had not already been committed.
    pub fn seal_batch(
        &self,
        items: &[(EconomicEvent, JournalEntry)],
        target_book: Option<&str>,
    ) -> Result<Vec<SealRecord>, StorageError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }

        let candidate_books: Vec<String> = match target_book {
            Some(b) => {
                if !self.config.books.contains_key(b) {
                    return Err(StorageError::UnknownBook(b.to_string()));
                }
                vec![b.to_string()]
            }
            None => self.config.books.keys().cloned().collect(),
        };

        let mut prepared = Vec::with_capacity(items.len());
        let mut hashes = BTreeSet::new();
        for (event, entry) in items {
            self.check_scope(entry)?;
            let fiscal_year = entry.fiscal_year()?;
            let entry_hash = entry.canonical_hash()?;
            if hashes.insert(entry_hash.clone()) {
                prepared.push((event, entry, fiscal_year, entry_hash));
            }
        }

        let signing_key = self.load_signing_key()?;
        let pubkey_hex = hex::encode(signing_key.verifying_key().to_bytes());
        let mut all_seals = Vec::new();

        let _guard = self.lock_for_publication()?;
        let posted = index::posted_books(&self.db, &hashes.iter().map(String::as_str).collect())?;
        let mut plans = Vec::new();
        for book_id in candidate_books {
            let book_items: Vec<_> = prepared
                .iter()
                .filter(|(_, entry, _, hash)| {
                    entry.book_scope.applies_to(&book_id)
                        && !posted
                            .get(hash)
                            .is_some_and(|books| books.contains(&book_id))
                })
                .collect();
            if book_items.is_empty() {
                continue;
            }
            let mut validator = self.validator(&book_id)?;
            for (event, entry, _, _) in &book_items {
                let report = validator.check(self, event, entry, None)?;
                if !report.valid {
                    return Err(StorageError::Rejected(report));
                }
            }
            plans.push((book_id, book_items));
        }
        for (book_id, book_items) in plans {
            #[cfg(test)]
            crate::recovery_tests::interrupt("locked", &book_id);

            let current_head = self.read_head(&book_id)?;
            let mut sequences = BTreeMap::new();
            if let Some(head) = &current_head {
                sequences.insert(head.fiscal_year, head.seq_no);
            }
            let mut prev_chain_hash = current_head
                .as_ref()
                .map_or_else(|| GENESIS_HASH.to_string(), |h| h.chain_hash.clone());

            let mut seg_bytes = Vec::with_capacity(book_items.len() * 512);
            let mut book_seals = Vec::with_capacity(book_items.len());

            for (event, entry, fiscal_year, entry_hash) in &book_items {
                let last = match sequences.entry(*fiscal_year) {
                    std::collections::btree_map::Entry::Occupied(slot) => slot.into_mut(),
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert(index::last_sequence(&self.db, &book_id, *fiscal_year)?)
                    }
                };
                let seq_no = last
                    .checked_add(1)
                    .ok_or(StorageError::ArithmeticOverflow)?;
                *last = seq_no;

                let sealed_at = Utc::now().timestamp_nanos_opt().unwrap_or(0);
                let chain_hash = SealRecord::compute_chain_hash(
                    &book_id,
                    *fiscal_year,
                    seq_no,
                    entry_hash,
                    &prev_chain_hash,
                    sealed_at,
                );
                let sig = signing_key.sign(chain_hash.as_bytes());

                let seal = SealRecord {
                    book_id: book_id.clone(),
                    fiscal_year: *fiscal_year,
                    seq_no,
                    entry_hash: entry_hash.clone(),
                    prev_chain_hash,
                    chain_hash: chain_hash.clone(),
                    sealed_at,
                    signer_pubkey: pubkey_hex.clone(),
                    signature: hex::encode(sig.to_bytes()),
                };

                seg_bytes.extend(encode_frame(FrameType::EconomicEvent, event)?);
                seg_bytes.extend(encode_frame(FrameType::JournalEntry, entry)?);
                seg_bytes.extend(encode_frame(FrameType::SealRecord, &seal)?);

                prev_chain_hash = chain_hash;
                book_seals.push(seal);
            }

            let index_rows: Vec<_> = book_items
                .iter()
                .zip(&book_seals)
                .map(|((event, entry, _, _), seal)| (*event, *entry, seal))
                .collect();
            let transaction = index::prepare_sealed_batch(&self.db, &index_rows)?;
            if let Some(last) = book_seals.last() {
                let next = BookHead {
                    book_id: book_id.clone(),
                    fiscal_year: last.fiscal_year,
                    seq_no: last.seq_no,
                    chain_hash: last.chain_hash.clone(),
                    last_batch_hash: blake3::hash(&seg_bytes).to_hex().to_string(),
                };
                self.publish_seal(current_head, next, &seg_bytes, transaction)?;
            }
            all_seals.extend(book_seals);
        }

        Ok(all_seals)
    }
}
