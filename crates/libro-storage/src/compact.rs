use crate::frame::atomic_write;
use crate::{LibroRepo, StorageError, decode_frames};
use std::fs;
use std::path::PathBuf;

impl LibroRepo {
    /// Compact all immutable batch segments into a single pack file.
    pub fn compact_batches(&self, pack_name: &str) -> Result<(PathBuf, usize), StorageError> {
        let _guard = self.lock_for_publication()?;
        let batches_dir = self.root.join("objects/batches");
        let mut combined = Vec::new();
        let mut paths = Vec::new();

        for item in fs::read_dir(&batches_dir)? {
            let p = item?.path();
            if p.extension().and_then(|s| s.to_str()) == Some("seg") {
                paths.push(p);
            }
        }
        paths.sort();

        let pack_path = self
            .root
            .join("objects/packs")
            .join(format!("{pack_name}.pack"));
        if paths.is_empty() {
            return Ok((pack_path, 0));
        }
        if pack_path.exists() {
            return Err(StorageError::PackExists(pack_path));
        }

        for p in &paths {
            let bytes = fs::read(p)?;
            crate::objects::verify_segment(p, &bytes)?;
            let _ = decode_frames(&bytes, p)?;
            combined.extend_from_slice(&bytes);
        }

        atomic_write(&pack_path, &combined)?;
        if fs::read(&pack_path)? != combined {
            return Err(StorageError::CorruptedFrame {
                path: pack_path,
                reason: "published archive differs from source segments".into(),
            });
        }
        #[cfg(unix)]
        fs::File::open(self.root.join("objects/packs"))?.sync_all()?;

        let count = paths.len();
        for p in paths {
            fs::remove_file(p)?;
        }
        Ok((pack_path, count))
    }
}
