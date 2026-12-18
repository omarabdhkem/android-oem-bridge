//! Pluggable translation backends.
//!
//! A backend turns ARM64 function bytes into x86_64 machine code. Two
//! implementations are provided:
//!
//! - [`ReferenceBackend`] decodes and translates the documented minimal
//!   ARM64 subset in-process. It is deterministic and always available.
//! - [`DynamicBackend`] delegates to an external upstream backend through
//!   `libloading` when a compatible library and adapter symbol are present.
//!   It reports [`TranslationError::BackendUnavailable`] otherwise.

use std::path::Path;

use crate::arm64;
use crate::error::TranslationError;
use crate::x86_64;

/// The input of a translation request.
#[derive(Debug, Clone, Copy)]
pub struct TranslationRequest<'a> {
    /// ARM64 machine code of one function.
    pub code: &'a [u8],
    /// Guest virtual address the code was loaded at. The reference backend
    /// does not need it (the supported subset has no PC-relative
    /// instructions); external backends may use it for diagnostics.
    pub guest_address: u64,
}

/// Translated x86_64 machine code for one function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedBlock {
    code: Vec<u8>,
}

impl TranslatedBlock {
    /// Wrap raw translated x86_64 bytes.
    pub fn new(code: Vec<u8>) -> Self {
        Self { code }
    }

    /// Borrow the translated machine code bytes.
    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// Consume the block and return the owned machine code bytes.
    pub fn into_code(self) -> Vec<u8> {
        self.code
    }
}

/// A pluggable ARM64-to-x86_64 translation backend.
///
/// Implementations must be usable from multiple threads at once: the
/// `NativeBridge` may translate trampolines concurrently.
pub trait TranslationBackend: Send + Sync {
    /// Stable identifier of the backend, used in diagnostics and cache keys.
    fn name(&self) -> &str;

    /// Translate one ARM64 function into x86_64 code.
    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> Result<TranslatedBlock, TranslationError>;
}

/// Deterministic in-process backend for the documented ARM64 subset.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReferenceBackend;

impl ReferenceBackend {
    /// Create a reference backend.
    pub fn new() -> Self {
        Self
    }
}

impl TranslationBackend for ReferenceBackend {
    fn name(&self) -> &str {
        "reference-arm64-subset"
    }

    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> Result<TranslatedBlock, TranslationError> {
        if request.code.is_empty() {
            return Err(TranslationError::EmptyInput);
        }
        if request.code.len() % 4 != 0 {
            let offset = request.code.len() / 4 * 4;
            return Err(TranslationError::TruncatedInstruction {
                offset,
                remaining: request.code.len() - offset,
            });
        }

        let mut output = Vec::new();
        for (index, chunk) in request.code.chunks_exact(4).enumerate() {
            let offset = index * 4;
            let word = u32::from_le_bytes(chunk.try_into().expect("four-byte instruction"));
            let instruction = arm64::decode(word, offset)?;
            x86_64::emit(&mut output, instruction, offset)?;
            if instruction == arm64::Arm64Instruction::Return {
                return Ok(TranslatedBlock::new(output));
            }
        }

        Err(TranslationError::MissingReturn)
    }
}

/// Adapter symbol an external backend must export.
pub const ADAPTER_SYMBOL_NAME: &str = "oem_translate_function_v1";
/// NUL-terminated form of [`ADAPTER_SYMBOL_NAME`], as passed to `dlsym`.
pub const ADAPTER_SYMBOL: &[u8] = b"oem_translate_function_v1\0";

/// Environment variable that selects an explicit external backend library.
pub const BACKEND_ENV_VAR: &str = "OEM_TRANSLATION_BACKEND";

/// Names probed when no explicit backend is configured.
pub const DEFAULT_BACKEND_CANDIDATES: &[&str] = &[
    "libberberis_arm64.so",
    "libdigitalis_arm64.so",
    "libdigitalis.so",
];

/// Upper bound for a single translated function.
pub const MAX_TRANSLATED_LEN: usize = 1 << 20;

/// Adapter ABI v1:
///
/// ```c
/// int32_t oem_translate_function_v1(const uint8_t* arm64_code,
///                                   size_t arm64_len,
///                                   uint64_t guest_address,
///                                   uint8_t* out,
///                                   size_t out_capacity,
///                                   size_t* out_len);
/// ```
///
/// Returns `0` on success, `1` when the input is outside the backend's
/// supported subset, and any other value for an internal failure. On
/// success the backend writes the x86_64 code to `out` and its length to
/// `out_len`.
type AdapterFn = unsafe extern "C" fn(*const u8, usize, u64, *mut u8, usize, *mut usize) -> i32;

/// A backend loaded from an external shared library through `libloading`.
///
/// The backend is selected explicitly via [`BACKEND_ENV_VAR`] or discovered
/// from [`DEFAULT_BACKEND_CANDIDATES`]. It must export [`ADAPTER_SYMBOL_NAME`].
pub struct DynamicBackend {
    name: String,
    adapter: AdapterFn,
    // Kept alive for as long as the adapter function pointer is used.
    _library: libloading::Library,
}

impl std::fmt::Debug for DynamicBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DynamicBackend")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl DynamicBackend {
    /// Load an external backend from `path` and resolve the adapter symbol.
    ///
    /// # Errors
    ///
    /// Returns [`TranslationError::BackendUnavailable`] when the library
    /// cannot be opened or does not export the adapter symbol.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, TranslationError> {
        let path = path.as_ref();
        let name = path.display().to_string();
        // SAFETY: loading an arbitrary shared library runs its initializers.
        // This is an explicit opt-in through an environment variable or a
        // well-known library name, and the library handle is kept alive for
        // the lifetime of the backend.
        let library = unsafe { libloading::Library::new(path) }.map_err(|error| {
            TranslationError::BackendUnavailable {
                reason: format!("failed to load {name}: {error}"),
            }
        })?;
        // SAFETY: the symbol is looked up by its documented NUL-terminated
        // name and only used after checking that it resolved. The caller of
        // the library is responsible for the library actually implementing
        // the adapter ABI.
        let adapter: libloading::Symbol<'_, AdapterFn> = unsafe { library.get(ADAPTER_SYMBOL) }
            .map_err(|error| TranslationError::BackendUnavailable {
                reason: format!("{name} does not export {ADAPTER_SYMBOL_NAME}: {error}"),
            })?;
        Ok(Self {
            name,
            adapter: *adapter,
            _library: library,
        })
    }

    /// Discover an external backend.
    ///
    /// When [`BACKEND_ENV_VAR`] is set, that library is required and errors
    /// are reported instead of falling back. Otherwise the well-known
    /// library names are probed in order; the first loadable one wins.
    pub fn discover() -> Result<Self, TranslationError> {
        if let Some(path) = std::env::var_os(BACKEND_ENV_VAR) {
            return Self::load(path);
        }
        let mut reasons = Vec::new();
        for candidate in DEFAULT_BACKEND_CANDIDATES {
            match Self::load(candidate) {
                Ok(backend) => return Ok(backend),
                Err(error) => reasons.push(error.to_string()),
            }
        }
        Err(TranslationError::BackendUnavailable {
            reason: format!("no external backend found ({})", reasons.join("; ")),
        })
    }
}

impl TranslationBackend for DynamicBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> Result<TranslatedBlock, TranslationError> {
        let mut output = vec![0u8; MAX_TRANSLATED_LEN];
        let mut output_len = 0usize;
        // SAFETY: the pointers refer to live buffers of the lengths passed
        // for the duration of the call, and the adapter function pointer was
        // resolved from a library kept alive by `self`.
        let status = unsafe {
            (self.adapter)(
                request.code.as_ptr(),
                request.code.len(),
                request.guest_address,
                output.as_mut_ptr(),
                output.len(),
                &mut output_len,
            )
        };
        match status {
            0 => {
                if output_len == 0 || output_len > output.len() {
                    return Err(TranslationError::BackendFailure {
                        reason: format!(
                            "adapter reported a translated length of {output_len} for a {}-byte buffer",
                            output.len()
                        ),
                    });
                }
                output.truncate(output_len);
                Ok(TranslatedBlock::new(output))
            }
            1 => Err(TranslationError::BackendRejected { status }),
            status => Err(TranslationError::BackendFailure {
                reason: format!("adapter returned status {status}"),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_backend_translates_the_subset() {
        let backend = ReferenceBackend::new();
        // add x0, x0, x1; ret
        let block = backend
            .translate(&TranslationRequest {
                code: &[0x00, 0x00, 0x01, 0x8b, 0xc0, 0x03, 0x5f, 0xd6],
                guest_address: 0x1000,
            })
            .unwrap();
        assert!(!block.code().is_empty());
        assert_eq!(backend.name(), "reference-arm64-subset");
    }

    #[test]
    fn reference_backend_reports_unsupported_instructions() {
        let backend = ReferenceBackend::new();
        // mul x0, x0, x1; ret
        let error = backend
            .translate(&TranslationRequest {
                code: &[0x00, 0x7c, 0x01, 0x9b, 0xc0, 0x03, 0x5f, 0xd6],
                guest_address: 0,
            })
            .unwrap_err();
        assert!(matches!(
            error,
            TranslationError::UnsupportedInstruction { offset: 0, .. }
        ));
    }

    #[test]
    fn reference_backend_requires_a_return() {
        let backend = ReferenceBackend::new();
        let error = backend
            .translate(&TranslationRequest {
                code: &[0x00, 0x00, 0x01, 0x8b],
                guest_address: 0,
            })
            .unwrap_err();
        assert_eq!(error, TranslationError::MissingReturn);
    }

    #[test]
    fn dynamic_backend_reports_a_missing_library() {
        let error = DynamicBackend::load("/nonexistent/libberberis_arm64.so").unwrap_err();
        assert!(matches!(error, TranslationError::BackendUnavailable { .. }));
    }
}
