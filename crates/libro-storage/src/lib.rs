use chrono::Utc;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use libro_core::{
    Currency, DraftBatch, DraftEntry, EconomicEvent, GENESIS_HASH, HashHex, JournalEntry,
    SealRecord, Side, from_cbor, to_canonical_cbor, validate_kernel_entry,
};
use rand::rngs::OsRng;
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

const FRAME_MAGIC: [u8; 2] = *b"LB";

const ACCOUNT_BALANCES: TableDefinition<&str, &[u8]> = TableDefinition::new("account_balances");
const EVIDENCE_INDEX: TableDefinition<&str, &str> = TableDefinition::new("evidence_index");
const SEAL_BY_SEQ: TableDefinition<&str, &[u8]> = TableDefinition::new("seal_by_seq");
const ENTRY_BY_HASH: TableDefinition<&str, &[u8]> = TableDefinition::new("entry_by_hash");
const EVENT_BY_ID: TableDefinition<&str, &[u8]> = TableDefinition::new("event_by_id");

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("repository not found at {0} (run `libro init` first)")]
    RepoNotFound(PathBuf),
    #[error("repository already exists at {0}")]
    RepoAlreadyExists(PathBuf),
    #[error("book '{0}' is not configured in this repository")]
    UnknownBook(String),
    #[error("period '{0}' is closed for book '{1}'")]
    PeriodClosed(String, String),
    #[error("concurrent seal conflict on book '{0}': retry after sync")]
    LockContention(String),
    #[error("corrupted binary frame in {path}: {reason}")]
    CorruptedFrame { path: PathBuf, reason: String },
    #[error("draft '{0}' not found")]
    DraftNotFound(String),
    #[error("entry sequence #{seq_no} not found in book '{book_id}'")]
    EntryNotFound { book_id: String, seq_no: u64 },
    #[error("core error: {0}")]
    Core(#[from] libro_core::CoreError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("redb error: {0}")]
    Redb(String),
    #[error("cryptographic signature error: {0}")]
    Crypto(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    EconomicEvent = 1,
    JournalEntry = 2,
    SealRecord = 3,
}

impl TryFrom<u8> for FrameType {
    type Error = String;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(FrameType::EconomicEvent),
            2 => Ok(FrameType::JournalEntry),
            3 => Ok(FrameType::SealRecord),
            other => Err(format!("unknown frame type {other}")),
        }
    }
}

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceRow {
    pub account_id: String,
    pub debit: i128,
    pub credit: i128,
    pub net: i128,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub book_id: String,
    pub valid: bool,
    pub total_entries: u64,
    pub head_chain_hash: HashHex,
    pub errors: Vec<String>,
}

/// Encode a single binary frame:
/// [MAGIC 2B][LENGTH 4B BE][TYPE 1B][CBOR PAYLOAD][CRC32 4B BE]
pub fn encode_frame<T: Serialize>(
    frame_type: FrameType,
    payload: &T,
) -> Result<Vec<u8>, StorageError> {
    let cbor = to_canonical_cbor(payload)?;
    let len = cbor.len() as u32;
    let mut out = Vec::with_capacity(2 + 4 + 1 + cbor.len() + 4);
    out.extend_from_slice(&FRAME_MAGIC);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(frame_type as u8);
    out.extend_from_slice(&cbor);

    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&out[2..]);
    let crc = hasher.finalize();
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(out)
}

/// Decode all frames from a binary segment buffer, verifying MAGIC and CRC32 on every frame.
pub fn decode_frames(bytes: &[u8], path: &Path) -> Result<Vec<(FrameType, Vec<u8>)>, StorageError> {
    let mut frames = Vec::new();
    let mut cursor = 0usize;

    while cursor < bytes.len() {
        if cursor + 11 > bytes.len() {
            return Err(StorageError::CorruptedFrame {
                path: path.to_path_buf(),
                reason: "truncated frame header".into(),
            });
        }
        if bytes[cursor..cursor + 2] != FRAME_MAGIC {
            return Err(StorageError::CorruptedFrame {
                path: path.to_path_buf(),
                reason: "invalid frame magic".into(),
            });
        }
        let len_bytes: [u8; 4] =
            bytes[cursor + 2..cursor + 6]
                .try_into()
                .map_err(|_| StorageError::CorruptedFrame {
                    path: path.to_path_buf(),
                    reason: "invalid length slice".into(),
                })?;
        let len = u32::from_be_bytes(len_bytes) as usize;
        let ftype = FrameType::try_from(bytes[cursor + 6]).map_err(|reason| {
            StorageError::CorruptedFrame {
                path: path.to_path_buf(),
                reason,
            }
        })?;
        let payload_start = cursor + 7;
        let payload_end = payload_start + len;
        let crc_end = payload_end + 4;
        if crc_end > bytes.len() {
            return Err(StorageError::CorruptedFrame {
                path: path.to_path_buf(),
                reason: "truncated payload or CRC".into(),
            });
        }

        let crc_bytes: [u8; 4] =
            bytes[payload_end..crc_end]
                .try_into()
                .map_err(|_| StorageError::CorruptedFrame {
                    path: path.to_path_buf(),
                    reason: "invalid CRC slice".into(),
                })?;
        let stored_crc = u32::from_be_bytes(crc_bytes);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&bytes[cursor + 2..payload_end]);
        let computed_crc = hasher.finalize();
        if stored_crc != computed_crc {
            return Err(StorageError::CorruptedFrame {
                path: path.to_path_buf(),
                reason: format!("CRC32 mismatch: expected {computed_crc:#x}, got {stored_crc:#x}"),
            });
        }

        frames.push((ftype, bytes[payload_start..payload_end].to_vec()));
        cursor = crc_end;
    }

    Ok(frames)
}

/// Write bytes atomically to `target` via `.tmp` + `fsync` + `rename()`.
fn atomic_write(target: &Path, data: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension(format!("tmp.{}", Uuid::now_v7()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, target)?;
    Ok(())
}

/// POSIX / Windows exclusive lockfile guard (`O_CREAT` | `O_EXCL`).
struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    fn acquire(lock_path: PathBuf, book_id: &str) -> Result<Self, StorageError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|_| StorageError::LockContention(book_id.to_string()))?;
        Ok(Self { path: lock_path })
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Main filesystem-backed accounting repository (`.libro/`).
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

        // Generate local Ed25519 signing keypair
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

        let db = Self::open_or_create_redb(&dot.join("index/state.redb"))?;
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
        let db = Self::open_or_create_redb(&db_path)?;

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

    fn open_or_create_redb(path: &Path) -> Result<Database, StorageError> {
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
    /// Writes a single immutable multi-frame `.seg` file, advances `HEAD` once,
    /// and updates the local `redb` index in a single write transaction per book.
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
    ///
    /// Achieves high throughput by batching all frames into one immutable `.seg` file,
    /// advancing each book's `HEAD` once under an exclusive lockfile, and committing
    /// all index updates in a single `redb` transaction (3 `fsync`s total per book).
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

        // Pre-compute canonical entry hashes and fiscal years once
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

            // Reject the entire batch up front if any entry targets a closed period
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
            self.index_sealed_batch(&index_rows)?;
            all_seals.extend(book_seals);
        }

        Ok(all_seals)
    }

    fn index_sealed_batch(
        &self,
        rows: &[(&EconomicEvent, &JournalEntry, &SealRecord)],
    ) -> Result<(), StorageError> {
        if rows.is_empty() {
            return Ok(());
        }

        let txn = self
            .db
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

            // Aggregate account balance deltas in memory first to minimize redb lookups/writes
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
                        Side::Debit => slot.0 += line.functional_amount.minor_units,
                        Side::Credit => slot.1 += line.functional_amount.minor_units,
                    }
                }
            }

            for (bal_key, (delta_d, delta_c)) in balance_deltas {
                let (mut debit, mut credit): (i128, i128) = match bal_tbl
                    .get(bal_key.as_str())
                    .map_err(|e| StorageError::Redb(e.to_string()))?
                {
                    Some(v) => from_cbor(v.value())?,
                    None => (0, 0),
                };
                debit += delta_d;
                credit += delta_c;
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

    /// Rebuild the entire ephemeral `redb` index from immutable CBOR segments (`batches/` + `packs/`)
    /// in a single atomic `redb` write transaction.
    pub fn rebuild_index(&mut self) -> Result<usize, StorageError> {
        let db_path = self.root.join("index/state.redb");
        if db_path.exists() {
            fs::remove_file(&db_path)?;
        }
        self.db = Self::open_or_create_redb(&db_path)?;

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
        self.index_sealed_batch(&rows)?;
        Ok(rows.len())
    }

    /// Check if an evidence hash already exists in a book (duplicate invoice detection in < 10 µs).
    pub fn has_evidence(
        &self,
        book_id: &str,
        evidence_hash: &str,
    ) -> Result<Option<HashHex>, StorageError> {
        let txn = self
            .db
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

    /// Query cumulative net balance (Debit - Credit) for accounts matching `account_prefix` up to `up_to_period`.
    pub fn account_prefix_balance(
        &self,
        book_id: &str,
        account_prefix: &str,
        up_to_period: Option<&str>,
    ) -> Result<(i128, i128), StorageError> {
        let txn = self
            .db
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
                total_d += d;
                total_c += c;
            }
        }
        Ok((total_d, total_c))
    }

    /// Trial Balance (Balance de Sumas y Saldos) for a book, optionally filtered up to a period.
    pub fn trial_balance(
        &self,
        book_id: &str,
        up_to_period: Option<&str>,
    ) -> Result<Vec<BalanceRow>, StorageError> {
        let txn = self
            .db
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
            slot.0 += debit;
            slot.1 += credit;
        }

        Ok(agg
            .into_iter()
            .map(|(account_id, (debit, credit))| BalanceRow {
                account_id,
                debit,
                credit,
                net: debit - credit,
            })
            .collect())
    }

    /// List all sealed entries for a book in strict sequential order.
    pub fn list_journal(
        &self,
        book_id: &str,
        period_filter: Option<&str>,
    ) -> Result<Vec<(SealRecord, JournalEntry)>, StorageError> {
        let txn = self
            .db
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

    /// Fetch a specific sealed entry by `book_id` + `seq_no` (e.g. for `libro reverse 12`).
    pub fn get_sealed_by_seq(
        &self,
        book_id: &str,
        seq_no: u64,
    ) -> Result<(SealRecord, JournalEntry, EconomicEvent), StorageError> {
        let journal = self.list_journal(book_id, None)?;
        let (seal, entry) = journal
            .into_iter()
            .find(|(s, _)| s.seq_no == seq_no)
            .ok_or_else(|| StorageError::EntryNotFound {
                book_id: book_id.to_string(),
                seq_no,
            })?;

        let txn = self
            .db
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
            let _ = decode_frames(&bytes, p)?; // verify integrity before compacting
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
        let mut errors = Vec::new();
        let journal = self.list_journal(book_id, None)?;

        let mut expected_prev = GENESIS_HASH.to_string();
        let mut last_year: Option<u16> = None;
        let mut expected_seq = 1u64;

        for (seal, entry) in &journal {
            // 1. Verify canonical entry hash
            let computed_entry_hash = entry.canonical_hash()?;
            if computed_entry_hash != seal.entry_hash {
                errors.push(format!(
                    "Entry #{}: tampered entry_hash (expected {}, found {})",
                    seal.seq_no, computed_entry_hash, seal.entry_hash
                ));
            }

            // 2. Verify double-entry kernel invariants
            let kdiags = validate_kernel_entry(entry, &self.config.functional_currency.code, None);
            for d in kdiags {
                errors.push(format!(
                    "Entry #{}: {} ({})",
                    seal.seq_no, d.message, d.rule_id
                ));
            }

            // 3. Verify gapless monotonic numbering per fiscal year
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

            // 4. Verify hash chain link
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

            // 5. Verify Ed25519 signature
            let pk_bytes = hex::decode(&seal.signer_pubkey)
                .map_err(|e| StorageError::Crypto(e.to_string()))?;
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

        // Verify HEAD matches last seal
        if let Some(head) = self.read_head(book_id)?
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
}
