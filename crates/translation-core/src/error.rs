//! Typed translation errors for decoding, validation, and backend dispatch.

use thiserror::Error;

/// Errors produced while translating or executing ARM64 code.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum TranslationError {
    /// The input contained an ARM64 instruction outside the documented
    /// supported subset.
    #[error("unsupported ARM64 instruction 0x{word:08x} at code offset {offset}")]
    UnsupportedInstruction {
        /// The raw 32-bit instruction word that was not accepted.
        word: u32,
        /// Byte offset of the instruction within the input.
        offset: usize,
    },
    /// The instruction is supported, but uses a register outside the
    /// documented subset.
    #[error("unsupported ARM64 register X{register} at code offset {offset}")]
    UnsupportedRegister {
        /// The register number (`0..=31`, where 31 means XZR/SP by encoding).
        register: u8,
        /// Byte offset of the instruction within the input.
        offset: usize,
    },
    /// The input ends in the middle of an instruction.
    #[error("truncated ARM64 instruction at code offset {offset}: {remaining} trailing byte(s)")]
    TruncatedInstruction {
        /// Byte offset where the truncated instruction begins.
        offset: usize,
        /// Number of trailing bytes that could not form a full instruction.
        remaining: usize,
    },
    /// The function has no terminating `RET` within the supplied bytes.
    #[error("ARM64 function has no terminating RET instruction")]
    MissingReturn,
    /// The input was empty.
    #[error("ARM64 input is empty")]
    EmptyInput,
    /// No translation backend could be loaded.
    #[error("translation backend unavailable: {reason}")]
    BackendUnavailable {
        /// Human-readable reason the backend could not be used.
        reason: String,
    },
    /// An external backend rejected the request.
    #[error("translation backend rejected the request with status {status}")]
    BackendRejected {
        /// Non-zero adapter status code.
        status: i32,
    },
    /// An external backend misbehaved or returned an invalid result.
    #[error("translation backend failure: {reason}")]
    BackendFailure {
        /// Human-readable failure detail.
        reason: String,
    },
}
