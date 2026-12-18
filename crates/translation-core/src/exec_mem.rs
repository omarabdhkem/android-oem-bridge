//! W^X executable code memory.
//!
//! Translated code is written while the mapping is readable and writable
//! (`PROT_READ | PROT_WRITE`), then the mapping is switched to readable and
//! executable (`PROT_READ | PROT_EXEC`) with `mprotect`. A mapping is never
//! writable and executable at the same time.
//!
//! The two types enforce the transition at compile time: [`WritableCode`]
//! offers mutable access but cannot be called, and [`ExecutableCode`] can be
//! called but offers no mutable access.

use std::io;
use std::ptr::NonNull;

/// Anonymous memory that is readable and writable, but not executable.
pub struct WritableCode {
    mapping: Mapping,
}

/// Anonymous memory that is readable and executable, but not writable.
///
/// The memory is immutable for its whole lifetime. Calling into it is
/// `unsafe` and is the caller's responsibility: the bytes must form valid
/// machine code for the current CPU, and the caller must use a function
/// signature that matches the generated code.
pub struct ExecutableCode {
    mapping: Mapping,
}

impl WritableCode {
    /// Reserve `len` bytes of anonymous readable/writable memory.
    ///
    /// # Errors
    ///
    /// Returns an error when `len` is zero or the platform refuses the
    /// mapping.
    pub fn new(len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable memory length must be non-zero",
            ));
        }
        let mapping = Mapping::map(len, libc::PROT_READ | libc::PROT_WRITE)?;
        Ok(Self { mapping })
    }

    /// Size of the writable mapping in bytes.
    pub fn len(&self) -> usize {
        self.mapping.len
    }

    /// Returns `true` when the mapping length is zero.
    pub fn is_empty(&self) -> bool {
        self.mapping.len == 0
    }

    /// The writable bytes, for the caller to fill with generated code.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is owned by `self`, is at least `len` bytes
        // long, and is currently mapped readable and writable. `&mut self`
        // guarantees exclusive access for the lifetime of the returned slice.
        unsafe { std::slice::from_raw_parts_mut(self.mapping.ptr.as_ptr(), self.mapping.len) }
    }

    /// Switch the mapping to read/execute and return the sealed code.
    ///
    /// After this call the bytes can no longer be written through this API.
    ///
    /// # Errors
    ///
    /// Returns an error if the platform rejects the `mprotect` transition.
    pub fn make_executable(self) -> io::Result<ExecutableCode> {
        self.mapping.protect(libc::PROT_READ | libc::PROT_EXEC)?;
        Ok(ExecutableCode {
            mapping: self.mapping,
        })
    }
}

impl ExecutableCode {
    /// Copy `code` into fresh W^X memory and seal it read/execute.
    ///
    /// # Errors
    ///
    /// Returns an error when `code` is empty or the platform refuses the
    /// mapping or the permission transition.
    pub fn from_code(code: &[u8]) -> io::Result<Self> {
        let mut writable = WritableCode::new(code.len())?;
        writable.as_mut_slice().copy_from_slice(code);
        writable.make_executable()
    }

    /// Entry address of the sealed code.
    ///
    /// The pointer stays valid until this value is dropped.
    pub fn as_ptr(&self) -> *const u8 {
        self.mapping.ptr.as_ptr()
    }

    /// Size of the writable mapping in bytes.
    /// Size of the sealed executable mapping in bytes.
    pub fn len(&self) -> usize {
        self.mapping.len
    }

    /// Returns `true` when the mapping length is zero.
    pub fn is_empty(&self) -> bool {
        self.mapping.len == 0
    }

    /// View the sealed code bytes. The mapping is readable, so this is safe.
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: the mapping is owned by `self`, is `len` bytes long, and
        // is mapped readable for its whole lifetime after sealing.
        unsafe { std::slice::from_raw_parts(self.mapping.ptr.as_ptr(), self.mapping.len) }
    }
}

struct Mapping {
    ptr: NonNull<u8>,
    len: usize,
}

impl Mapping {
    fn map(len: usize, protection: libc::c_int) -> io::Result<Self> {
        // SAFETY: a fresh anonymous private mapping with no file descriptor.
        // The returned address is checked against MAP_FAILED below.
        let address = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                protection,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if address == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let ptr = NonNull::new(address.cast()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::OutOfMemory, "mmap returned a null address")
        })?;
        Ok(Self { ptr, len })
    }

    fn protect(&self, protection: libc::c_int) -> io::Result<()> {
        // SAFETY: `self.ptr` is the page-aligned base of a live mapping of
        // `self.len` bytes owned by this value, which is exactly what
        // `mprotect` requires. `self` is borrowed, so the mapping is alive.
        let result = unsafe { libc::mprotect(self.ptr.as_ptr().cast(), self.len, protection) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the pointer and length describe a live mapping created by
        // `Mapping::map`, and this is the only owner that unmaps it.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

// SAFETY: a `Mapping` exclusively owns an anonymous memory region. Moving
// that ownership to another thread is safe, and sharing `&Mapping` is safe
// because the region has no interior mutability: writes require `&mut` (only
// available before sealing) and the sealed mapping is never modified again.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

// SAFETY: `ExecutableCode` only exposes an immutable, read/execute mapping
// plus a pointer to it. It is safe to move it between threads and to share it
// between threads; invoking the code is an unsafe operation performed by the
// caller with its own preconditions.
unsafe impl Send for ExecutableCode {}
unsafe impl Sync for ExecutableCode {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Permission string of the mapping that contains `address`, read from
    /// `/proc/self/maps` on Linux.
    #[cfg(target_os = "linux")]
    fn permissions(address: usize) -> Option<String> {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let range = fields.next()?;
            let perms = fields.next()?;
            let (start, end) = range.split_once('-')?;
            let start = usize::from_str_radix(start, 16).ok()?;
            let end = usize::from_str_radix(end, 16).ok()?;
            if (start..end).contains(&address) {
                return Some(perms.to_owned());
            }
        }
        None
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn transitions_from_read_write_to_read_execute_and_unmaps_on_drop() {
        let mut writable = WritableCode::new(16).unwrap();
        let address = writable.as_mut_slice().as_ptr() as usize;
        assert_eq!(permissions(address).as_deref(), Some("rw-p"));

        writable.as_mut_slice()[0] = 0xc3; // ret
        let executable = writable.make_executable().unwrap();
        assert_eq!(permissions(address).as_deref(), Some("r-xp"));
        assert_eq!(
            executable.as_bytes(),
            &[0xc3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );

        drop(executable);
        assert_eq!(permissions(address), None);
    }

    #[test]
    fn executes_sealed_code() {
        // mov eax, 42; ret
        let code = [0xb8, 42, 0, 0, 0, 0xc3];
        let executable = ExecutableCode::from_code(&code).unwrap();
        let function: extern "C" fn() -> u32 = unsafe {
            // SAFETY: the bytes are the hand-assembled `mov eax, 42; ret`
            // sequence above, sealed read/execute, and the signature matches
            // the code (no arguments, 32-bit return value in eax).
            std::mem::transmute(executable.as_ptr())
        };
        assert_eq!(function(), 42);
    }

    #[test]
    fn rejects_empty_allocations() {
        assert!(WritableCode::new(0).is_err());
    }
}
