use crate::frame::{remove_durable, sync_parent};
use crate::{FrameType, LibroRepo, StorageError, decode_frames, objects};
use libro_core::{GENESIS_HASH, SealRecord, from_cbor};
use std::fs;

/// Older writers held a create-new lock from before segment publication until
/// after index commit. Opening redb exclusively establishes that the writer exited.
impl LibroRepo {
    pub(super) fn recover_legacy_locks(&mut self) -> Result<(), StorageError> {
        let mut locks = Vec::new();
        for book in self.config.books.keys() {
            let path = self
                .root
                .join("refs/books")
                .join(format!("{book}.head.lock"));
            if path.try_exists()? {
                locks.push((book.clone(), path));
            }
        }
        if locks.is_empty() {
            return Ok(());
        }
        let _guard = self.lock_for_publication()?;
        for (book, _) in &locks {
            let tip = self
                .read_head(book)?
                .map_or_else(|| GENESIS_HASH.to_owned(), |h| h.chain_hash);
            for item in fs::read_dir(self.root.join("objects/batches"))? {
                let path = item?.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("seg") {
                    continue;
                }
                let bytes = fs::read(&path)?;
                objects::verify_segment(&path, &bytes)?;
                let frames = decode_frames(&bytes, &path)?;
                if let Some((FrameType::SealRecord, payload)) = frames.get(2) {
                    let first: SealRecord = from_cbor(payload)?;
                    if first.book_id == *book && first.prev_chain_hash == tip {
                        // This segment starts after the official tip. Preserve its bytes
                        // outside the published segment set for subsequent inspection.
                        fs::rename(&path, path.with_extension("uncommitted"))?;
                        sync_parent(&path)?;
                    }
                }
            }
        }
        self.rebuild_index()?;
        for (_, path) in locks {
            remove_durable(&path)?;
        }
        Ok(())
    }
}
