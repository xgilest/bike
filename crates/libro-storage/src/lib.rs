pub mod audit;
mod compact;
mod drafts;
pub mod error;
pub mod frame;
pub mod index;
mod legacy_recovery;
mod master;
mod objects;
mod posting;
mod recovery;
#[cfg(test)]
#[path = "recovery_tests.rs"]
mod recovery_tests;
mod validation;

pub use audit::AuditReport;
pub use error::StorageError;
pub use frame::{FrameType, decode_frames, encode_frame};
pub use index::BalanceRow;
pub use validation::{BatchReport, EntryReport};

use crate::frame::atomic_write;
use ed25519_dalek::SigningKey;
use libro_core::{
    Currency, EconomicEvent, FiscalCalendar, FiscalPeriod, HashHex, JournalEntry, MasterDataEvent,
    SealRecord, from_cbor, to_canonical_cbor,
};
use rand::rngs::OsRng;
use redb::Database;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookConfig {
    pub book_id: String,
    pub pack_id: String,
    #[serde(default)]
    pub closed_periods: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoConfig {
    pub version: u32,
    pub entity_name: String,
    pub functional_currency: Currency,
    #[serde(default)]
    pub fiscal_calendar: FiscalCalendar,
    pub default_book: String,
    pub books: BTreeMap<String, BookConfig>,
    pub local_pubkey_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookHead {
    pub book_id: String,
    pub fiscal_year: u16,
    pub seq_no: u64,
    pub chain_hash: HashHex,
    pub last_batch_hash: HashHex,
}

/// Plain-filesystem accounting repository (`.libro/`).
pub struct LibroRepo {
    root: PathBuf,
    config: RepoConfig,
    db: Database,
}

impl LibroRepo {
    /// Configuration used by all operations on this repository handle.
    pub fn config(&self) -> &RepoConfig {
        &self.config
    }

    /// Filesystem location of this ledger.
    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dot_dir(workspace_root: &Path) -> PathBuf {
        workspace_root.join(".libro")
    }

    /// Initialize a new `.libro/` repository on a plain filesystem.
    pub fn init(
        workspace_root: &Path,
        entity_name: String,
        functional_currency: &str,
        books: Vec<(String, String)>,
    ) -> Result<Self, StorageError> {
        Self::init_with_calendar(
            workspace_root,
            entity_name,
            functional_currency,
            FiscalCalendar::default(),
            books,
        )
    }

    /// Initialize a new `.libro/` repository with an explicit `FiscalCalendar` and seeded statutory accounts.
    pub fn init_with_calendar(
        workspace_root: &Path,
        entity_name: String,
        functional_currency: &str,
        fiscal_calendar: FiscalCalendar,
        books: Vec<(String, String)>,
    ) -> Result<Self, StorageError> {
        let dot = Self::dot_dir(workspace_root);
        if dot.exists() {
            return Err(StorageError::RepoAlreadyExists(dot));
        }

        let mut loaded_packs = Vec::with_capacity(books.len());
        for (book_id, pack_id) in &books {
            loaded_packs.push((
                book_id.clone(),
                libro_rules::JurisdictionPack::load(pack_id)?,
            ));
        }
        fs::create_dir_all(dot.join("objects/master"))?;
        fs::create_dir_all(dot.join("objects/batches"))?;
        fs::create_dir_all(dot.join("objects/packs"))?;
        fs::create_dir_all(dot.join("refs/books"))?;
        fs::create_dir_all(dot.join("refs/drafts"))?;
        fs::create_dir_all(dot.join("keys"))?;
        fs::create_dir_all(dot.join("index"))?;

        let signing_key = SigningKey::generate(&mut OsRng);
        let pubkey_hex = hex::encode(signing_key.verifying_key().to_bytes());
        atomic_write(&dot.join("keys/local.key"), &signing_key.to_bytes())?;

        let mut book_map = BTreeMap::new();
        let default_book = books
            .first()
            .map_or_else(|| "main".into(), |(id, _)| id.clone());

        for (book_id, pack_id) in books {
            book_map.insert(
                book_id.clone(),
                BookConfig {
                    book_id,
                    pack_id,
                    closed_periods: BTreeSet::new(),
                },
            );
        }

        let resolved_currency = Currency::resolve(functional_currency)?;
        let config = RepoConfig {
            version: 2,
            entity_name,
            functional_currency: resolved_currency,
            fiscal_calendar,
            default_book,
            books: book_map,
            local_pubkey_hex: pubkey_hex,
        };

        let config_bytes = to_canonical_cbor(&config)?;
        atomic_write(&dot.join("config.cbor"), &config_bytes)?;

        let db = index::open_or_create_redb(&dot.join("index/state.redb"))?;
        let repo = Self {
            root: dot,
            config,
            db,
        };

        let mut seed_events = Vec::new();
        for (book_id, pack) in &loaded_packs {
            for acct in pack.seed_account_records(book_id) {
                seed_events.push(MasterDataEvent::UpsertAccount(acct));
            }
            for tax in pack.seed_tax_records(book_id) {
                seed_events.push(MasterDataEvent::UpsertTaxCode(tax));
            }
        }
        repo.record_master_events(&seed_events)?;
        Ok(repo)
    }

    /// Open an existing `.libro/` repository. Automatically rebuilds `state.redb` if missing.
    pub fn open(workspace_root: &Path) -> Result<Self, StorageError> {
        let dot = Self::dot_dir(workspace_root);
        let cfg_path = dot.join("config.cbor");
        if !cfg_path.exists() {
            return Err(StorageError::RepoNotFound(dot));
        }

        let cfg_bytes = fs::read(&cfg_path)?;
        let config: RepoConfig = from_cbor(&cfg_bytes)?;

        let db_path = dot.join("index/state.redb");
        let rebuild_marker = dot.join("index/rebuild.pending");
        if !db_path.try_exists()? {
            atomic_write(&rebuild_marker, &[])?;
        }
        let db = index::open_or_create_redb(&db_path)?;
        let mut repo = Self {
            root: dot,
            config,
            db,
        };
        repo.recover_seal()?;
        repo.recover_legacy_locks()?;
        if rebuild_marker.try_exists()? {
            repo.rebuild_index()?;
            frame::remove_durable(&rebuild_marker)?;
        }
        Ok(repo)
    }

    fn load_signing_key(&self) -> Result<SigningKey, StorageError> {
        let bytes = fs::read(self.root.join("keys/local.key"))?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| StorageError::Crypto("invalid local.key length".into()))?;
        Ok(SigningKey::from_bytes(&arr))
    }

    fn save_config(&self) -> Result<(), StorageError> {
        let bytes = to_canonical_cbor(&self.config)?;
        atomic_write(&self.root.join("config.cbor"), &bytes)
    }

    /// Read current HEAD for a book (if any entries have been sealed).
    pub fn read_head(&self, book_id: &str) -> Result<Option<BookHead>, StorageError> {
        let path = self.root.join("refs/books").join(format!("{book_id}.head"));
        if !path.try_exists()? {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        Ok(Some(from_cbor(&bytes)?))
    }

    /// Rebuild the entire ephemeral `redb` index from immutable CBOR segments (`batches/` + `packs/`)
    /// in a single atomic `redb` write transaction.
    pub fn rebuild_index(&mut self) -> Result<usize, StorageError> {
        let records = objects::committed_records(self)?;
        let rows: Vec<_> = records
            .iter()
            .map(|(event, entry, seal)| (event, entry, seal))
            .collect();
        index::replace_index(&self.db, &rows)?;
        self.replay_master_data()?;
        Ok(rows.len())
    }

    pub fn has_evidence(
        &self,
        book_id: &str,
        evidence_hash: &str,
    ) -> Result<Option<HashHex>, StorageError> {
        index::has_evidence(&self.db, book_id, evidence_hash)
    }

    pub fn account_prefix_balance(
        &self,
        book_id: &str,
        account_prefix: &str,
        up_to_period: Option<&str>,
    ) -> Result<(i128, i128), StorageError> {
        index::account_prefix_balance(&self.db, book_id, account_prefix, up_to_period)
    }

    pub fn trial_balance(
        &self,
        book_id: &str,
        up_to_period: Option<&str>,
    ) -> Result<Vec<BalanceRow>, StorageError> {
        index::trial_balance(&self.db, book_id, up_to_period)
    }

    pub fn list_journal(
        &self,
        book_id: &str,
        period_filter: Option<&str>,
    ) -> Result<Vec<(SealRecord, JournalEntry)>, StorageError> {
        index::list_journal(&self.db, book_id, period_filter)
    }

    /// Fetch a specific sealed entry by book, fiscal year and annual sequence number.
    pub fn get_sealed_by_seq(
        &self,
        book_id: &str,
        fiscal_year: u16,
        seq_no: u64,
    ) -> Result<(SealRecord, JournalEntry, EconomicEvent), StorageError> {
        index::get_sealed_by_seq(&self.db, book_id, fiscal_year, seq_no)
    }

    /// Close a fiscal period for a book so no new entries can be sealed into it.
    pub fn close_period(&mut self, book_id: &str, period: &str) -> Result<(), StorageError> {
        let parsed = FiscalPeriod::parse(period)?;
        let book = self
            .config
            .books
            .get_mut(book_id)
            .ok_or_else(|| StorageError::UnknownBook(book_id.to_string()))?;
        book.closed_periods.insert(parsed.as_canonical_str());
        self.save_config()
    }

    /// Full cryptographic & statutory integrity audit of a book.
    pub fn audit_book(&self, book_id: &str) -> Result<AuditReport, StorageError> {
        audit::audit_book(self, book_id)
    }
}
