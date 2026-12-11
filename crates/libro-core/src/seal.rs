use serde::{Deserialize, Serialize};

pub type HashHex = String;

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Immutable statutory seal record chaining an entry into a specific book's General Ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealRecord {
    pub book_id: String,
    pub fiscal_year: u16,
    pub seq_no: u64,
    pub entry_hash: HashHex,
    pub prev_chain_hash: HashHex,
    pub chain_hash: HashHex,
    pub sealed_at: i64,
    pub signer_pubkey: String,
    pub signature: String,
}

impl SealRecord {
    /// Deterministic payload hashed to compute `chain_hash` and signed with Ed25519.
    pub fn compute_chain_hash(
        book_id: &str,
        fiscal_year: u16,
        seq_no: u64,
        entry_hash: &str,
        prev_chain_hash: &str,
        sealed_at: i64,
    ) -> HashHex {
        let mut hasher = blake3::Hasher::new();
        hasher.update(book_id.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(&fiscal_year.to_be_bytes());
        hasher.update(&seq_no.to_be_bytes());
        hasher.update(entry_hash.as_bytes());
        hasher.update(prev_chain_hash.as_bytes());
        hasher.update(&sealed_at.to_be_bytes());
        hasher.finalize().to_hex().to_string()
    }
}
