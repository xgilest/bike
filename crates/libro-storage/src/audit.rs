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
    let journal = repo.list_journal(book_id, None)?;

    let mut expected_prev = GENESIS_HASH.to_string();
    let mut last_year: Option<u16> = None;
    let mut expected_seq = 1u64;

    for (seal, entry) in &journal {
        let computed_entry_hash = entry.canonical_hash()?;
        if computed_entry_hash != seal.entry_hash {
            errors.push(format!(
                "Entry #{}: tampered entry_hash (expected {}, found {})",
                seal.seq_no, computed_entry_hash, seal.entry_hash
            ));
        }

        let kdiags = validate_kernel_entry(entry, &repo.config.functional_currency.code, None);
        for d in kdiags {
            errors.push(format!(
                "Entry #{}: {} ({})",
                seal.seq_no, d.message, d.rule_id
            ));
        }

        if last_year != Some(seal.fiscal_year) {
            expected_seq = 1;
            last_year = Some(seal.fiscal_year);
        }
        if seal.seq_no != expected_seq {
            errors.push(format!(
                "Sequence gap in fiscal year {}: expected #{}, found #{}",
                seal.fiscal_year, expected_seq, seal.seq_no
            ));
        }
        expected_seq += 1;

        if seal.prev_chain_hash != expected_prev {
            errors.push(format!(
                "Entry #{}: broken hash chain (prev_chain_hash mismatch)",
                seal.seq_no
            ));
        }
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

    if let Some(head) = repo.read_head(book_id)?
        && head.chain_hash != expected_prev
    {
        errors.push("Book HEAD pointer does not match the latest sealed entry.".into());
    }

    Ok(AuditReport {
        book_id: book_id.to_string(),
        valid: errors.is_empty(),
        total_entries: journal.len() as u64,
        head_chain_hash: expected_prev,
        errors,
    })
}
