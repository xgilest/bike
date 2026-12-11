use crate::StorageError;
use libro_core::to_canonical_cbor;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use uuid::Uuid;

const FRAME_MAGIC: [u8; 2] = *b"LB";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    EconomicEvent = 1,
    JournalEntry = 2,
    SealRecord = 3,
    MasterDataEvent = 4,
}

impl TryFrom<u8> for FrameType {
    type Error = String;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            1 => Ok(FrameType::EconomicEvent),
            2 => Ok(FrameType::JournalEntry),
            3 => Ok(FrameType::SealRecord),
            4 => Ok(FrameType::MasterDataEvent),
            other => Err(format!("unknown frame type {other}")),
        }
    }
}

/// Encodes a single binary frame:
/// `[MAGIC 2B][LENGTH 4B BE][TYPE 1B][CBOR PAYLOAD][CRC32 4B BE]`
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

/// Decodes all frames from a binary segment buffer, verifying MAGIC and CRC32 on every frame.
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

/// Writes bytes atomically to `target` via `.tmp` + `fsync` + `rename()`.
pub(crate) fn atomic_write(target: &Path, data: &[u8]) -> Result<(), StorageError> {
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
    sync_parent(target)
}

/// Persist the directory entry as well as file contents on Unix filesystems.
pub(crate) fn sync_parent(path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(crate) fn remove_durable(path: &Path) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => sync_parent(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Keep the lock file in place so every process locks the same inode.
pub(crate) fn lock_operation(path: &Path) -> Result<File, StorageError> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock().map_err(std::io::Error::from)?;
    Ok(file)
}
