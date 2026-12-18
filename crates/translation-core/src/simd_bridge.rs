//! x86 SIMD-accelerated copy and CRC-32C primitives with portable fallbacks.

use thiserror::Error;

/// Error returned when a copy destination is smaller than the source.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("destination has {destination_len} bytes but source has {source_len}")]
pub struct CopyError {
    /// Number of bytes available in the destination buffer.
    pub destination_len: usize,
    /// Number of bytes required from the source buffer.
    pub source_len: usize,
}

/// Copy a byte slice using AVX2 when available, otherwise use the portable path.
///
/// Only `source.len()` bytes are written; any remaining destination bytes are
/// left unchanged. Rust's shared and mutable slice references guarantee that
/// the source and destination do not overlap.
pub fn copy_bytes(source: &[u8], destination: &mut [u8]) -> Result<(), CopyError> {
    if source.len() > destination.len() {
        return Err(CopyError {
            destination_len: destination.len(),
            source_len: source.len(),
        });
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::is_x86_feature_detected!("avx2") {
        // The runtime feature check guarantees AVX2 support, and both slices
        // are valid for at least source.len() bytes.
        unsafe { copy_bytes_avx2(source, destination) };
        return Ok(());
    }

    destination[..source.len()].copy_from_slice(source);
    Ok(())
}

/// Return an incremental CRC-32C value, using the x86 SSE4.2 instruction when
/// available. Use an initial seed of `!0` and invert the result for the
/// conventional CRC-32C representation.
pub fn crc32c(seed: u32, bytes: &[u8]) -> u32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::is_x86_feature_detected!("sse4.2") {
        // The runtime feature check guarantees that the target-feature
        // function can execute safely on this CPU.
        return unsafe { crc32c_sse42(seed, bytes) };
    }

    crc32c_software(seed, bytes)
}

#[cfg(target_arch = "x86")]
#[target_feature(enable = "avx2")]
unsafe fn copy_bytes_avx2(source: &[u8], destination: &mut [u8]) {
    use std::arch::x86::*;

    let vectorized_len = source.len() / 32 * 32;
    // SAFETY: the caller checked AVX2 support and slice capacity; each
    // unaligned load/store covers a full 32-byte chunk within those slices.
    unsafe {
        for offset in (0..vectorized_len).step_by(32) {
            let value = _mm256_loadu_si256(source.as_ptr().add(offset).cast());
            _mm256_storeu_si256(destination.as_mut_ptr().add(offset).cast(), value);
        }
    }
    destination[vectorized_len..source.len()].copy_from_slice(&source[vectorized_len..]);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn copy_bytes_avx2(source: &[u8], destination: &mut [u8]) {
    use std::arch::x86_64::*;

    let vectorized_len = source.len() / 32 * 32;
    // SAFETY: the caller checked AVX2 support and slice capacity; each
    // unaligned load/store covers a full 32-byte chunk within those slices.
    unsafe {
        for offset in (0..vectorized_len).step_by(32) {
            let value = _mm256_loadu_si256(source.as_ptr().add(offset).cast());
            _mm256_storeu_si256(destination.as_mut_ptr().add(offset).cast(), value);
        }
    }
    destination[vectorized_len..source.len()].copy_from_slice(&source[vectorized_len..]);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "sse4.2")]
unsafe fn crc32c_sse42(seed: u32, bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{_mm_crc32_u8, _mm_crc32_u32};
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    let mut crc = seed;
    #[cfg(target_arch = "x86_64")]
    let mut chunks = bytes.chunks_exact(8);
    #[cfg(target_arch = "x86")]
    let mut chunks = bytes.chunks_exact(4);

    #[cfg(target_arch = "x86_64")]
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().expect("eight-byte CRC chunk"));
        crc = _mm_crc32_u64(u64::from(crc), word) as u32;
    }
    #[cfg(target_arch = "x86")]
    for chunk in &mut chunks {
        let word = u32::from_le_bytes(chunk.try_into().expect("four-byte CRC chunk"));
        crc = _mm_crc32_u32(crc, word);
    }

    for &byte in chunks.remainder() {
        crc = _mm_crc32_u8(crc, byte);
    }
    crc
}

fn crc32c_software(seed: u32, bytes: &[u8]) -> u32 {
    let mut crc = seed;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_vectorized_and_tail_bytes_without_touching_destination_tail() {
        let source: Vec<u8> = (0..97).map(|value| value as u8).collect();
        let mut destination = vec![0xa5; 101];

        copy_bytes(&source, &mut destination).unwrap();

        assert_eq!(&destination[..source.len()], source);
        assert_eq!(&destination[source.len()..], &[0xa5; 4]);
    }

    #[test]
    fn reports_a_short_destination() {
        assert_eq!(
            copy_bytes(b"long", &mut [0; 2]),
            Err(CopyError {
                destination_len: 2,
                source_len: 4
            })
        );
    }

    #[test]
    fn crc32c_matches_the_standard_check_value() {
        let checksum = !crc32c(!0, b"123456789");
        assert_eq!(checksum, 0xe306_9283);
    }

    #[test]
    fn software_crc32c_matches_the_hardware_dispatch_result() {
        let bytes = b"CRC-32C portable fallback";
        assert_eq!(crc32c_software(!0, bytes), crc32c(!0, bytes));
    }
}
