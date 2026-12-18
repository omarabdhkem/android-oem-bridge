//! Bounds-checked guest virtual memory for the reference ARM64 executor.

use crate::TranslationError;

const DEFAULT_STACK_SIZE: usize = 64 * 1024;
const MAX_REGION_COUNT: usize = 64;
const MAX_REGION_SIZE: usize = 16 * 1024 * 1024;
const STACK_TOP: u64 = 0x7fff_0000_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Region {
    base: u64,
    bytes: Vec<u8>,
}

/// A set of guest-addressed byte regions. Guest addresses are integer offsets;
/// no guest value is converted into or dereferenced as a host pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestMemory {
    regions: Vec<Region>,
    stack_pointer: u64,
}

impl GuestMemory {
    /// Create a sandbox with a zeroed 64 KiB stack.
    pub fn new() -> Result<Self, TranslationError> {
        Self::with_stack(DEFAULT_STACK_SIZE)
    }

    /// Create a sandbox with a zeroed stack of `stack_size` bytes.
    pub fn with_stack(stack_size: usize) -> Result<Self, TranslationError> {
        let stack_base = STACK_TOP.checked_sub(stack_size as u64).ok_or(
            TranslationError::InvalidMemoryRegion {
                base: STACK_TOP,
                size: stack_size,
            },
        )?;
        let mut memory = Self {
            regions: Vec::new(),
            stack_pointer: STACK_TOP,
        };
        memory.map_region(stack_base, vec![0; stack_size])?;
        Ok(memory)
    }

    /// Add a zero-initialized guest memory region.
    pub fn map_zeroed(&mut self, base: u64, size: usize) -> Result<(), TranslationError> {
        self.map_region(base, vec![0; size])
    }

    /// Add a guest memory region initialized with `bytes`.
    pub fn map_region(&mut self, base: u64, bytes: Vec<u8>) -> Result<(), TranslationError> {
        let size = bytes.len();
        let end = base.checked_add(size as u64);
        if size == 0
            || size > MAX_REGION_SIZE
            || self.regions.len() >= MAX_REGION_COUNT
            || end.is_none()
        {
            return Err(TranslationError::InvalidMemoryRegion { base, size });
        }
        let end = end.expect("validated above");
        for region in &self.regions {
            let region_end = region.base + region.bytes.len() as u64;
            if base < region_end && region.base < end {
                return Err(TranslationError::OverlappingMemoryRegion {
                    address: base.max(region.base),
                });
            }
        }
        self.regions.push(Region { base, bytes });
        self.regions.sort_unstable_by_key(|region| region.base);
        Ok(())
    }

    /// Initial ARM64 SP, aligned to 16 bytes.
    pub fn stack_pointer(&self) -> u64 {
        self.stack_pointer
    }

    /// Read one little-endian 64-bit guest value.
    pub fn read_u64(&self, address: u64) -> Result<u64, TranslationError> {
        let (region, offset) = self.resolve(address, 8)?;
        let bytes: [u8; 8] = self.regions[region].bytes[offset..offset + 8]
            .try_into()
            .expect("range was checked");
        Ok(u64::from_le_bytes(bytes))
    }

    /// Write one little-endian 64-bit guest value.
    pub fn write_u64(&mut self, address: u64, value: u64) -> Result<(), TranslationError> {
        let (region, offset) = self.resolve(address, 8)?;
        self.regions[region].bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    fn resolve(&self, address: u64, width: usize) -> Result<(usize, usize), TranslationError> {
        let end = address.checked_add(width as u64);
        for (index, region) in self.regions.iter().enumerate() {
            let region_end = region.base + region.bytes.len() as u64;
            if address >= region.base && end.is_some_and(|end| end <= region_end) {
                return Ok((index, (address - region.base) as usize));
            }
        }
        Err(TranslationError::MemoryOutOfBounds { address, width })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_regions_are_bounds_checked_and_little_endian() {
        let mut memory = GuestMemory::new().unwrap();
        memory.map_region(0x1000, vec![0; 8]).unwrap();
        memory.write_u64(0x1000, 0x0123_4567_89ab_cdef).unwrap();
        assert_eq!(memory.read_u64(0x1000), Ok(0x0123_4567_89ab_cdef));
        assert!(matches!(
            memory.read_u64(0x1001),
            Err(TranslationError::MemoryOutOfBounds { .. })
        ));
    }

    #[test]
    fn rejects_overlapping_regions_and_address_overflow() {
        let mut memory = GuestMemory::new().unwrap();
        memory.map_region(0x1000, vec![0; 8]).unwrap();
        assert!(matches!(
            memory.map_region(0x1004, vec![0; 8]),
            Err(TranslationError::OverlappingMemoryRegion { .. })
        ));
        assert!(matches!(
            memory.map_region(u64::MAX - 2, vec![0; 8]),
            Err(TranslationError::InvalidMemoryRegion { .. })
        ));
    }
}
