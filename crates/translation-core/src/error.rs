use thiserror::Error;

/// Errors produced while translating or executing ARM64 code.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TranslationError {
    /// The input contained an ARM64 instruction outside the documented
    /// supported subset.
    #[error("unsupported ARM64 instruction 0x{word:08x} at code offset {offset}")]
    UnsupportedInstruction { word: u32, offset: usize },
    /// The instruction is supported, but uses a register outside the
    /// documented subset.
    #[error("unsupported ARM64 register X{register} at code offset {offset}")]
    UnsupportedRegister { register: u8, offset: usize },
    /// The input ends in the middle of an instruction.
    #[error("truncated ARM64 instruction at code offset {offset}: {remaining} trailing byte(s)")]
    TruncatedInstruction { offset: usize, remaining: usize },
    /// The function has no terminating `RET` within the supplied bytes.
    #[error("ARM64 function has no terminating RET instruction")]
    MissingReturn,
    /// The input was empty.
    #[error("ARM64 input is empty")]
    EmptyInput,
    /// A branch resolved outside the current function or to a misaligned PC.
    #[error("invalid ARM64 branch target 0x{target:x}")]
    InvalidBranchTarget { target: i64 },
    /// The reference executor exhausted the caller-provided instruction budget.
    #[error("ARM64 execution exceeded max_steps={max_steps}")]
    StepBudgetExceeded { max_steps: usize },
    /// A guest load/store fell outside every mapped virtual-memory region.
    #[error("guest memory access out of bounds at 0x{address:x} for {width} byte(s)")]
    MemoryOutOfBounds { address: u64, width: usize },
    /// A virtual memory region has an invalid or overflowing range.
    #[error("invalid guest memory region at 0x{base:x} with size {size}")]
    InvalidMemoryRegion { base: u64, size: usize },
    /// Two guest virtual-memory regions overlap.
    #[error("guest memory regions overlap at 0x{address:x}")]
    OverlappingMemoryRegion { address: u64 },
    /// No translation backend could be loaded.
    #[error("translation backend unavailable: {reason}")]
    BackendUnavailable { reason: String },
    /// An external backend rejected the request.
    #[error("translation backend rejected the request with status {status}")]
    BackendRejected { status: i32 },
    /// An external backend misbehaved or returned an invalid result.
    #[error("translation backend failure: {reason}")]
    BackendFailure { reason: String },
}
