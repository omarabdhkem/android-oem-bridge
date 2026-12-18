//! Android `NativeBridgeItf` ABI entry points and a minimal ARM64 guest
//! loader, backed by the translation backends in `translation-core`.
//!
//! The official `NativeBridgeItf` symbol is defined in C
//! (`src/itf/native_bridge_itf.c`, compiled by `build.rs`) and forwards every
//! callback into [`native_bridge`]. The legacy `oem_bridge_*` callback
//! prototype remains available for the existing host-callback tests.
//!
//! Building the crate produces the cdylib artifact `libproxy_bridge.so`.

#![warn(missing_docs)]

use std::ffi::{c_char, c_int};

pub mod abi;
pub mod elf;
pub mod native_bridge;

static BACKEND: &[u8] = b"berberis/digitalis\0";

/// Host-provided callback signature used by the legacy `oem_bridge_*` prototype.
///
/// The callback receives a `u64` argument and returns an `i64`.
pub type HostCall = unsafe extern "C" fn(u64) -> i64;

/// Return the ABI version of the legacy `oem_bridge_*` prototype.
#[unsafe(no_mangle)]
pub extern "C" fn oem_bridge_abi_version() -> u32 {
    1
}

/// Return the backend identifier expected by bridge contract tests.
///
/// The returned pointer is NUL-terminated and valid for the process lifetime.
#[unsafe(no_mangle)]
pub extern "C" fn oem_bridge_backend_name() -> *const c_char {
    // `BACKEND` is a valid static byte string with a NUL terminator, so
    // the returned pointer is a valid NUL-terminated `c_char` sequence
    // for the lifetime of the static.
    BACKEND.as_ptr().cast()
}

/// Call a host callback if one was supplied, otherwise return `-1`.
///
/// # Safety
///
/// `callback`, when provided, must be a valid function pointer that is safe to
/// call with the given `argument` under the C ABI.
#[unsafe(no_mangle)]
pub extern "C" fn oem_bridge_call_i64(callback: Option<HostCall>, argument: u64) -> i64 {
    match callback {
        Some(callback) => {
            // SAFETY: `callback` is a valid `HostCall` (an `unsafe extern
            // "C" fn`) supplied by the caller, and `argument` is a valid
            // `u64`. Calling an `extern "C"` function never unwinds into
            // Rust, so the call is well-formed for any valid callback.
            unsafe { callback(argument) }
        }
        None => -1,
    }
}

/// Report a fixed bridge status (`0`) for contract tests.
#[unsafe(no_mangle)]
pub extern "C" fn oem_bridge_status() -> c_int {
    0
}

#[cfg(test)]
mod tests {
    use super::{HostCall, oem_bridge_abi_version, oem_bridge_call_i64};

    // This is an `unsafe extern "C"` function (a C ABI callback), so it is
    // valid to use as a `HostCall`.
    unsafe extern "C" fn double(value: u64) -> i64 {
        (value * 2) as i64
    }

    #[test]
    fn exposes_version_and_forwards_callback() {
        let callback: HostCall = double;
        assert_eq!(oem_bridge_abi_version(), 1);
        assert_eq!(oem_bridge_call_i64(Some(callback), 21), 42);
        assert_eq!(oem_bridge_call_i64(None, 21), -1);
    }
}
