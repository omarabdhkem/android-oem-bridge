//! Rust implementation of the `NativeBridgeItf` callbacks.
//!
//! The C entry points in `src/itf/native_bridge_itf.c` forward here. This
//! module owns the bridge state (loaded guest libraries, translated
//! trampolines) and selects a [`TranslationBackend`].
//!
//! Thread safety: `initialize`, `loadLibrary`, `getTrampoline`,
//! `unloadLibrary`, and the namespace stubs share one global mutex, so they
//! may be called concurrently. `getError` is thread-local. All callbacks are
//! idempotent or return a defined error for invalid input.
//!
//! Ownership: handles returned by `loadLibrary` are owned by the bridge and
//! remain valid until `unloadLibrary` (or process exit). Trampoline code is
//! allocated in W^X memory and intentionally retained for the process
//! lifetime, even after `unloadLibrary`, so a stale host pointer can never
//! point at unmapped memory.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};

use translation_core::backend::BACKEND_ENV_VAR;
use translation_core::{
    DynamicBackend, ExecutableCode, ReferenceBackend, TranslationBackend, TranslationRequest,
};

use crate::abi::{
    NativeBridgeNamespace, NativeBridgeRuntimeCallbacks, NativeBridgeRuntimeValues,
    NativeBridgeSignalHandlerFn, SUPPORTED_NATIVE_BRIDGE_VERSION,
};
use crate::elf::LoadedLibrary;

static BACKEND: OnceLock<Box<dyn TranslationBackend>> = OnceLock::new();
static STATE: LazyLock<Mutex<BridgeState>> = LazyLock::new(|| Mutex::new(BridgeState::new()));
static NEXT_HANDLE: AtomicUsize = AtomicUsize::new(1);

thread_local! {
    static LAST_ERROR: RefCell<CString> =
        RefCell::new(CString::new("no error").expect("literal without NUL"));
}

struct BridgeState {
    libraries: HashMap<usize, LoadedLibrary>,
    trampolines: HashMap<(usize, String), usize>,
    // Sealed code is kept for the process lifetime; see the module docs.
    executable: Vec<ExecutableCode>,
}

impl BridgeState {
    fn new() -> Self {
        Self {
            libraries: HashMap::new(),
            trampolines: HashMap::new(),
            executable: Vec::new(),
        }
    }
}

fn state() -> MutexGuard<'static, BridgeState> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn set_last_error(message: impl AsRef<str>) {
    let bytes: Vec<u8> = message.as_ref().bytes().filter(|&byte| byte != 0).collect();
    let message = if bytes.is_empty() {
        CString::new("unknown error").expect("literal without NUL")
    } else {
        CString::new(bytes).expect("NUL bytes were filtered out")
    };
    LAST_ERROR.with(|slot| *slot.borrow_mut() = message);
}

/// # Safety
///
/// `pointer` must be null or point to a valid NUL-terminated C string that
/// stays valid for the returned lifetime.
unsafe fn c_str<'a>(pointer: *const c_char) -> Option<&'a CStr> {
    if pointer.is_null() {
        None
    } else {
        // SAFETY: guaranteed by the caller.
        Some(unsafe { CStr::from_ptr(pointer) })
    }
}

fn backend() -> Result<&'static dyn TranslationBackend, translation_core::TranslationError> {
    if let Some(backend) = BACKEND.get() {
        return Ok(backend.as_ref());
    }
    let selected = select_backend()?;
    // A concurrent caller may have won the race; its backend is equally
    // valid, so a failed set is not an error.
    let _ = BACKEND.set(selected);
    BACKEND
        .get()
        .map(|backend| backend.as_ref())
        .ok_or_else(|| translation_core::TranslationError::BackendUnavailable {
            reason: "backend initialization did not publish a backend".into(),
        })
}

fn select_backend() -> Result<Box<dyn TranslationBackend>, translation_core::TranslationError> {
    if std::env::var_os(BACKEND_ENV_VAR).is_some() {
        // An explicitly configured backend must not silently fall back.
        return Ok(Box::new(DynamicBackend::discover()?));
    }
    Ok(match DynamicBackend::discover() {
        Ok(dynamic) => Box::new(dynamic),
        Err(_) => Box::new(ReferenceBackend::new()),
    })
}

/// # Safety
///
/// `instruction_set` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oem_nb_initialize(
    _runtime_callbacks: *const NativeBridgeRuntimeCallbacks,
    _private_dir: *const c_char,
    instruction_set: *const c_char,
) -> bool {
    let Some(instruction_set) = (unsafe { c_str(instruction_set) }) else {
        set_last_error("initialize: null instruction set");
        return false;
    };
    match instruction_set.to_str() {
        Ok("arm64" | "arm64-v8a" | "aarch64") => {}
        Ok(other) => {
            set_last_error(format!("initialize: unsupported instruction set `{other}`"));
            return false;
        }
        Err(_) => {
            set_last_error("initialize: instruction set is not valid UTF-8");
            return false;
        }
    }

    match backend() {
        Ok(_) => true,
        Err(error) => {
            set_last_error(format!("initialize: {error}"));
            false
        }
    }
}

/// # Safety
///
/// `libpath` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oem_nb_load_library(libpath: *const c_char, _flag: c_int) -> *mut c_void {
    let Some(libpath) = (unsafe { c_str(libpath) }) else {
        set_last_error("loadLibrary: null library path");
        return std::ptr::null_mut();
    };
    let path = Path::new(OsStr::from_bytes(libpath.to_bytes()));
    match LoadedLibrary::load(path) {
        Ok(library) => {
            let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
            state().libraries.insert(handle, library);
            handle as *mut c_void
        }
        Err(error) => {
            set_last_error(format!("loadLibrary: {error}"));
            std::ptr::null_mut()
        }
    }
}

/// # Safety
///
/// `name` (and `shorty`, when non-null) must be valid NUL-terminated C
/// strings. `handle` must be a live handle returned by `loadLibrary`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oem_nb_get_trampoline(
    handle: *mut c_void,
    name: *const c_char,
    _shorty: *const c_char,
    _len: u32,
) -> *mut c_void {
    if handle.is_null() {
        set_last_error("getTrampoline: null handle");
        return std::ptr::null_mut();
    }
    let Some(name) = (unsafe { c_str(name) }) else {
        set_last_error("getTrampoline: null symbol name");
        return std::ptr::null_mut();
    };
    let Ok(name) = name.to_str() else {
        set_last_error("getTrampoline: symbol name is not valid UTF-8");
        return std::ptr::null_mut();
    };

    let id = handle as usize;
    let mut state = state();
    if let Some(&trampoline) = state.trampolines.get(&(id, name.to_owned())) {
        return trampoline as *mut c_void;
    }

    let Some(library) = state.libraries.get(&id) else {
        set_last_error(format!("getTrampoline: invalid library handle 0x{id:x}"));
        return std::ptr::null_mut();
    };
    let symbol = match library.symbol(name) {
        Ok(symbol) => symbol,
        Err(error) => {
            set_last_error(format!("getTrampoline: {error}"));
            return std::ptr::null_mut();
        }
    };
    let code = match library.code_for(&symbol) {
        Ok(code) => code.to_vec(),
        Err(error) => {
            set_last_error(format!("getTrampoline: {error}"));
            return std::ptr::null_mut();
        }
    };

    let backend = match backend() {
        Ok(backend) => backend,
        Err(error) => {
            set_last_error(format!("getTrampoline: {error}"));
            return std::ptr::null_mut();
        }
    };
    let block = match backend.translate(&TranslationRequest {
        code: &code,
        guest_address: symbol.address,
    }) {
        Ok(block) => block,
        Err(error) => {
            set_last_error(format!("getTrampoline: {error}"));
            return std::ptr::null_mut();
        }
    };
    let executable = match ExecutableCode::from_code(block.code()) {
        Ok(executable) => executable,
        Err(error) => {
            set_last_error(format!("getTrampoline: executable memory: {error}"));
            return std::ptr::null_mut();
        }
    };

    let trampoline = executable.as_ptr() as usize;
    state.executable.push(executable);
    state.trampolines.insert((id, name.to_owned()), trampoline);
    trampoline as *mut c_void
}

/// # Safety
///
/// `libpath` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oem_nb_is_supported(libpath: *const c_char) -> bool {
    let Some(libpath) = (unsafe { c_str(libpath) }) else {
        return false;
    };
    crate::elf::is_supported(Path::new(OsStr::from_bytes(libpath.to_bytes())))
}

/// Return runtime environment values requested by the Android runtime.
///
/// This PoC does not expose app environment values and returns `NULL`.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_get_app_env(
    _instruction_set: *const c_char,
) -> *const NativeBridgeRuntimeValues {
    // The PoC does not provide app environment values. AOSP explicitly
    // allows NULL here.
    std::ptr::null()
}

/// Report whether this bridge is compatible with the given NativeBridge version.
///
/// The PoC supports versions `1..=SUPPORTED_NATIVE_BRIDGE_VERSION`.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_is_compatible_with(bridge_version: u32) -> bool {
    (1..=SUPPORTED_NATIVE_BRIDGE_VERSION).contains(&bridge_version)
}

/// Return a bridge signal handler for `signal`, if any.
///
/// The PoC defers signal handling to the runtime and returns `None`.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_get_signal_handler(_signal: c_int) -> Option<NativeBridgeSignalHandlerFn> {
    // The runtime manages signal handling; the bridge asks for no handlers.
    None
}

/// Unload a library handle previously returned by `oem_nb_load_library`.
///
/// Returns `0` on success and `-1` on invalid input/state.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_unload_library(handle: *mut c_void) -> c_int {
    if handle.is_null() {
        set_last_error("unloadLibrary: null handle");
        return -1;
    }
    let id = handle as usize;
    let mut state = state();
    if state.libraries.remove(&id).is_none() {
        set_last_error(format!("unloadLibrary: invalid library handle 0x{id:x}"));
        return -1;
    }
    state.trampolines.retain(|(handle, _), _| *handle != id);
    0
}

/// Return the last error message for the current thread.
///
/// The returned pointer is NUL-terminated and remains valid until the next
/// error is recorded on the same thread.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_get_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

/// Report whether a library path is supported for namespace-aware loading.
///
/// Namespace-aware path loading is not supported by this PoC.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_is_path_supported(_library_path: *const c_char) -> bool {
    set_last_error("isPathSupported: namespace-aware path loading is not supported");
    false
}

/// Initialize an anonymous linker namespace.
///
/// Namespace support is not implemented by this PoC.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_init_anonymous_namespace(
    _name: *const c_char,
    _directory: *const c_char,
) -> bool {
    set_last_error("initAnonymousNamespace: namespace support is not implemented");
    false
}

/// Create a linker namespace.
///
/// Namespace support is not implemented by this PoC.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_create_namespace(
    _name: *const c_char,
    _ld_library_path: *const c_char,
    _default_library_path: *const c_char,
    _kind: u64,
    _permitted_when_isolated_path: *const c_char,
    _parent: *mut NativeBridgeNamespace,
) -> *mut NativeBridgeNamespace {
    set_last_error("createNamespace: namespace support is not implemented");
    std::ptr::null_mut()
}

/// Link two linker namespaces.
///
/// Namespace support is not implemented by this PoC.
#[unsafe(no_mangle)]
pub extern "C" fn oem_nb_link_namespaces(
    _from: *mut NativeBridgeNamespace,
    _to: *mut NativeBridgeNamespace,
    _shared_libs_sonames: *const c_char,
) -> bool {
    set_last_error("linkNamespaces: namespace support is not implemented");
    false
}

/// Load a library with an optional linker namespace.
///
/// When `namespace` is null, this behaves like `oem_nb_load_library`.
///
/// # Safety
///
/// `libpath` must be null or a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn oem_nb_load_library_ext(
    libpath: *const c_char,
    flag: c_int,
    namespace: *mut NativeBridgeNamespace,
) -> *mut c_void {
    if namespace.is_null() {
        // SAFETY: the caller guarantees `libpath` is a valid C string.
        return unsafe { oem_nb_load_library(libpath, flag) };
    }
    set_last_error("loadLibraryExt: namespace loading is not supported");
    std::ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::{SUPPORTED_NATIVE_BRIDGE_VERSION, native_bridge_itf};

    #[test]
    fn c_interface_advertises_the_supported_version() {
        // SAFETY: the interface object is initialized once by C and only
        // read here.
        let itf = unsafe { &*native_bridge_itf() };
        assert_eq!(itf.version, SUPPORTED_NATIVE_BRIDGE_VERSION);
        let compatible = itf.is_compatible_with.unwrap();
        // SAFETY: the C initializer points this field at the Rust callback
        // `oem_nb_is_compatible_with`, which takes a u32 and returns bool.
        unsafe {
            assert!(compatible(1));
            assert!(compatible(3));
            assert!(!compatible(4));
            assert!(!compatible(6));
            assert!(!compatible(0));
        }
    }

    #[test]
    fn get_error_is_thread_local_and_nul_terminated() {
        set_last_error("first error");
        // SAFETY: getError returns a pointer to a live thread-local CString.
        let error = unsafe { CStr::from_ptr(oem_nb_get_error()) };
        assert_eq!(error.to_str().unwrap(), "first error");

        std::thread::spawn(|| {
            set_last_error("other thread");
            // SAFETY: same contract as above, on this thread.
            let error = unsafe { CStr::from_ptr(oem_nb_get_error()) };
            assert_eq!(error.to_str().unwrap(), "other thread");
        })
        .join()
        .unwrap();

        // SAFETY: the main thread's buffer was not touched by the other
        // thread.
        let error = unsafe { CStr::from_ptr(oem_nb_get_error()) };
        assert_eq!(error.to_str().unwrap(), "first error");
    }

    #[test]
    fn initialize_is_idempotent_and_rejects_unknown_instruction_sets() {
        let arm64 = CString::new("arm64").unwrap();
        let arm = CString::new("arm").unwrap();
        // SAFETY: the pointers are null or valid NUL-terminated strings that
        // outlive each call.
        unsafe {
            assert!(oem_nb_initialize(
                std::ptr::null(),
                std::ptr::null(),
                arm64.as_ptr()
            ));
            assert!(oem_nb_initialize(
                std::ptr::null(),
                std::ptr::null(),
                arm64.as_ptr()
            ));
            assert!(!oem_nb_initialize(
                std::ptr::null(),
                std::ptr::null(),
                arm.as_ptr()
            ));
            assert!(!oem_nb_initialize(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null()
            ));
        }
    }

    #[test]
    fn rejects_invalid_handles() {
        assert_eq!(oem_nb_unload_library(std::ptr::null_mut()), -1);
        assert_eq!(oem_nb_unload_library(0xdead as *mut c_void), -1);
        // SAFETY: null pointers are explicitly rejected by the callback.
        assert!(
            unsafe {
                oem_nb_get_trampoline(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), 0)
            }
            .is_null()
        );
    }
}
