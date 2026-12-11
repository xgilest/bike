use crate::frame::{FrameType, atomic_write, decode_frames, encode_frame};
use crate::{LibroRepo, StorageError, index};
use chrono::Utc;
use libro_core::{
    AccountRecord, CounterpartyRecord, DimensionRecord, GENESIS_HASH, HashHex, MasterDataEvent,
    TaxCodeRecord, from_cbor,
};
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use uuid::Uuid;

impl LibroRepo {
    /// Persists one or more `MasterDataEvent`s as an immutable CBOR segment in `objects/master/`
    /// and updates the local `redb` catalog in a single atomic transaction.
    pub fn record_master_events(
        &self,
        events: &[MasterDataEvent],
    ) -> Result<HashHex, StorageError> {
        if events.is_empty() {
            return Ok(GENESIS_HASH.to_string());
        }
        let mut seg_bytes = Vec::with_capacity(events.len() * 256);
        for ev in events {
            seg_bytes.extend(encode_frame(FrameType::MasterDataEvent, ev)?);
        }
        let hash = blake3::hash(&seg_bytes).to_hex().to_string();
        let ts = Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let path = self
            .root
            .join("objects/master")
            .join(format!("{ts:020}_{}.seg", &hash[..16]));
        atomic_write(&path, &seg_bytes)?;
        index::apply_master_events(&self.db, events)?;
        Ok(hash)
    }

    pub fn register_account(&self, mut acct: AccountRecord) -> Result<AccountRecord, StorageError> {
        if let Some(prev) = index::get_account(&self.db, &acct.book_id, &acct.code)? {
            acct.version = prev.version + 1;
        } else if acct.version == 0 {
            acct.version = 1;
        }
        self.record_master_events(&[MasterDataEvent::UpsertAccount(acct.clone())])?;
        Ok(acct)
    }

    pub fn register_counterparty(
        &self,
        mut cp: CounterpartyRecord,
    ) -> Result<CounterpartyRecord, StorageError> {
        if let Some(prev) = index::get_counterparty(&self.db, cp.counterparty_id)? {
            cp.version = prev.version + 1;
        } else if cp.version == 0 {
            cp.version = 1;
        }
        self.record_master_events(&[MasterDataEvent::UpsertCounterparty(cp.clone())])?;
        Ok(cp)
    }

    pub fn register_dimension(
        &self,
        mut dim: DimensionRecord,
    ) -> Result<DimensionRecord, StorageError> {
        if let Some(prev) = index::get_dimension(&self.db, &dim.key, &dim.value)? {
            dim.version = prev.version + 1;
        } else if dim.version == 0 {
            dim.version = 1;
        }
        self.record_master_events(&[MasterDataEvent::UpsertDimension(dim.clone())])?;
        Ok(dim)
    }

    pub fn register_tax_code(&self, mut tax: TaxCodeRecord) -> Result<TaxCodeRecord, StorageError> {
        if let Some(prev) = index::get_tax_code(&self.db, &tax.book_id, &tax.code)? {
            tax.version = prev.version + 1;
        } else if tax.version == 0 {
            tax.version = 1;
        }
        self.record_master_events(&[MasterDataEvent::UpsertTaxCode(tax.clone())])?;
        Ok(tax)
    }

    pub fn get_account(
        &self,
        book_id: &str,
        code: &str,
    ) -> Result<Option<AccountRecord>, StorageError> {
        index::get_account(&self.db, book_id, code)
    }

    pub fn list_accounts(&self, book_id: &str) -> Result<Vec<AccountRecord>, StorageError> {
        index::list_accounts(&self.db, book_id)
    }

    pub fn get_counterparty(&self, id: Uuid) -> Result<Option<CounterpartyRecord>, StorageError> {
        index::get_counterparty(&self.db, id)
    }

    pub fn list_counterparties(&self) -> Result<Vec<CounterpartyRecord>, StorageError> {
        index::list_counterparties(&self.db)
    }

    pub fn get_dimension(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Option<DimensionRecord>, StorageError> {
        index::get_dimension(&self.db, key, value)
    }

    pub fn has_dimension_key(&self, key: &str) -> Result<bool, StorageError> {
        index::has_dimension_key(&self.db, key)
    }

    pub fn list_dimensions(&self) -> Result<Vec<DimensionRecord>, StorageError> {
        index::list_dimensions(&self.db)
    }

    pub fn get_tax_code(
        &self,
        book_id: &str,
        code: &str,
    ) -> Result<Option<TaxCodeRecord>, StorageError> {
        index::get_tax_code(&self.db, book_id, code)
    }

    pub fn has_tax_plan(&self, book_id: &str) -> Result<bool, StorageError> {
        index::has_tax_plan(&self.db, book_id)
    }

    pub fn list_tax_codes(&self, book_id: &str) -> Result<Vec<TaxCodeRecord>, StorageError> {
        index::list_tax_codes(&self.db, book_id)
    }

    pub fn has_idempotency_key(
        &self,
        book_id: &str,
        key: &str,
    ) -> Result<Option<HashHex>, StorageError> {
        index::has_idempotency_key(&self.db, book_id, key)
    }

    /// Replays all immutable Master Data segments from `objects/master/` into `redb`.
    pub(crate) fn replay_master_data(&self) -> Result<(), StorageError> {
        let master_dir = self.root.join("objects/master");
        if !master_dir.try_exists()? {
            return Ok(());
        }
        let mut master_paths: Vec<PathBuf> = fs::read_dir(&master_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        master_paths.sort();

        let mut master_events = Vec::new();
        for path in master_paths {
            let mut bytes = Vec::new();
            File::open(&path)?.read_to_end(&mut bytes)?;
            for (ftype, payload) in decode_frames(&bytes, &path)? {
                if ftype == FrameType::MasterDataEvent {
                    let ev: MasterDataEvent = from_cbor(&payload)?;
                    master_events.push(ev);
                }
            }
        }
        index::apply_master_events(&self.db, &master_events)
    }
}
