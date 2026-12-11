use crate::{LibroRepo, StorageError};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use libro_core::{GENESIS_HASH, HashHex, SealRecord, validate_kernel_entry};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub book_id: String,
    pub valid: bool,
    pub total_entries: u64,
    pub head_chain_hash: HashHex,
    pub errors: Vec<String>,
}

/// Full cryptographic & statutory integrity audit of a book.
pub(crate) fn audit_book(repo: &LibroRepo, book_id: &str) -> Result<AuditReport, StorageError> {
    let mut errors = Vec::new();
    if !repo.config.books.contains_key(book_id) {
        return Err(StorageError::UnknownBook(book_id.into()));
    }
    let mut indexed: std::collections::BTreeMap<_, _> = repo
        .list_journal(book_id, None)?
        .into_iter()
        .map(|(seal, entry)| (seal.chain_hash.clone(), (seal, entry)))
        .collect();
    let mut successors = std::collections::BTreeMap::new();
    for (_, (_, entry, seal)) in crate::objects::read_records(&repo.root)? {
        if seal.book_id != book_id {
            continue;
        }
        if successors
            .insert(seal.prev_chain_hash.clone(), (seal, entry))
            .is_some()
        {
            errors.push("Conflicting successors in book history.".into());
        }
    }
    let mut expected_prev = GENESIS_HASH.to_string();
    let mut sequences = std::collections::BTreeMap::new();
    let mut total_entries = 0;
    let mut tip = None;
    while let Some((seal, entry)) = successors.remove(&expected_prev) {
        total_entries += 1;
        tip = Some((seal.fiscal_year, seal.seq_no));
        if !indexed
            .remove(&seal.chain_hash)
            .is_some_and(|(s, e)| s == seal && e == entry)
        {
            errors.push(format!(
                "Entry #{} differs from the local index.",
                seal.seq_no
            ));
        }
        let kdiags = validate_kernel_entry(&entry, &repo.config.functional_currency.code, None);
        for d in kdiags {
            errors.push(format!(
                "Entry #{}: {} ({})",
                seal.seq_no, d.message, d.rule_id
            ));
        }

        let last = sequences.entry(seal.fiscal_year).or_insert(0_u64);
        let expected_seq = last
            .checked_add(1)
            .ok_or(StorageError::ArithmeticOverflow)?;
        if seal.seq_no != expected_seq || entry.fiscal_year()? != seal.fiscal_year {
            errors.push(format!(
                "Invalid sequence or fiscal year at entry #{}.",
                seal.seq_no
            ));
        }
        *last = seal.seq_no;

        let recomputed_chain = SealRecord::compute_chain_hash(
            &seal.book_id,
            seal.fiscal_year,
            seal.seq_no,
            &seal.entry_hash,
            &seal.prev_chain_hash,
            seal.sealed_at,
        );
        if recomputed_chain != seal.chain_hash {
            errors.push(format!("Entry #{}: invalid chain_hash", seal.seq_no));
        }

        let pk_bytes =
            hex::decode(&seal.signer_pubkey).map_err(|e| StorageError::Crypto(e.to_string()))?;
        let sig_bytes =
            hex::decode(&seal.signature).map_err(|e| StorageError::Crypto(e.to_string()))?;
        let vk = VerifyingKey::from_bytes(
            &pk_bytes
                .try_into()
                .map_err(|_| StorageError::Crypto("invalid pubkey len".into()))?,
        )
        .map_err(|e| StorageError::Crypto(e.to_string()))?;
        let sig = Signature::from_bytes(
            &sig_bytes
                .try_into()
                .map_err(|_| StorageError::Crypto("invalid sig len".into()))?,
        );
        if vk.verify(seal.chain_hash.as_bytes(), &sig).is_err() {
            errors.push(format!(
                "Entry #{}: invalid Ed25519 cryptographic signature",
                seal.seq_no
            ));
        }

        expected_prev.clone_from(&seal.chain_hash);
    }

    if !successors.is_empty() || !indexed.is_empty() {
        errors
            .push("Stored objects and indexed book history do not form one complete chain.".into());
    }
    let head = repo.read_head(book_id)?;
    if head.as_ref().map(|h| (h.fiscal_year, h.seq_no)) != tip
        || head.is_some_and(|h| h.chain_hash != expected_prev || h.book_id != book_id)
    {
        errors.push("Book HEAD pointer does not match the latest stored entry.".into());
    }

    Ok(AuditReport {
        book_id: book_id.to_string(),
        valid: errors.is_empty(),
        total_entries,
        head_chain_hash: expected_prev,
        errors,
    })
}
