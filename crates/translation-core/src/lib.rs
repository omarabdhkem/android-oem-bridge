//! Translation cache, x86_64 primitives, ARM64 reference translation, and
//! W^X executable memory for the Android NativeBridge proof of concept.

#![warn(missing_docs)]

pub mod arm64;
pub mod backend;
pub mod code_cache;
pub mod error;
pub mod exec_mem;
pub mod simd_bridge;
mod x86_64;

pub use backend::{
    DynamicBackend, ReferenceBackend, TranslatedBlock, TranslationBackend, TranslationRequest,
};
pub use error::TranslationError;
pub use exec_mem::{ExecutableCode, WritableCode};
