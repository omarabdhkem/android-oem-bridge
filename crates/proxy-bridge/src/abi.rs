//! Rust mirrors of the C ABI declared in `src/itf/native_bridge_abi.h`.
//!
//! These definitions exist so Rust (and integration tests) can inspect the
//! exported `NativeBridgeItf` object. The C header is authoritative for the
//! layout; `docs/NATIVE_BRIDGE_CONTRACT.md` records the field-by-field
//! correspondence with AOSP.

use std::ffi::{c_char, c_int, c_void};

/// Version of the interface this bridge advertises.
pub const SUPPORTED_NATIVE_BRIDGE_VERSION: u32 = 3;
/// Newest AOSP layout the struct declaration tracks.
pub const NATIVE_BRIDGE_LAYOUT_VERSION: u32 = 6;

/// Signal handler signature used by the runtime callback table.
pub type NativeBridgeSignalHandlerFn =
    unsafe extern "C" fn(c_int, *mut c_void, *mut c_void) -> bool;

/// Opaque linker namespace. The bridge never dereferences it.
#[repr(C)]
pub struct NativeBridgeNamespace {
    _private: [u8; 0],
}

/// Runtime callbacks provided by the Android runtime.
///
/// The bridge accepts the pointer for ABI compatibility but does not retain or
/// call it.
#[repr(C)]
pub struct NativeBridgeRuntimeCallbacks {
    /// Returns the JNI shorty for a native method.
    pub get_method_shorty: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const c_char>,
    /// Returns the number of native methods in a class.
    pub get_native_method_count: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32>,
    /// Fills native method descriptors for a class.
    pub get_native_methods:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, u32) -> u32>,
}

/// Environment values the runtime may request through `getAppEnv`.
#[repr(C)]
pub struct NativeBridgeRuntimeValues {
    /// Target OS architecture name.
    pub os_arch: *const c_char,
    /// Primary CPU ABI name.
    pub cpu_abi: *const c_char,
    /// Secondary CPU ABI name.
    pub cpu_abi2: *const c_char,
    /// Pointer to an array of supported ABI name pointers.
    pub supported_abis: *const *const c_char,
    /// Number of entries in `supported_abis`.
    pub abi_count: i32,
}

/// Mirror of AOSP `NativeBridgeCallbacks` through version 6.
///
/// Field order/layout must match the C ABI declaration.
#[repr(C)]
pub struct NativeBridgeCallbacks {
    /// Interface version implemented by this bridge.
    pub version: u32,
    /// Initializes the bridge for a guest instruction set.
    pub initialize: Option<
        unsafe extern "C" fn(
            *const NativeBridgeRuntimeCallbacks,
            *const c_char,
            *const c_char,
        ) -> bool,
    >,
    /// Loads a guest shared library and returns an opaque handle.
    pub load_library: Option<unsafe extern "C" fn(*const c_char, c_int) -> *mut c_void>,
    /// Resolves a symbol to a callable trampoline address.
    pub get_trampoline:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u32) -> *mut c_void>,
    /// Reports whether a library path/name is supported by the bridge.
    pub is_supported: Option<unsafe extern "C" fn(*const c_char) -> bool>,
    /// Returns runtime environment values for the requested instruction set.
    pub get_app_env:
        Option<unsafe extern "C" fn(*const c_char) -> *const NativeBridgeRuntimeValues>,
    /// Reports compatibility with a requested NativeBridge version.
    pub is_compatible_with: Option<unsafe extern "C" fn(u32) -> bool>,
    /// Returns an optional signal handler for a signal number.
    pub get_signal_handler:
        Option<unsafe extern "C" fn(c_int) -> Option<NativeBridgeSignalHandlerFn>>,
    /// Unloads a previously loaded library handle.
    pub unload_library: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    /// Returns the last thread-local error message.
    pub get_error: Option<unsafe extern "C" fn() -> *const c_char>,
    /// Reports whether a path is supported in namespace-aware loading mode.
    pub is_path_supported: Option<unsafe extern "C" fn(*const c_char) -> bool>,
    /// Reserved/legacy anonymous-namespace initializer slot.
    pub unused_init_anonymous_namespace:
        Option<unsafe extern "C" fn(*const c_char, *const c_char) -> bool>,
    /// Creates a linker namespace (v3+).
    pub create_namespace: Option<
        unsafe extern "C" fn(
            *const c_char,
            *const c_char,
            *const c_char,
            u64,
            *const c_char,
            *mut NativeBridgeNamespace,
        ) -> *mut NativeBridgeNamespace,
    >,
    /// Links two linker namespaces (v3+).
    pub link_namespaces: Option<
        unsafe extern "C" fn(
            *mut NativeBridgeNamespace,
            *mut NativeBridgeNamespace,
            *const c_char,
        ) -> bool,
    >,
    /// Loads a library within a linker namespace (v3+).
    pub load_library_ext: Option<
        unsafe extern "C" fn(*const c_char, c_int, *mut NativeBridgeNamespace) -> *mut c_void,
    >,
    /// Returns the vendor namespace (v5+).
    pub get_vendor_namespace: Option<unsafe extern "C" fn() -> *mut NativeBridgeNamespace>,
    /// Returns an exported namespace by name (v6+).
    pub get_exported_namespace:
        Option<unsafe extern "C" fn(*const c_char) -> *mut NativeBridgeNamespace>,
    /// Hook invoked before zygote fork (v6+).
    pub pre_zygote_fork: Option<unsafe extern "C" fn()>,
}

/// Address of the `NativeBridgeItf` object exported by the bridge.
pub fn native_bridge_itf() -> *const NativeBridgeCallbacks {
    #[allow(non_upper_case_globals)]
    unsafe extern "C" {
        static NativeBridgeItf: NativeBridgeCallbacks;
    }

    // SAFETY: `NativeBridgeItf` is defined by the C entry-point object that
    // is linked into this crate. It is initialized once and never mutated.
    &raw const NativeBridgeItf
}

/// C-visible accessor that keeps the `NativeBridgeItf` object linked into the
/// cdylib (the linker only pulls an archive member that something references).
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_interface() -> *const NativeBridgeCallbacks {
    native_bridge_itf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_abi_reports_version_three() {
        // SAFETY: the interface object is initialized by the C initializer
        // and lives for the process lifetime; it is only read here.
        let itf = unsafe { &*native_bridge_itf() };
        assert_eq!(itf.version, SUPPORTED_NATIVE_BRIDGE_VERSION);
        assert_eq!(NATIVE_BRIDGE_LAYOUT_VERSION, 6);
    }

    #[test]
    fn rust_mirror_matches_the_pinned_c_layout() {
        use std::mem::{offset_of, size_of};

        assert_eq!(size_of::<NativeBridgeRuntimeCallbacks>(), 24);
        assert_eq!(size_of::<NativeBridgeCallbacks>(), 144);
        assert_eq!(offset_of!(NativeBridgeCallbacks, version), 0);
        assert_eq!(offset_of!(NativeBridgeCallbacks, initialize), 8);
        assert_eq!(offset_of!(NativeBridgeCallbacks, load_library), 16);
        assert_eq!(offset_of!(NativeBridgeCallbacks, get_trampoline), 24);
        assert_eq!(offset_of!(NativeBridgeCallbacks, is_supported), 32);
        assert_eq!(offset_of!(NativeBridgeCallbacks, get_app_env), 40);
        assert_eq!(offset_of!(NativeBridgeCallbacks, is_compatible_with), 48);
        assert_eq!(offset_of!(NativeBridgeCallbacks, get_signal_handler), 56);
        assert_eq!(offset_of!(NativeBridgeCallbacks, unload_library), 64);
        assert_eq!(offset_of!(NativeBridgeCallbacks, get_error), 72);
        assert_eq!(offset_of!(NativeBridgeCallbacks, is_path_supported), 80);
        assert_eq!(
            offset_of!(NativeBridgeCallbacks, unused_init_anonymous_namespace),
            88
        );
        assert_eq!(offset_of!(NativeBridgeCallbacks, create_namespace), 96);
        assert_eq!(offset_of!(NativeBridgeCallbacks, link_namespaces), 104);
        assert_eq!(offset_of!(NativeBridgeCallbacks, load_library_ext), 112);
        assert_eq!(offset_of!(NativeBridgeCallbacks, get_vendor_namespace), 120);
        assert_eq!(
            offset_of!(NativeBridgeCallbacks, get_exported_namespace),
            128
        );
        assert_eq!(offset_of!(NativeBridgeCallbacks, pre_zygote_fork), 136);
    }
}
