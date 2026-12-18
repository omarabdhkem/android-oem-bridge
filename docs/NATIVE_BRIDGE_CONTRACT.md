# NativeBridgeItf ABI contract

Status: **v0.4.0-alpha proof of concept.** This document specifies the
interface implemented by `crates/proxy-bridge` against the Android
`NativeBridge` contract, the translation-backend contract in
`crates/translation-core`, and the exact boundaries of what is and is not
supported.

The PoC is a correctness-first foundation, not a production security
boundary. It proves that an ARM64 shared object can be loaded through the
official `NativeBridgeItf` entry points, that supported functions can be
executed by the x86_64 reference path, and that the resulting trampoline
returns the expected result.

## 1. ABI versions

AOSP defines `NativeBridgeCallbacks` additively: each interface version
appends fields, and the `version` field tells the runtime which fields are
safe to read. The authoritative definitions are in the ART header
`libnativebridge/include/nativebridge/native_bridge.h`.

| Version | Android | Added | This bridge |
| --- | --- | --- | --- |
| 1 | L | `initialize`, `loadLibrary`, `getTrampoline`, `isSupported`, `getAppEnv` | Implemented (core) |
| 2 | L MR1 | `isCompatibleWith`, `getSignalHandler` | Implemented |
| 3 | N | `unloadLibrary`, `getError`, `isPathSupported`, `unused_initAnonymousNamespace`, `createNamespace`, `linkNamespaces`, `loadLibraryExt` | Implemented as documented stubs where namespaces are involved |
| 4 | O | `getVendorNamespace` | Field present, `NULL`, not advertised |
| 5 | Q | `getExportedNamespace` | Field present, `NULL`, not advertised |
| 6 | R | `preZygoteFork` | Field present, `NULL`, not advertised |
| 7 | S | `getTrampolineWithJNICallType`, `getTrampolineForFunctionPointer` | Not part of this struct declaration, not advertised |
| 8 | T | `isNativeBridgeFunctionPointer` | Not part of this struct declaration, not advertised |

**The advertised contract is version 3.** `NativeBridgeItf.version == 3`
and `isCompatibleWith(v)` returns `true` only for `1 <= v <= 3`.
`isCompatibleWith(6)` is `false`, so a version 6 runtime never calls the
version 4-6 fields.

The C declaration nevertheless tracks the **version 6 struct layout**
field-for-field, so the object can be embedded in a modern runtime without
layout drift. This is what "version 3 / version 6 compatible" means here: a
version 6 layout with a version 3 contract. A runtime that reads the
`version` field (as AOSP does) only touches the version 1-3 prefix.

## 2. Exact struct layout

Defined in `crates/proxy-bridge/src/itf/native_bridge_abi.h`, mirrored in
Rust in `crates/proxy-bridge/src/abi.rs`, and pinned with `_Static_assert`
for 64-bit targets.

### `NativeBridgeCallbacks` (144 bytes on 64-bit)

| Offset | Field | C type | State |
| --- | --- | --- | --- |
| 0 | `version` | `uint32_t` | `3` |
| 8 | `initialize` | `bool (*)(const NativeBridgeRuntimeCallbacks*, const char*, const char*)` | implemented |
| 16 | `loadLibrary` | `void* (*)(const char*, int)` | implemented |
| 24 | `getTrampoline` | `void* (*)(void*, const char*, const char*, uint32_t)` | implemented |
| 32 | `isSupported` | `bool (*)(const char*)` | implemented |
| 40 | `getAppEnv` | `const NativeBridgeRuntimeValues* (*)(const char*)` | returns `NULL` |
| 48 | `isCompatibleWith` | `bool (*)(uint32_t)` | implemented |
| 56 | `getSignalHandler` | `NativeBridgeSignalHandlerFn (*)(int)` | returns `NULL` |
| 64 | `unloadLibrary` | `int (*)(void*)` | implemented |
| 72 | `getError` | `const char* (*)(void)` | implemented |
| 80 | `isPathSupported` | `bool (*)(const char*)` | stub: `false` + error |
| 88 | `unused_initAnonymousNamespace` | `bool (*)(const char*, const char*)` | stub: `false` + error |
| 96 | `createNamespace` | namespace creator | stub: `NULL` + error |
| 104 | `linkNamespaces` | namespace linker | stub: `false` + error |
| 112 | `loadLibraryExt` | `void* (*)(const char*, int, namespace*)` | forwards only when the namespace is `NULL` |
| 120 | `getVendorNamespace` | namespace getter | `NULL` |
| 128 | `getExportedNamespace` | namespace getter | `NULL` |
| 136 | `preZygoteFork` | `void (*)(void)` | `NULL` |

### `NativeBridgeRuntimeCallbacks` (24 bytes on 64-bit)

Three function pointers (`getMethodShorty`, `getNativeMethodCount`,
`getNativeMethods`). The bridge accepts the pointer for ABI compatibility
but does not retain or call it. JNI types are opaque `void*` in this PoC
because the bridge does not interact with the JVM.

## 3. Lifecycle and callback semantics

All callbacks are implemented in `crates/proxy-bridge/src/native_bridge.rs`;
the C object only holds the interface table.

- **`initialize(runtime_callbacks, private_dir, instruction_set)`**
  - Accepts `"arm64"`, `"arm64-v8a"`, or `"aarch64"`. Any other value, a
    non-UTF-8 value, or a `NULL` instruction set fails with `false` and sets
    `getError`.
  - Idempotent: repeated calls return `true`. Concurrent calls are safe.
  - Selects a hybrid backend once. The built-in reference subset is tried
    first; unsupported instructions are delegated to a discovered external
    adapter. An explicitly configured external backend
    (`OEM_TRANSLATION_BACKEND`) must load successfully, otherwise
    initialization fails.
  - `runtime_callbacks` and `private_dir` may be `NULL` and are ignored.
- **`loadLibrary(libpath, flag)`** parses the guest ELF and returns an opaque
  handle, or `NULL` with `getError` set. `flag` (RTLD options) is ignored:
  the guest image is loaded by this bridge, not by the host dynamic linker.
- **`getTrampoline(handle, name, shorty, len)`** resolves `name` in the
  loaded image, compiles a direct x86_64 block for the original linear subset
  or an x86_64 ABI entry stub for an interpreted execution plan, seals the
  result in W^X memory, and returns its entry address. Results are cached per `(handle, name)`;
  repeated calls return the same pointer. `shorty`/`len` are accepted for ABI
  compatibility and ignored by the reference backend. Failure returns
  `NULL` and sets `getError`.
- **`isSupported(libpath)`** returns `true` only when the file's ELF header
  is little-endian ELF64, `ET_DYN`, `EM_AARCH64`. It reads the header only.
- **`isCompatibleWith(version)`** returns `true` for `1..=3`, `false`
  otherwise (including `0` and `4..=8`).
- **`getError()`** returns the most recent error on the calling thread.
- **`getAppEnv(instruction_set)`** returns `NULL` (explicitly allowed by
  AOSP).
- **`getSignalHandler(signal)`** returns `NULL` (explicitly allowed by
  AOSP); the runtime keeps ownership of signal handling.
- **`unloadLibrary(handle)`** returns `0` on success, `-1` for `NULL` or
  unknown handles. It drops the guest image and the trampoline cache entries
  for that handle. Translated code is *not* freed (see ownership below).
- **Namespace callbacks** (`isPathSupported`, `createNamespace`,
  `linkNamespaces`, `loadLibraryExt` with a non-`NULL` namespace) are
  documented stubs: they return `false`/`NULL` and set a descriptive
  `getError`. Namespace isolation is not implemented, so the bridge refuses
  to silently ignore a namespace.

## 4. Thread-safety guarantees

- `initialize` is safe to call concurrently and any number of times. Backend
  selection is published through a `OnceLock`; a lost race is harmless
  because every racer selects a usable backend.
- `loadLibrary`, `getTrampoline`, `unloadLibrary`, and the namespace stubs
  are safe to call concurrently. They serialize on one global mutex; there
  is no lock ordering to deadlock on (the backend is initialized outside any
  nested lock).
- `getError` is thread-local: each thread has its own buffer, so no
  synchronization is required and one thread cannot invalidate another
  thread's error string.
- Calling a returned trampoline concurrently is safe: it is immutable,
  read/execute memory generated for that symbol. The caller is responsible
  for matching the C signature (see ownership).
- `isSupported`, `isCompatibleWith`, `getAppEnv`, and `getSignalHandler`
  are pure reads and safe to call concurrently.

## 5. Memory ownership

- **Handles** returned by `loadLibrary` are opaque, non-pointer integer
  tokens owned by the bridge (they start at 1). They remain valid until
  `unloadLibrary` or process exit. Callers must not dereference them.
- **Guest images** are owned by the bridge registry. They are ordinary
  read/write host memory and are never executable.
- **Trampolines** are owned by the bridge. They are sealed read/execute
  mappings. The bridge intentionally retains the executable mapping for the
  process lifetime, even after `unloadLibrary`, so a stale host pointer can
  never point at unmapped memory (it may point at stale-but-valid code
  instead). A caller must still stop using a trampoline after unloading its
  handle.
- **`getError` strings** are owned by the calling thread and remain valid
  until the next bridge error on that thread. They must not be freed by the
  caller and must not be used after another error is recorded.
- **`runtime_callbacks`** is borrowed for the duration of `initialize`; the
  bridge does not retain it.
- The bridge never takes ownership of caller-provided path or symbol
  strings; they only need to be valid for the duration of the call.

## 6. Guest ELF support

`crates/proxy-bridge/src/elf.rs` implements a deliberately small loader:

Supported:
- little-endian ELF64, `ET_DYN` (`e_type == 3`), `EM_AARCH64`
  (`e_machine == 183`);
- one or more `PT_LOAD` segments (congruent `p_offset`/`p_vaddr` modulo
  `p_align`, `p_filesz <= p_memsz`); segment permission flags are ignored
  because the guest image is only ever read as data;
- a dynamic symbol table located through `PT_DYNAMIC`
  (`DT_SYMTAB`, `DT_STRTAB`, `DT_STRSZ`, `DT_SYMENT`, which must be 24 when
  present) or, as a fallback, through section headers (`.dynsym`/`.dynstr`);
- symbol count from `DT_HASH` (`nchain`) or from the `.dynsym` section size;
- exported function symbols with a non-zero `st_size`.

Not supported (explicit errors):
- ARM32, big-endian, `ET_EXEC`, non-AArch64 machines, `ELFCLASS32`;
- relocations, `DT_NEEDED` dependency resolution, constructors/destructors,
  TLS, init/fini arrays, `RTLD_*` semantics, `DT_GNU_HASH`-only images
  without section headers;
- images larger than 256 MiB;
- symbols with `st_size == 0` (the function length would be unknown).

The guest image is data: the loader never executes or marks it executable.
Only translated x86_64 code is executable.

## 7. Translation backend contract

`crates/translation-core/src/backend.rs` defines:

```rust
pub trait TranslationBackend: Send + Sync {
    fn name(&self) -> &str;
    fn translate(&self, request: &TranslationRequest<'_>)
        -> Result<TranslatedBlock, TranslationError>;
}

pub struct TranslationRequest<'a> {
    pub code: &'a [u8],
    pub guest_address: u64,
}
```

Backends must be thread-safe. Errors are explicit:
`UnsupportedInstruction { word, offset }`, `UnsupportedRegister
{ register, offset }`, `TruncatedInstruction`, `MissingReturn`, `EmptyInput`,
`InvalidBranchTarget`, `StepBudgetExceeded`, `MemoryOutOfBounds`,
`InvalidMemoryRegion`, `OverlappingMemoryRegion`, `BackendUnavailable`,
`BackendRejected`, and `BackendFailure`.

### Built-in reference backend

`ReferenceBackend` (`"reference-arm64-subset"`) preserves the direct x86_64
path for the original straight-line subset and interprets the expanded
instruction forms with a one-million-step ceiling. The supported register
set is `X0..X7`, `X29`, `X30`, and SP for the explicitly described stack forms.

| Instruction family | Supported forms |
| --- | --- |
| Arithmetic | `ADD`/`SUB` shifted-register with `LSL`/`LSR`/`ASR`, immediate `ADD`/`SUB` (including SP adjustment), and `CMP` register/immediate |
| Control flow | `B`, `B.cond` (`EQ`, `NE`, `CS`, `CC`, `LT`, `LE`, `GT`, `GE`), `CBZ`, `CBNZ`, `BL`, and `RET X30`; branch targets must remain inside the function |
| Bitwise and shifts | `AND`, `ORR`, `EOR`, immediate `LSL`/`LSR`/`ASR`, and variable `LSL`/`LSR` |
| Memory and stack | 64-bit immediate-offset `LDR`/`STR`, unscaled offset/pre/post-index `LDR`/`STR`, and 64-bit `STP`/`LDP` offset/pre/post-index |
| Move and return | `MOV` register alias, `MOVZ #imm16` (`LSL #0`), and `RET X30` |

`CMP` updates NZCV. Guest X0-X5 are marshalled from System V `RDI, RSI,
RDX, RCX, R8, R9`; X6-X30 start at zero and the guest stack pointer refers
to a private virtual stack. Results in X0 return through RAX. The executor
uses bounds-checked Rust byte regions for guest loads/stores and never treats
a guest address as a host pointer. The Rust-only `with_guest_memory` helper
seeds mapped regions for tests; the NativeBridge ABI does not yet expose a
general guest-memory mapping callback.

The original direct x86_64 emitter remains limited to straight-line integer
functions over X0-X5 so every incoming guest register has a corresponding
System V argument register. X6/X7 are zero-initialized in interpreter mode.
Unsupported instructions are delegated by
`HybridBackend` to the optional external adapter. There are no unverified
performance claims: the reference path is a correctness oracle, not an
optimizing translator.

### External backend delegation

`HybridBackend` probes `DynamicBackend` during initialization. It uses the
reference executor for supported forms and delegates a reference-decoder
rejection to the dynamic adapter when present:

- explicit selection: `OEM_TRANSLATION_BACKEND=/path/to/library.so`
  (a configured library that fails to load fails initialization);
- discovery order: `libberberis_arm64.so`, `libdigitalis_arm64.so`,
  `libdigitalis.so`;
- required adapter symbol: `oem_translate_function_v1`.

Adapter ABI v1 (x86_64 SysV, `extern "C"`):

```c
int32_t oem_translate_function_v1(const uint8_t* arm64_code,
                                  size_t arm64_len,
                                  uint64_t guest_address,
                                  uint8_t* out,
                                  size_t out_capacity,
                                  size_t* out_len);
```

Return `0` on success (writes code and length), `1` when the input is outside
the backend's subset, any other value for an internal failure. The output
buffer is 1 MiB. A missing library or symbol yields `TranslationError::BackendUnavailable`.
With no explicitly configured path, the bridge runs the reference backend
standalone. When an adapter is available but rejects an instruction, the
reference rejection is returned to the caller.

The real Berberis/Digitalis projects do not export this adapter ABI; this
workspace does not build, link, or integrate them. The adapter is the
documented seam a future integration would implement.

## 8. W^X executable memory

`crates/translation-core/src/exec_mem.rs` provides type-enforced W^X:

1. `WritableCode::new(len)` maps anonymous `PROT_READ | PROT_WRITE`.
2. Generated code is written through `as_mut_slice()`.
3. `make_executable()` calls `mprotect(PROT_READ | PROT_EXEC)` and returns
   `ExecutableCode`, which has no mutable API.

There is no state in which the mapping is writable and executable. Unit
tests read `/proc/self/maps` to verify `rw-p` -> `r-xp` and that dropping the
mapping unmaps it, and execute a hand-assembled `mov eax, 42; ret` to prove
the sealed code runs. `ExecutableCode` is `Send + Sync` because the sealed
mapping is immutable.

## 9. Verification

The end-to-end test `crates/proxy-bridge/tests/e2e_native_bridge.rs`:

1. builds a synthetic ARM64 `ET_DYN` shared object in memory (ELF64,
   `EM_AARCH64`, `PT_LOAD`, `PT_DYNAMIC`, `.dynsym`, `.dynstr`, `.hash`,
   with `add(x0,x1)` and an unsupported `mul(x0,x1)`);
2. calls the exported `NativeBridgeItf.initialize("arm64")`;
3. checks `isCompatibleWith(3)` and `!isCompatibleWith(6)`;
4. calls `NativeBridgeItf.loadLibrary(path)` and `getTrampoline(handle,
   "add", ...)`;
5. calls the returned x86_64 trampoline as `extern "C" fn(u64, u64) -> u64`
   and asserts exact results (`20 + 22 == 42`, wrapping edge cases);
6. asserts trampoline caching, clean `UnsupportedInstruction` failure for
   `mul`, failure for a missing symbol, and `unloadLibrary` semantics.

`crates/proxy-bridge/tests/e2e_v04_algorithms.rs` constructs ELF64
`ET_DYN`/`EM_AARCH64` fixtures containing actual A64 instruction words,
loads them through `NativeBridgeItf`, and checks iterative Fibonacci, array
sum, bitwise mixing, stack saves/restores, nested `BL`/`RET`, immediate
`LDR`/`STR`, and six-argument calls against Rust results. The array fixture
uses the Rust-only memory-scope helper to map guest virtual data.

## 10. Explicit non-goals

- A production sandbox or a complete security boundary between guest and host.
- Non-Unix hosts: the bridge uses Unix path and `mmap`/`mprotect`
  primitives (Android and Linux are the targets).
- Full ARM64 (A64) support, register-offset memory forms, NEON/SVE, system
  instructions, exceptions, and general register allocation.
- A NativeBridge callback for mapping arbitrary guest memory. Current memory
  integration tests seed virtual regions through the Rust test helper only.
- Relocations, dependencies, TLS, constructors, JNI, or namespace isolation.
- ART integration, APK/ART runtime behavior, or signal handling.
- Performance claims. Only correctness is measured.

## References

- AOSP ART, `libnativebridge/include/nativebridge/native_bridge.h`
  (interface versions 1-8).
- `crates/proxy-bridge/src/itf/native_bridge_abi.h` - the checked layout.
- `crates/proxy-bridge/src/native_bridge.rs` - callback behavior.
- `crates/proxy-bridge/src/elf.rs` - guest loader boundaries.
- `crates/translation-core/src/backend.rs` - backend trait and adapter ABI.
- `crates/translation-core/src/arm64.rs` - supported instruction subset.
