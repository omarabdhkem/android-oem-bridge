//! Translation cache, x86_64 primitives, ARM64 reference translation, and
//! W^X executable memory and bounded ARM64 execution for NativeBridge.

pub mod arm64;
pub mod backend;
pub mod code_cache;
pub mod error;
pub mod exec_mem;
pub mod executor;
pub mod memory;
pub mod simd_bridge;
mod x86_64;

pub use backend::{
    DynamicBackend, HybridBackend, ReferenceBackend, TranslatedBlock, TranslationBackend,
    TranslationRequest,
};
pub use error::TranslationError;
pub use exec_mem::{ExecutableCode, WritableCode};
pub use executor::{ExecutionPlan, MAX_EXECUTION_STEPS};
pub use memory::GuestMemory;
