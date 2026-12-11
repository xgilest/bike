use crate::{CoreError, HashHex};
use serde::{Deserialize, Serialize};

/// Serialize any serde type into canonical deterministic CBOR bytes.
///
/// Because all maps use `BTreeMap` and structs serialize fields in fixed declaration order,
/// `ciborium` produces deterministic canonical CBOR (RFC 8949) bytes.
pub fn to_canonical_cbor<T: Serialize>(value: &T) -> Result<Vec<u8>, CoreError> {
    let mut buf = Vec::new();
    ciborium::into_writer(value, &mut buf).map_err(|e| CoreError::CborEncode(e.to_string()))?;
    Ok(buf)
}

pub fn from_cbor<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, CoreError> {
    ciborium::from_reader(bytes).map_err(|e| CoreError::CborDecode(e.to_string()))
}

pub fn hash_cbor<T: Serialize>(value: &T) -> Result<HashHex, CoreError> {
    let bytes = to_canonical_cbor(value)?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}
