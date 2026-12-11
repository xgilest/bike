use crate::frame::{atomic_write, lock_operation, remove_durable, sync_parent};
use crate::{BookHead, FrameType, LibroRepo, StorageError, decode_frames, objects};
use libro_core::{GENESIS_HASH, SealRecord, from_cbor, to_canonical_cbor};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// The durable book tip is the commit point. The intent identifies the only
/// segment recovery is allowed to discard if publication never reached that tip.
#[derive(Serialize, Deserialize)]
struct SealIntent {
    previous: Option<BookHead>,
    next: BookHead,
}

impl SealIntent {
    /// Verify the candidate is this book's proposed extension before removing or accepting it.
    fn verify(&self, path: &Path) -> Result<(), StorageError> {
        let bytes = fs::read(path)?;
        objects::verify_segment(path, &bytes)?;
        let frames = decode_frames(&bytes, path)?;
        let mut previous = self
            .previous
            .as_ref()
            .map_or_else(|| GENESIS_HASH.to_string(), |head| head.chain_hash.clone());
        let mut tip = None;
        for triple in frames.chunks(3) {
            let [
                (FrameType::EconomicEvent, _),
                (FrameType::JournalEntry, _),
                (FrameType::SealRecord, payload),
            ] = triple
            else {
                return Err(StorageError::History("Incomplete pending seal".into()));
            };
            let seal: SealRecord = from_cbor(payload)?;
            if seal.book_id != self.next.book_id || seal.prev_chain_hash != previous {
                return Err(StorageError::History(
                    "Unexpected chain in pending segment".into(),
                ));
            }
            previous = seal.chain_hash;
            tip = Some((seal.fiscal_year, seal.seq_no));
        }
        if previous != self.next.chain_hash
            || tip != Some((self.next.fiscal_year, self.next.seq_no))
        {
            return Err(StorageError::History(
                "Pending segment does not reach the proposed tip".into(),
            ));
        }
        Ok(())
    }
}

impl LibroRepo {
    fn intent_path(&self) -> PathBuf {
        self.root.join("refs/seal.pending")
    }

    fn segment_path(&self, head: &BookHead) -> Result<PathBuf, StorageError> {
        if head.last_batch_hash.len() != 64
            || !head.last_batch_hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(StorageError::History(
                "Invalid pending segment digest".into(),
            ));
        }
        Ok(self
            .root
            .join("objects/batches")
            .join(format!("{}.seg", head.last_batch_hash)))
    }

    pub(super) fn lock_for_publication(&self) -> Result<fs::File, StorageError> {
        let guard = lock_operation(&self.root.join("refs/publication.lock"))?;
        if self.intent_path().try_exists()? {
            return Err(StorageError::History(
                "Reopen the repository to recover the interrupted seal".into(),
            ));
        }
        Ok(guard)
    }

    pub(super) fn publish_seal(
        &self,
        previous: Option<BookHead>,
        next: BookHead,
        segment: &[u8],
        transaction: redb::WriteTransaction,
    ) -> Result<(), StorageError> {
        let intent = SealIntent { previous, next };
        let book = &intent.next.book_id;
        let object = self.segment_path(&intent.next)?;
        if object.try_exists()? {
            return Err(StorageError::History(
                "New seal already has a stored segment".into(),
            ));
        }
        let marker = self.intent_path();
        atomic_write(&marker, &to_canonical_cbor(&intent)?)?;
        #[cfg(test)]
        crate::recovery_tests::interrupt("prepared", book);

        atomic_write(&object, segment)?;
        #[cfg(test)]
        crate::recovery_tests::interrupt("segment", book);

        atomic_write(
            &self.root.join("refs/books").join(format!("{book}.head")),
            &to_canonical_cbor(&intent.next)?,
        )?;
        #[cfg(test)]
        crate::recovery_tests::interrupt("head", book);

        transaction
            .commit()
            .map_err(|e| StorageError::Redb(e.to_string()))?;
        #[cfg(test)]
        crate::recovery_tests::interrupt("indexed", book);

        remove_durable(&marker)?;
        #[cfg(test)]
        crate::recovery_tests::interrupt("finished", book);
        Ok(())
    }

    pub(super) fn recover_seal(&mut self) -> Result<(), StorageError> {
        let marker = self.intent_path();
        if !marker.try_exists()? {
            return Ok(());
        }
        let _guard = lock_operation(&self.root.join("refs/publication.lock"))?;
        let intent: SealIntent = from_cbor(&fs::read(&marker)?)?;
        if !self.config.books.contains_key(&intent.next.book_id) {
            return Err(StorageError::UnknownBook(intent.next.book_id));
        }
        let head = self.read_head(&intent.next.book_id)?;
        let segment = self.segment_path(&intent.next)?;
        if head.as_ref() == Some(&intent.next) {
            intent.verify(&segment)?;
            sync_parent(&segment)?;
            sync_parent(
                &self
                    .root
                    .join("refs/books")
                    .join(format!("{}.head", intent.next.book_id)),
            )?;
            self.rebuild_index()?;
        } else if head == intent.previous {
            if segment.try_exists()? {
                intent.verify(&segment)?;
                remove_durable(&segment)?;
            } else {
                sync_parent(&segment)?;
            }
        } else {
            return Err(StorageError::History(
                "Pending seal does not match the book tip".into(),
            ));
        }
        #[cfg(test)]
        crate::recovery_tests::interrupt("recovered", &intent.next.book_id);
        remove_durable(&marker)
    }
}
