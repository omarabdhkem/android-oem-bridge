//! Pluggable translation backends.
//!
//! A backend turns ARM64 function bytes into a native x86_64 block or an
//! executable reference plan. Two implementations are provided:
//!
//! - [`ReferenceBackend`] decodes and translates the documented minimal
//!   ARM64 subset in-process. It is deterministic and always available.
//! - [`DynamicBackend`] delegates to an external backend through `libloading`
//!   when a compatible library and adapter symbol are present.
//!   It reports [`TranslationError::BackendUnavailable`] otherwise.

use std::path::Path;
use std::sync::Arc;

use crate::arm64;
use crate::error::TranslationError;
use crate::executor::ExecutionPlan;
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

/// A native x86_64 block or a bounded ARM64 execution plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedBlock {
    representation: TranslatedRepresentation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TranslatedRepresentation {
    X86_64(Vec<u8>),
    Interpreted(Arc<ExecutionPlan>),
}

impl TranslatedBlock {
    pub fn new(code: Vec<u8>) -> Self {
        Self {
            representation: TranslatedRepresentation::X86_64(code),
        }
    }

    pub fn interpreted(execution_plan: Arc<ExecutionPlan>) -> Self {
        Self {
            representation: TranslatedRepresentation::Interpreted(execution_plan),
        }
    }

    pub fn code(&self) -> Option<&[u8]> {
        match &self.representation {
            TranslatedRepresentation::X86_64(code) => Some(code),
            TranslatedRepresentation::Interpreted(_) => None,
        }
    }

    pub fn into_code(self) -> Option<Vec<u8>> {
        match self.representation {
            TranslatedRepresentation::X86_64(code) => Some(code),
            TranslatedRepresentation::Interpreted(_) => None,
        }
    }

    pub fn execution_plan(&self) -> Option<&Arc<ExecutionPlan>> {
        match &self.representation {
            TranslatedRepresentation::X86_64(_) => None,
            TranslatedRepresentation::Interpreted(plan) => Some(plan),
        }
    }
}

/// A pluggable ARM64-to-x86_64 execution backend.
///
/// Implementations must be usable from multiple threads at once: the
/// `NativeBridge` may translate trampolines concurrently.
pub trait TranslationBackend: Send + Sync {
    /// Stable identifier of the backend, used in diagnostics and cache keys.
    fn name(&self) -> &str;

    /// Prepare one ARM64 function for native or interpreted execution.
    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> Result<TranslatedBlock, TranslationError>;
}

/// Deterministic in-process backend for the documented ARM64 subset.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReferenceBackend;

impl ReferenceBackend {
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
        let mut native_subset = true;
        for (index, chunk) in request.code.chunks_exact(4).enumerate() {
            let offset = index * 4;
            let word = u32::from_le_bytes(chunk.try_into().expect("four-byte instruction"));
            let instruction = arm64::decode(word, offset)?;
            if !can_emit_native(instruction) {
                native_subset = false;
                break;
            }
            x86_64::emit(&mut output, instruction, offset)?;
            if instruction == arm64::Arm64Instruction::Return {
                return Ok(TranslatedBlock::new(output));
            }
        }

        if native_subset {
            return Err(TranslationError::MissingReturn);
        }
        Ok(TranslatedBlock::interpreted(Arc::new(
            ExecutionPlan::compile(request.code)?,
        )))
    }
}

fn can_emit_native(instruction: arm64::Arm64Instruction) -> bool {
    match instruction {
        arm64::Arm64Instruction::Add { rd, rn, rm }
        | arm64::Arm64Instruction::Sub { rd, rn, rm } => rd < 6 && rn < 6 && rm < 6,
        arm64::Arm64Instruction::MovRegister { rd, rm } => rd < 6 && rm < 6,
        arm64::Arm64Instruction::MovImmediate { rd, .. } => rd < 6,
        arm64::Arm64Instruction::Return => true,
        _ => false,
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

/// Reference-first backend that delegates unsupported instructions to an
/// optional external adapter discovered during initialization.
pub struct HybridBackend {
    reference: ReferenceBackend,
    external: Option<Box<dyn TranslationBackend>>,
}

impl std::fmt::Debug for HybridBackend {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HybridBackend")
            .field(
                "external",
                &self.external.as_ref().map(|backend| backend.name()),
            )
            .finish()
    }
}

impl HybridBackend {
    /// Probe the configured or conventional library names once.
    pub fn discover() -> Result<Self, TranslationError> {
        let external = if std::env::var_os(BACKEND_ENV_VAR).is_some() {
            Some(Box::new(DynamicBackend::discover()?) as Box<dyn TranslationBackend>)
        } else {
            DynamicBackend::discover()
                .ok()
                .map(|backend| Box::new(backend) as Box<dyn TranslationBackend>)
        };
        Ok(Self {
            reference: ReferenceBackend::new(),
            external,
        })
    }

    /// Build a hybrid backend with a known optional dynamic backend.
    pub fn with_external(external: Option<Box<dyn TranslationBackend>>) -> Self {
        Self {
            reference: ReferenceBackend::new(),
            external,
        }
    }
}

impl TranslationBackend for HybridBackend {
    fn name(&self) -> &str {
        "hybrid-reference"
    }

    fn translate(
        &self,
        request: &TranslationRequest<'_>,
    ) -> Result<TranslatedBlock, TranslationError> {
        match self.reference.translate(request) {
            Ok(block) => Ok(block),
            Err(reference_error) => {
                let Some(external) = &self.external else {
                    return Err(reference_error);
                };
                match external.translate(request) {
                    Ok(block) => Ok(block),
                    Err(TranslationError::BackendRejected { .. }) => Err(reference_error),
                    Err(error) => Err(error),
                }
            }
        }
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubExternal {
        calls: Arc<AtomicUsize>,
        reject: bool,
    }

    impl TranslationBackend for StubExternal {
        fn name(&self) -> &str {
            "stub-external"
        }

        fn translate(
            &self,
            _request: &TranslationRequest<'_>,
        ) -> Result<TranslatedBlock, TranslationError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if self.reject {
                Err(TranslationError::BackendRejected { status: 1 })
            } else {
                Ok(TranslatedBlock::new(vec![0xc3]))
            }
        }
    }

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
        assert!(!block.code().unwrap().is_empty());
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

    #[test]
    fn hybrid_executes_the_reference_subset_without_an_external_backend() {
        let backend = HybridBackend::with_external(None);
        let block = backend
            .translate(&TranslationRequest {
                code: &[
                    0x40, 0x05, 0x80, 0xd2, // movz x0, #42
                    0xc0, 0x03, 0x5f, 0xd6, // ret
                ],
                guest_address: 0,
            })
            .unwrap();
        assert!(block.execution_plan().is_none());
        assert_eq!(backend.name(), "hybrid-reference");
    }

    #[test]
    fn hybrid_delegates_reference_rejections_to_external_backend() {
        let calls = Arc::new(AtomicUsize::new(0));
        let external = Box::new(StubExternal {
            calls: Arc::clone(&calls),
            reject: false,
        });
        let backend = HybridBackend::with_external(Some(external));
        let block = backend
            .translate(&TranslationRequest {
                code: &[
                    0x00, 0x7c, 0x01, 0x9b, // mul x0, x0, x1
                    0xc0, 0x03, 0x5f, 0xd6, // ret
                ],
                guest_address: 0,
            })
            .unwrap();
        assert_eq!(block.code(), Some(&[0xc3][..]));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn hybrid_returns_the_reference_error_if_external_rejects_too() {
        let backend = HybridBackend::with_external(Some(Box::new(StubExternal {
            calls: Arc::new(AtomicUsize::new(0)),
            reject: true,
        })));
        let error = backend
            .translate(&TranslationRequest {
                code: &[
                    0x00, 0x7c, 0x01, 0x9b, // mul x0, x0, x1
                    0xc0, 0x03, 0x5f, 0xd6, // ret
                ],
                guest_address: 0,
            })
            .unwrap_err();
        assert!(matches!(
            error,
            TranslationError::UnsupportedInstruction {
                word: 0x9b01_7c00,
                offset: 0
            }
        ));
    }
}
