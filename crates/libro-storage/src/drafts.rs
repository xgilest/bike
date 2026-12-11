use crate::frame::{atomic_write, lock_operation, remove_durable};
use crate::{LibroRepo, StorageError, index};
use chrono::Utc;
use libro_core::{
    DraftBatch, DraftEntry, EconomicEvent, JournalEntry, SealRecord, from_cbor, to_canonical_cbor,
};
use std::collections::BTreeSet;
use std::fs;
use uuid::Uuid;

impl LibroRepo {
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
        if items.is_empty() || self.config.books.is_empty() {
            return Err(StorageError::InvalidDraft(
                "a batch requires entries and a configured book".into(),
            ));
        }
        let mut entries = Vec::with_capacity(items.len());
        for (event, entry) in items {
            self.check_scope(&entry)?;
            let entry_hash = entry.canonical_hash()?;
            entries.push(DraftEntry {
                entry_id: Uuid::now_v7(),
                event,
                entry,
                entry_hash,
                posted_books: BTreeSet::new(),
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

    /// Reject a specific destination that cannot receive an official posting.
    pub fn check_scope(&self, entry: &JournalEntry) -> Result<(), StorageError> {
        if let libro_core::BookScope::Specific(book) = &entry.book_scope
            && !self.config.books.contains_key(book)
        {
            return Err(StorageError::UnknownBook(book.clone()));
        }
        Ok(())
    }

    fn refresh_drafts(&self, drafts: &mut [DraftBatch]) -> Result<(), StorageError> {
        for item in drafts.iter_mut().flat_map(|b| &mut b.entries) {
            item.entry_hash = item.entry.canonical_hash()?;
        }
        let hashes = drafts
            .iter()
            .flat_map(|b| &b.entries)
            .map(|e| e.entry_hash.as_str())
            .collect();
        let posted = index::posted_books(&self.db, &hashes)?;
        for item in drafts.iter_mut().flat_map(|b| &mut b.entries) {
            item.posted_books = posted.get(&item.entry_hash).cloned().unwrap_or_default();
        }
        Ok(())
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
                let mut batch: DraftBatch = from_cbor(&bytes)?;
                for item in &mut batch.entries {
                    item.entry_hash = item.entry.canonical_hash()?;
                }
                drafts.push(batch);
            }
        }
        self.refresh_drafts(&mut drafts)?;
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
        remove_durable(&path)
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
        let _guard = lock_operation(&self.root.join("refs/drafts/approval.lock"))?;
        let mut batches = batches.to_vec();
        self.refresh_drafts(&mut batches)?;
        if let Some(book) = target_book
            && !self.config.books.contains_key(book)
        {
            return Err(StorageError::UnknownBook(book.into()));
        }
        for item in batches.iter().flat_map(|b| &b.entries) {
            self.check_scope(&item.entry)?;
        }
        let items: Vec<_> = batches
            .iter()
            .flat_map(|b| &b.entries)
            .map(|item| (item.event.clone(), item.entry.clone()))
            .collect();
        let seals = self.seal_batch(&items, target_book)?;
        self.refresh_drafts(&mut batches)?;
        for batch in batches {
            if batch
                .entries
                .iter()
                .all(|item| self.config.books.keys().all(|b| !item.pending_for(b)))
            {
                self.remove_draft(batch.batch_id)?;
                #[cfg(test)]
                crate::recovery_tests::interrupt("draft-removed", "all");
            }
        }
        Ok(seals)
    }
}
