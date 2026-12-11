pub mod audit;
pub mod error;
pub mod frame;
pub mod index;

pub use audit::AuditReport;
pub use error::StorageError;
pub use frame::{FrameType, decode_frames, encode_frame};
pub use index::BalanceRow;

use crate::frame::{LockGuard, atomic_write};
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use libro_core::{
    Currency, DraftBatch, DraftEntry, EconomicEvent, GENESIS_HASH, HashHex, JournalEntry,
    SealRecord, from_cbor, to_canonical_cbor,
};
use rand::rngs::OsRng;
use redb::Database;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use uuid::Uuid;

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
    pub default_book: String,
    pub books: BTreeMap<String, BookConfig>,
    pub local_pubkey_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BookHead {
    pub book_id: String,
    pub fiscal_year: u16,
    pub seq_no: u64,
    pub chain_hash: HashHex,
    pub last_batch_hash: HashHex,
}

/// Plain-filesystem accounting repository (`.libro/`).
pub struct LibroRepo {
    pub root: PathBuf,
    pub config: RepoConfig,
    db: Database,
}

impl LibroRepo {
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
        let dot = Self::dot_dir(workspace_root);
        if dot.exists() {
            return Err(StorageError::RepoAlreadyExists(dot));
        }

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
            version: 1,
            entity_name,
            functional_currency: resolved_currency,
            default_book,
            books: book_map,
            local_pubkey_hex: pubkey_hex,
        };

        let config_bytes = to_canonical_cbor(&config)?;
        atomic_write(&dot.join("config.cbor"), &config_bytes)?;

        let db = index::open_or_create_redb(&dot.join("index/state.redb"))?;
        Ok(Self {
            root: dot,
            config,
            db,
        })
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
        let needs_rebuild = !db_path.exists();
        let db = index::open_or_create_redb(&db_path)?;

        let mut repo = Self {
            root: dot,
            config,
            db,
        };
        if needs_rebuild {
            repo.rebuild_index()?;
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

    /// Save a single pending entry as a 1-entry `DraftBatch` (Layer 1 — mutable, unnumbered).
    pub fn save_draft(
        &self,
        workspace: impl Into<String>,
        event: EconomicEvent,
        entry: JournalEntry,
    ) -> Result<DraftBatch, StorageError> {
        self.save_draft_batch(workspace, None, vec![(event, entry)])
    }

    /// Save a batch of pending entries into a single mutable `.cbor` file (1 `fsync` regardless of batch size).
    pub fn save_draft_batch(
        &self,
        workspace: impl Into<String>,
        label: Option<String>,
        items: Vec<(EconomicEvent, JournalEntry)>,
    ) -> Result<DraftBatch, StorageError> {
        let mut entries = Vec::with_capacity(items.len());
        for (event, entry) in items {
            let entry_hash = entry.canonical_hash()?;
            entries.push(DraftEntry {
                entry_id: Uuid::now_v7(),
                event,
                entry,
                entry_hash,
            });
        }
        let batch = DraftBatch {
            batch_id: Uuid::now_v7(),
            workspace: workspace.into(),
            label,
            entries,
            created_at: Utc::now().timestamp_nanos_opt().unwrap_or(0),
        };
        let bytes = to_canonical_cbor(&batch)?;
        let path = self
            .root
            .join("refs/drafts")
            .join(format!("{}.cbor", batch.batch_id));
        atomic_write(&path, &bytes)?;
        Ok(batch)
    }

    pub fn list_drafts(&self) -> Result<Vec<DraftBatch>, StorageError> {
        let dir = self.root.join("refs/drafts");
        let mut drafts = Vec::new();
        if !dir.exists() {
            return Ok(drafts);
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("cbor") {
                let bytes = fs::read(&path)?;
                let batch: DraftBatch = from_cbor(&bytes)?;
                drafts.push(batch);
            }
        }
        drafts.sort_by_key(|d| d.created_at);
        Ok(drafts)
    }

    pub fn get_draft(&self, id_prefix: &str) -> Result<DraftBatch, StorageError> {
        let drafts = self.list_drafts()?;
        let matches: Vec<DraftBatch> = drafts
            .into_iter()
            .filter(|d| d.batch_id.to_string().starts_with(id_prefix))
            .collect();
        let mut iter = matches.into_iter();
        match (iter.next(), iter.next()) {
            (Some(found), None) => Ok(found),
            _ => Err(StorageError::DraftNotFound(id_prefix.to_string())),
        }
    }

    pub fn remove_draft(&self, batch_id: Uuid) -> Result<(), StorageError> {
        let path = self
            .root
            .join("refs/drafts")
            .join(format!("{batch_id}.cbor"));
        if path.exists() {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// Read current HEAD for a book (if any entries have been sealed).
    pub fn read_head(&self, book_id: &str) -> Result<Option<BookHead>, StorageError> {
        let path = self.root.join("refs/books").join(format!("{book_id}.head"));
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(path)?;
        Ok(Some(from_cbor(&bytes)?))
    }

    /// Seal (approve) a single draft batch into all applicable books (or a single specific book).
    pub fn seal_draft(
        &self,
        batch: &DraftBatch,
        target_book: Option<&str>,
    ) -> Result<Vec<SealRecord>, StorageError> {
        self.seal_drafts(std::slice::from_ref(batch), target_book)
    }

    /// Seal (approve) one or more pending draft batches atomically per book.
    pub fn seal_drafts(
        &self,
        batches: &[DraftBatch],
        target_book: Option<&str>,
    ) -> Result<Vec<SealRecord>, StorageError> {
        if batches.is_empty() {
            return Ok(Vec::new());
        }
        let items: Vec<(EconomicEvent, JournalEntry)> = batches
            .iter()
            .flat_map(|b| b.entries.iter())
            .map(|e| (e.event.clone(), e.entry.clone()))
            .collect();
        let seals = self.seal_batch(&items, target_book)?;
        for b in batches {
            self.remove_draft(b.batch_id)?;
        }
        Ok(seals)
    }

    /// Seal a batch of `(EconomicEvent, JournalEntry)` pairs atomically per applicable book.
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
        for (event, entry) in items {
            let fiscal_year = entry.fiscal_year()?;
            let entry_hash = entry.canonical_hash()?;
            prepared.push((event, entry, fiscal_year, entry_hash));
        }

        let signing_key = self.load_signing_key()?;
        let pubkey_hex = hex::encode(signing_key.verifying_key().to_bytes());
        let mut all_seals = Vec::new();

        for book_id in candidate_books {
            let book_cfg = self
                .config
                .books
                .get(&book_id)
                .ok_or_else(|| StorageError::UnknownBook(book_id.clone()))?;

            let book_items: Vec<_> = prepared
                .iter()
                .filter(|(_, entry, _, _)| entry.book_scope.applies_to(&book_id))
                .collect();
            if book_items.is_empty() {
                continue;
            }

            for (_, entry, _, _) in &book_items {
                if book_cfg.closed_periods.contains(&entry.fiscal_period) {
                    return Err(StorageError::PeriodClosed(
                        entry.fiscal_period.clone(),
                        book_id,
                    ));
                }
            }

            let lock_path = self
                .root
                .join("refs/books")
                .join(format!("{book_id}.head.lock"));
            let _guard = LockGuard::acquire(lock_path, &book_id)?;

            let current_head = self.read_head(&book_id)?;
            let mut last_year = current_head.as_ref().map(|h| h.fiscal_year);
            let mut last_seq = current_head.as_ref().map_or(0, |h| h.seq_no);
            let mut prev_chain_hash =
                current_head.map_or_else(|| GENESIS_HASH.to_string(), |h| h.chain_hash);

            let mut seg_bytes = Vec::with_capacity(book_items.len() * 512);
            let mut book_seals = Vec::with_capacity(book_items.len());

            for (event, entry, fiscal_year, entry_hash) in &book_items {
                let seq_no = if last_year == Some(*fiscal_year) {
                    last_seq + 1
                } else {
                    1
                };
                last_year = Some(*fiscal_year);
                last_seq = seq_no;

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

            let batch_hash = blake3::hash(&seg_bytes).to_hex().to_string();
            let seg_path = self
                .root
                .join("objects/batches")
                .join(format!("{batch_hash}.seg"));
            if !seg_path.exists() {
                atomic_write(&seg_path, &seg_bytes)?;
            }

            if let Some(last_seal) = book_seals.last() {
                let new_head = BookHead {
                    book_id: book_id.clone(),
                    fiscal_year: last_seal.fiscal_year,
                    seq_no: last_seal.seq_no,
                    chain_hash: last_seal.chain_hash.clone(),
                    last_batch_hash: batch_hash,
                };
                let head_path = self.root.join("refs/books").join(format!("{book_id}.head"));
                atomic_write(&head_path, &to_canonical_cbor(&new_head)?)?;
            }

            let index_rows: Vec<(&EconomicEvent, &JournalEntry, &SealRecord)> = book_items
                .iter()
                .zip(book_seals.iter())
                .map(|((event, entry, _, _), seal)| (*event, *entry, seal))
                .collect();
            index::index_sealed_batch(&self.db, &index_rows)?;
            all_seals.extend(book_seals);
        }

        Ok(all_seals)
    }

    /// Rebuild the entire ephemeral `redb` index from immutable CBOR segments (`batches/` + `packs/`)
    /// in a single atomic `redb` write transaction.
    pub fn rebuild_index(&mut self) -> Result<usize, StorageError> {
        let db_path = self.root.join("index/state.redb");
        if db_path.exists() {
            fs::remove_file(&db_path)?;
        }
        self.db = index::open_or_create_redb(&db_path)?;

        let mut events: BTreeMap<Uuid, EconomicEvent> = BTreeMap::new();
        let mut entries: BTreeMap<HashHex, JournalEntry> = BTreeMap::new();
        let mut seals: Vec<SealRecord> = Vec::new();

        for sub in ["objects/packs", "objects/batches"] {
            let dir = self.root.join(sub);
            if !dir.exists() {
                continue;
            }
            for item in fs::read_dir(&dir)? {
                let path = item?.path();
                if !path.is_file() {
                    continue;
                }
                let mut bytes = Vec::new();
                File::open(&path)?.read_to_end(&mut bytes)?;
                for (ftype, payload) in decode_frames(&bytes, &path)? {
                    match ftype {
                        FrameType::EconomicEvent => {
                            let ev: EconomicEvent = from_cbor(&payload)?;
                            events.insert(ev.event_id, ev);
                        }
                        FrameType::JournalEntry => {
                            let je: JournalEntry = from_cbor(&payload)?;
                            let h = je.canonical_hash()?;
                            entries.insert(h, je);
                        }
                        FrameType::SealRecord => {
                            let sr: SealRecord = from_cbor(&payload)?;
                            seals.push(sr);
                        }
                    }
                }
            }
        }

        seals.sort_by_key(|s| (s.book_id.clone(), s.fiscal_year, s.seq_no));
        let mut rows = Vec::with_capacity(seals.len());
        for seal in &seals {
            if let Some(entry) = entries.get(&seal.entry_hash)
                && let Some(event) = events.get(&entry.event_id)
            {
                rows.push((event, entry, seal));
            }
        }
        index::index_sealed_batch(&self.db, &rows)?;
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

    /// Fetch a specific sealed entry by `book_id` + `seq_no` (e.g. for `libro reverse 12`).
    pub fn get_sealed_by_seq(
        &self,
        book_id: &str,
        seq_no: u64,
    ) -> Result<(SealRecord, JournalEntry, EconomicEvent), StorageError> {
        index::get_sealed_by_seq(&self.db, book_id, seq_no)
    }

    /// Close a fiscal period for a book so no new entries can be sealed into it.
    pub fn close_period(&mut self, book_id: &str, period: &str) -> Result<(), StorageError> {
        libro_core::parse_fiscal_year(period)?;
        let book = self
            .config
            .books
            .get_mut(book_id)
            .ok_or_else(|| StorageError::UnknownBook(book_id.to_string()))?;
        book.closed_periods.insert(period.to_string());
        self.save_config()
    }

    /// Compact all immutable batch segments into a single pack file.
    pub fn compact_batches(&self, pack_name: &str) -> Result<(PathBuf, usize), StorageError> {
        let batches_dir = self.root.join("objects/batches");
        let mut combined = Vec::new();
        let mut count = 0usize;
        let mut paths = Vec::new();

        for item in fs::read_dir(&batches_dir)? {
            let p = item?.path();
            if p.extension().and_then(|s| s.to_str()) == Some("seg") {
                paths.push(p);
            }
        }
        paths.sort();

        for p in &paths {
            let bytes = fs::read(p)?;
            let _ = decode_frames(&bytes, p)?;
            combined.extend_from_slice(&bytes);
            count += 1;
        }

        let pack_path = self
            .root
            .join("objects/packs")
            .join(format!("{pack_name}.pack"));
        atomic_write(&pack_path, &combined)?;

        for p in paths {
            fs::remove_file(p)?;
        }
        Ok((pack_path, count))
    }

    /// Full cryptographic & statutory integrity audit of a book.
    pub fn audit_book(&self, book_id: &str) -> Result<AuditReport, StorageError> {
        audit::audit_book(self, book_id)
    }
}
