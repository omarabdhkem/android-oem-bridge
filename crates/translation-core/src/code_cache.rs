//! Persistent translated-code cache keyed by ELF digest and backend identity.
//!
//! Cache entries are validated before bytes are exposed as translated code.

use std::fs::File;
use std::io::{self, Read, Write};
use std::ops::Range;
use std::path::PathBuf;

use memmap2::{MmapMut, MmapOptions};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use thiserror::Error;

const MAGIC: &[u8; 8] = b"OEMTC001";
const FORMAT_VERSION: u32 = 1;
const HEADER_LEN: usize = 116;

/// SHA-256 digest of an input ELF image, used as a cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ElfDigest([u8; 32]);

impl ElfDigest {
    /// Compute the digest of raw ELF bytes.
    pub fn from_elf(elf: &[u8]) -> Self {
        Self(Sha256::digest(elf).into())
    }

    /// Return the raw 32-byte digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    fn to_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut output = String::with_capacity(64);
        for byte in self.0 {
            output.push(HEX[(byte >> 4) as usize] as char);
            output.push(HEX[(byte & 0x0f) as usize] as char);
        }
        output
    }
}

/// Errors returned by [`CodeCache`] operations.
#[derive(Debug, Error)]
pub enum CacheError {
    /// An I/O error occurred while reading or writing a cache entry.
    #[error("failed to access translation cache entry {path}: {source}")]
    Io {
        /// Path of the cache entry involved in the operation.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// A cache entry exists but is malformed, mismatched, or unsafe to use.
    #[error("invalid translation cache entry {path}: {reason}")]
    Corrupt {
        /// Path of the corrupt cache entry.
        path: PathBuf,
        /// Human-readable corruption reason.
        reason: &'static str,
    },
    /// The caller attempted to cache an empty translated payload.
    #[error("translated code payload must not be empty")]
    EmptyPayload,
    /// The payload size cannot be represented on this platform.
    #[error("translated code payload is too large for this platform")]
    PayloadTooLarge,
    /// A concurrent writer created an entry that could not be observed afterward.
    #[error("translation cache entry disappeared during concurrent insertion")]
    EntryDisappeared,
}

/// A persistent cache for translated code blobs.
///
/// The backend identifier is included in each cache filename and header so
/// cached output is not reused across incompatible translator builds.
pub struct CodeCache {
    root: PathBuf,
    backend_digest: [u8; 32],
}

impl CodeCache {
    /// Create a cache rooted at `root` for a specific backend identity.
    ///
    /// The `backend_id` is hashed into cache entry names/headers to prevent
    /// mixing outputs from incompatible translator builds.
    pub fn new(root: impl Into<PathBuf>, backend_id: &str) -> Self {
        Self {
            root: root.into(),
            backend_digest: Sha256::digest(backend_id.as_bytes()).into(),
        }
    }

    /// Return a read-only memory-mapped snapshot of a disk entry, if one exists.
    pub fn lookup(&self, elf_digest: ElfDigest) -> Result<Option<MappedCode>, CacheError> {
        let path = self.entry_path(elf_digest);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(CacheError::Io { path, source }),
        };
        let file_len = file
            .metadata()
            .map_err(|source| CacheError::Io {
                path: path.clone(),
                source,
            })?
            .len();

        if file_len < HEADER_LEN as u64 {
            return Err(CacheError::Corrupt {
                path,
                reason: "header is truncated",
            });
        }

        let mut header = [0; HEADER_LEN];
        let mut file = file;
        file.read_exact(&mut header)
            .map_err(|source| CacheError::Io {
                path: path.clone(),
                source,
            })?;

        if &header[..8] != MAGIC {
            return Err(CacheError::Corrupt {
                path,
                reason: "bad magic",
            });
        }
        if read_u32(&header[8..12]) != FORMAT_VERSION {
            return Err(CacheError::Corrupt {
                path,
                reason: "unsupported format version",
            });
        }
        if header[12..44] != elf_digest.0 {
            return Err(CacheError::Corrupt {
                path,
                reason: "ELF digest does not match the cache key",
            });
        }
        if header[44..76] != self.backend_digest {
            return Err(CacheError::Corrupt {
                path,
                reason: "backend identity does not match",
            });
        }

        let payload_len =
            usize::try_from(read_u64(&header[76..84])).map_err(|_| CacheError::PayloadTooLarge)?;
        let expected_len = HEADER_LEN
            .checked_add(payload_len)
            .ok_or(CacheError::PayloadTooLarge)?;
        if u64::try_from(expected_len).map_err(|_| CacheError::PayloadTooLarge)? != file_len {
            return Err(CacheError::Corrupt {
                path,
                reason: "payload length does not match the file",
            });
        }
        if payload_len == 0 {
            return Err(CacheError::Corrupt {
                path,
                reason: "payload is empty",
            });
        }

        let mut mapping = MmapOptions::new()
            .len(expected_len)
            .map_anon()
            .map_err(|source| CacheError::Io {
                path: path.clone(),
                source,
            })?;
        mapping[..HEADER_LEN].copy_from_slice(&header);
        file.read_exact(&mut mapping[HEADER_LEN..])
            .map_err(|source| CacheError::Io {
                path: path.clone(),
                source,
            })?;

        let payload_range = HEADER_LEN..expected_len;
        let payload_digest: [u8; 32] = Sha256::digest(&mapping[payload_range.clone()]).into();
        if header[84..116] != payload_digest {
            return Err(CacheError::Corrupt {
                path,
                reason: "payload checksum does not match",
            });
        }

        Ok(Some(MappedCode {
            mapping,
            payload_range,
        }))
    }

    /// Atomically persist translated code unless a valid entry already exists.
    pub fn insert(&self, elf_digest: ElfDigest, translated_code: &[u8]) -> Result<(), CacheError> {
        if translated_code.is_empty() {
            return Err(CacheError::EmptyPayload);
        }
        if self.lookup(elf_digest)?.is_some() {
            return Ok(());
        }

        std::fs::create_dir_all(&self.root).map_err(|source| CacheError::Io {
            path: self.root.clone(),
            source,
        })?;
        let path = self.entry_path(elf_digest);
        let mut temporary = NamedTempFile::new_in(&self.root).map_err(|source| CacheError::Io {
            path: self.root.clone(),
            source,
        })?;

        let mut header = [0; HEADER_LEN];
        header[..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        header[12..44].copy_from_slice(&elf_digest.0);
        header[44..76].copy_from_slice(&self.backend_digest);
        let payload_len =
            u64::try_from(translated_code.len()).map_err(|_| CacheError::PayloadTooLarge)?;
        header[76..84].copy_from_slice(&payload_len.to_le_bytes());
        header[84..116].copy_from_slice(&Sha256::digest(translated_code));

        temporary
            .write_all(&header)
            .and_then(|()| temporary.write_all(translated_code))
            .and_then(|()| temporary.as_file().sync_all())
            .map_err(|source| CacheError::Io {
                path: temporary.path().to_path_buf(),
                source,
            })?;

        match temporary.persist_noclobber(&path) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                drop(error.file);
                self.lookup(elf_digest)?
                    .map(|_| ())
                    .ok_or(CacheError::EntryDisappeared)
            }
            Err(error) => Err(CacheError::Io {
                path,
                source: error.error,
            }),
        }
    }

    fn entry_path(&self, elf_digest: ElfDigest) -> PathBuf {
        let backend = ElfDigest(self.backend_digest).to_hex();
        self.root
            .join(format!("{}-{backend}.cache", elf_digest.to_hex()))
    }
}

/// A validated, read-only mapping of translated code.
///
/// The mapping is backed by anonymous memory populated from a verified cache
/// entry; callers only see the translated payload bytes.
pub struct MappedCode {
    mapping: MmapMut,
    payload_range: Range<usize>,
}

impl MappedCode {
    /// Return the validated translated payload bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.mapping[self.payload_range.clone()]
    }
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes.try_into().expect("fixed-width cache field"))
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes.try_into().expect("fixed-width cache field"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache_file_path(cache: &CodeCache, digest: ElfDigest) -> PathBuf {
        cache.entry_path(digest)
    }

    #[test]
    fn stores_and_memory_maps_code_by_elf_digest() {
        let directory = tempfile::tempdir().unwrap();
        let cache = CodeCache::new(directory.path(), "digitalis-test-build");
        let elf_digest = ElfDigest::from_elf(b"arm64 elf");
        let code = b"translated x86_64 code";

        assert!(cache.lookup(elf_digest).unwrap().is_none());
        cache.insert(elf_digest, code).unwrap();
        let mapped = cache.lookup(elf_digest).unwrap().unwrap();
        assert_eq!(mapped.as_bytes(), code);
    }

    #[test]
    fn backend_identity_is_part_of_cache_selection() {
        let directory = tempfile::tempdir().unwrap();
        let first = CodeCache::new(directory.path(), "digitalis-build-1");
        let second = CodeCache::new(directory.path(), "digitalis-build-2");
        let elf_digest = ElfDigest::from_elf(b"arm64 elf");

        first.insert(elf_digest, b"translated code").unwrap();
        assert!(second.lookup(elf_digest).unwrap().is_none());
    }

    #[test]
    fn rejects_corrupted_entries_instead_of_returning_them_as_code() {
        let directory = tempfile::tempdir().unwrap();
        let cache = CodeCache::new(directory.path(), "digitalis-test-build");
        let elf_digest = ElfDigest::from_elf(b"arm64 elf");
        cache.insert(elf_digest, b"translated code").unwrap();
        std::fs::write(cache_file_path(&cache, elf_digest), b"corrupted").unwrap();

        assert!(matches!(
            cache.lookup(elf_digest),
            Err(CacheError::Corrupt { .. })
        ));
    }

    #[test]
    fn rejects_empty_code() {
        let directory = tempfile::tempdir().unwrap();
        let cache = CodeCache::new(directory.path(), "digitalis-test-build");

        assert!(matches!(
            cache.insert(ElfDigest::from_elf(b"arm64 elf"), b""),
            Err(CacheError::EmptyPayload)
        ));
    }
}
