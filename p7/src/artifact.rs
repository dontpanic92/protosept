use std::fmt;

use bincode::Options;
use sha2::{Digest, Sha256};

use crate::bytecode::Module;

const MAGIC: &[u8; 8] = b"P7BCODE1";
const HEADER_LEN: usize = MAGIC.len() + 4 + 8 + 32;
pub const FORMAT_VERSION: u32 = 1;
pub const MAX_ARTIFACT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactHeader {
    pub format_version: u32,
    pub payload_len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    TooLarge { actual: usize, maximum: usize },
    InvalidMagic,
    Truncated,
    TrailingData { expected: usize, actual: usize },
    UnsupportedVersion { found: u32, supported: u32 },
    ChecksumMismatch,
    Encode(String),
    Decode(String),
    Validate(String),
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { actual, maximum } => {
                write!(
                    f,
                    "bytecode artifact is too large ({actual} bytes, maximum {maximum})"
                )
            }
            Self::InvalidMagic => write!(f, "invalid protosept bytecode artifact magic"),
            Self::Truncated => write!(f, "truncated protosept bytecode artifact"),
            Self::TrailingData { expected, actual } => {
                write!(
                    f,
                    "bytecode artifact length mismatch (expected {expected} bytes, found {actual})"
                )
            }
            Self::UnsupportedVersion { found, supported } => {
                write!(
                    f,
                    "unsupported protosept bytecode format version {found} (supported {supported})"
                )
            }
            Self::ChecksumMismatch => write!(f, "protosept bytecode artifact checksum mismatch"),
            Self::Encode(message) => write!(f, "cannot encode bytecode artifact: {message}"),
            Self::Decode(message) => write!(f, "cannot decode bytecode artifact: {message}"),
            Self::Validate(message) => write!(f, "invalid protosept bytecode artifact: {message}"),
        }
    }
}

impl std::error::Error for ArtifactError {}

pub fn encode(module: &Module) -> Result<Vec<u8>, ArtifactError> {
    let options = bincode::DefaultOptions::new().with_fixint_encoding();
    let payload = options
        .serialize(module)
        .map_err(|error| ArtifactError::Encode(error.to_string()))?;
    let total_len = HEADER_LEN
        .checked_add(payload.len())
        .ok_or(ArtifactError::TooLarge {
            actual: usize::MAX,
            maximum: MAX_ARTIFACT_BYTES,
        })?;
    if total_len > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge {
            actual: total_len,
            maximum: MAX_ARTIFACT_BYTES,
        });
    }

    let checksum = Sha256::digest(&payload);
    let mut bytes = Vec::with_capacity(total_len);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    bytes.extend_from_slice(&checksum);
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<Module, ArtifactError> {
    let (header, payload) = inspect(bytes)?;
    if header.format_version != FORMAT_VERSION {
        return Err(ArtifactError::UnsupportedVersion {
            found: header.format_version,
            supported: FORMAT_VERSION,
        });
    }

    let expected_checksum = &bytes[MAGIC.len() + 4 + 8..HEADER_LEN];
    if Sha256::digest(payload).as_slice() != expected_checksum {
        return Err(ArtifactError::ChecksumMismatch);
    }

    let options = bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(MAX_ARTIFACT_BYTES as u64)
        .reject_trailing_bytes();
    let mut module: Module = options
        .deserialize(payload)
        .map_err(|error| ArtifactError::Decode(error.to_string()))?;
    module
        .validate_for_execution()
        .map_err(ArtifactError::Validate)?;
    Ok(module)
}

pub fn inspect(bytes: &[u8]) -> Result<(ArtifactHeader, &[u8]), ArtifactError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_ARTIFACT_BYTES,
        });
    }
    if bytes.len() < MAGIC.len() {
        return Err(ArtifactError::Truncated);
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(ArtifactError::InvalidMagic);
    }
    if bytes.len() < HEADER_LEN {
        return Err(ArtifactError::Truncated);
    }

    let version_start = MAGIC.len();
    let len_start = version_start + 4;
    let format_version = u32::from_le_bytes(bytes[version_start..len_start].try_into().unwrap());
    let payload_len = u64::from_le_bytes(bytes[len_start..len_start + 8].try_into().unwrap());
    let expected_len = HEADER_LEN
        .checked_add(
            usize::try_from(payload_len).map_err(|_| ArtifactError::TooLarge {
                actual: usize::MAX,
                maximum: MAX_ARTIFACT_BYTES,
            })?,
        )
        .ok_or(ArtifactError::TooLarge {
            actual: usize::MAX,
            maximum: MAX_ARTIFACT_BYTES,
        })?;
    if bytes.len() < expected_len {
        return Err(ArtifactError::Truncated);
    }
    if bytes.len() > expected_len {
        return Err(ArtifactError::TrailingData {
            expected: expected_len,
            actual: bytes.len(),
        });
    }

    Ok((
        ArtifactHeader {
            format_version,
            payload_len,
        },
        &bytes[HEADER_LEN..],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_compiled_module_and_executes() {
        let module = crate::compile("fn answer() -> int { 42 }".to_string()).unwrap();
        let bytes = module.to_artifact_bytes().unwrap();
        let decoded = Module::from_artifact_bytes(&bytes).unwrap();

        let mut runtime = crate::embedding::Runtime::new();
        runtime.load_module(decoded);
        let outcome = runtime.call("answer", Vec::new()).unwrap();
        assert!(matches!(
            outcome,
            crate::embedding::CallOutcome::Returned(Some(crate::interpreter::context::Data::Int(
                42
            )))
        ));
    }

    #[test]
    fn rejects_corruption_and_unsupported_versions() {
        let module = crate::compile("fn answer() -> int { 42 }".to_string()).unwrap();
        let mut bytes = module.to_artifact_bytes().unwrap();
        let checksum_offset = MAGIC.len() + 4 + 8;
        bytes[checksum_offset] ^= 1;
        assert_eq!(
            Module::from_artifact_bytes(&bytes).unwrap_err(),
            ArtifactError::ChecksumMismatch
        );

        bytes[checksum_offset] ^= 1;
        bytes[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            Module::from_artifact_bytes(&bytes).unwrap_err(),
            ArtifactError::UnsupportedVersion {
                found: 99,
                supported: FORMAT_VERSION
            }
        ));
    }

    #[test]
    fn artifact_bytes_are_deterministic() {
        let source = "pub fn z() -> int { 1 } pub fn a() -> int { 2 }".to_string();
        let first = crate::compile(source.clone()).unwrap();
        let second = crate::compile(source).unwrap();
        assert_eq!(
            first.to_artifact_bytes().unwrap(),
            second.to_artifact_bytes().unwrap()
        );
    }
}
