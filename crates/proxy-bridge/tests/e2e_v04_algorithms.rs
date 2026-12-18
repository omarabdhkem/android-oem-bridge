//! End-to-end tests for bounded ARM64 control flow, memory, and ABI bridging.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;

use proxy_bridge::{abi::native_bridge_itf, abi_bridge::with_guest_memory};
use translation_core::GuestMemory;

const FILE_LEN: usize = 0xa00;
const TEXT_OFF: usize = 0x200;
const DYNSYM_OFF: usize = 0x500;
const DYNSTR_OFF: usize = 0x400;
const SHSTRTAB_OFF: usize = 0x700;
const SECTION_HEADERS_OFF: usize = 0x800;
const ARRAY_ADDRESS: u64 = 0x1000;

const FIBONACCI: &[u32] = &[
    0xd280_0001, // movz x1, #0
    0xd280_0022, // movz x2, #1
    0xd280_0003, // movz x3, #0
    0xd280_0025, // movz x5, #1
    0xeb03_001f, // cmp x0, x3
    0x5400_00c0, // b.eq +0x18
    0x8b02_0024, // add x4, x1, x2
    0xaa02_03e1, // mov x1, x2
    0xaa04_03e2, // mov x2, x4
    0xcb05_0000, // sub x0, x0, x5
    0x17ff_fffa, // b -0x18
    0xaa01_03e0, // mov x0, x1
    0xd65f_03c0, // ret
];

const ARRAY_SUM: &[u32] = &[
    0xd280_0003, // movz x3, #0
    0xd280_0025, // movz x5, #1
    0xb400_00a1, // cbz x1, +0x14
    0xf840_8402, // ldr x2, [x0], #8
    0x8b02_0063, // add x3, x3, x2
    0xcb05_0021, // sub x1, x1, x5
    0xb5ff_ffa1, // cbnz x1, -0x0c
    0xaa03_03e0, // mov x0, x3
    0xd65f_03c0, // ret
];

const HASH_MIX: &[u32] = &[
    0xd293_c6e1, // movz x1, #0x9e37
    0xca01_0000, // eor x0, x0, x1
    0xd280_01a4, // movz x4, #13
    0x9ac4_2000, // lsl x0, x0, x4
    0xd28f_fd62, // movz x2, #0x7feb
    0xca02_0000, // eor x0, x0, x2
    0xd280_00e4, // movz x4, #7
    0x9ac4_2400, // lsr x0, x0, x4
    0xd280_1fe3, // movz x3, #0xff
    0x8a03_0000, // and x0, x0, x3
    0xd65f_03c0, // ret
];

const STACK_FRAME: &[u32] = &[
    0xa9bf_7bfd, // stp x29, x30, [sp, #-16]!
    0x9100_03fd, // add x29, sp, #0
    0xd280_0540, // movz x0, #42
    0xa8c1_7bfd, // ldp x29, x30, [sp], #16
    0xd65f_03c0, // ret
];

const NESTED_CALL: &[u32] = &[
    0xa9bf_7bfd, // stp x29, x30, [sp, #-16]!
    0x9400_0003, // bl +12
    0xa8c1_7bfd, // ldp x29, x30, [sp], #16
    0xd65f_03c0, // ret
    0xd280_0f60, // movz x0, #123
    0xd65f_03c0, // ret
];

const MEMORY_COPY: &[u32] = &[
    0xf940_0422, // ldr x2, [x1, #8]
    0xf900_0822, // str x2, [x1, #16]
    0xaa02_03e0, // mov x0, x2
    0xd65f_03c0, // ret
];

const SUM_SIX: &[u32] = &[
    0x8b01_0000, // add x0, x0, x1
    0x8b02_0000, // add x0, x0, x2
    0x8b03_0000, // add x0, x0, x3
    0x8b04_0000, // add x0, x0, x4
    0x8b05_0000, // add x0, x0, x5
    0xd65f_03c0, // ret
];

#[test]
fn native_bridge_executes_real_arm64_algorithm_fixtures() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("libv04_algorithms.so");
    let functions = [
        ("fibonacci", FIBONACCI),
        ("array_sum", ARRAY_SUM),
        ("hash_mix", HASH_MIX),
        ("stack_frame", STACK_FRAME),
        ("nested_call", NESTED_CALL),
        ("memory_copy", MEMORY_COPY),
        ("sum_six", SUM_SIX),
    ];
    std::fs::write(&path, synthetic_library(&functions)).unwrap();
    let path_c = CString::new(path.as_os_str().as_bytes()).unwrap();

    // SAFETY: the C interface object is initialized once and is read-only.
    let itf = unsafe { &*native_bridge_itf() };
    let instruction_set = CString::new("arm64").unwrap();
    // SAFETY: all pointers are valid C strings or explicitly accepted nulls.
    assert!(unsafe {
        itf.initialize.unwrap()(std::ptr::null(), std::ptr::null(), instruction_set.as_ptr())
    });
    // SAFETY: the path is a live NUL-terminated string for this call.
    let handle = unsafe { itf.load_library.unwrap()(path_c.as_ptr(), 0) };
    assert!(!handle.is_null());

    let trampoline = |symbol: &str| {
        let name = CString::new(symbol).unwrap();
        let shorty = CString::new("").unwrap();
        // SAFETY: the handle was returned by loadLibrary and both strings
        // remain alive for the duration of this call.
        let pointer =
            unsafe { itf.get_trampoline.unwrap()(handle, name.as_ptr(), shorty.as_ptr(), 0) };
        if pointer.is_null() {
            // SAFETY: getError returns a live, thread-local C string.
            let error = unsafe { CStr::from_ptr(itf.get_error.unwrap()()) }.to_string_lossy();
            panic!("getTrampoline failed for {symbol}: {error}");
        }
        pointer
    };

    // SAFETY: the fixture uses one u64 input and returns a u64 in X0/RAX.
    let fibonacci: extern "C" fn(u64) -> u64 =
        unsafe { std::mem::transmute(trampoline("fibonacci")) };
    for (n, expected) in [
        (0, 0),
        (1, 1),
        (2, 1),
        (5, 5),
        (10, 55),
        (20, 6765),
        (50, 12_586_269_025),
    ] {
        assert_eq!(fibonacci(n), reference_fibonacci(n));
        assert_eq!(fibonacci(n), expected);
    }

    // SAFETY: the fixture takes a guest virtual address and element count.
    let array_sum: extern "C" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(trampoline("array_sum")) };
    for values in [&[][..], &[42][..], &[1, 2, 3, 4][..], &[u64::MAX, 1, 0][..]] {
        let mut bytes = Vec::new();
        for value in values {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        let mut memory = GuestMemory::new().unwrap();
        if !bytes.is_empty() {
            memory.map_region(ARRAY_ADDRESS, bytes).unwrap();
        }
        let (actual, _) =
            with_guest_memory(memory, || array_sum(ARRAY_ADDRESS, values.len() as u64)).unwrap();
        assert_eq!(actual, reference_array_sum(values));
    }

    // SAFETY: the fixture takes and returns one integer argument.
    let hash_mix: extern "C" fn(u64) -> u64 =
        unsafe { std::mem::transmute(trampoline("hash_mix")) };
    for input in [0, 1, 42, 0xdead_beef, u64::MAX] {
        assert_eq!(hash_mix(input), reference_hash_mix(input));
    }

    // SAFETY: both fixtures take no arguments and return one u64.
    let stack_frame: extern "C" fn() -> u64 =
        unsafe { std::mem::transmute(trampoline("stack_frame")) };
    let nested_call: extern "C" fn() -> u64 =
        unsafe { std::mem::transmute(trampoline("nested_call")) };
    assert_eq!(stack_frame(), 42);
    assert_eq!(nested_call(), 123);

    // SAFETY: the fixture takes a guest address and returns the loaded value.
    let memory_copy: extern "C" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(trampoline("memory_copy")) };
    let mut memory = GuestMemory::new().unwrap();
    memory.map_zeroed(ARRAY_ADDRESS, 24).unwrap();
    memory.write_u64(ARRAY_ADDRESS + 8, 0xfeed_beef).unwrap();
    let (actual, memory) = with_guest_memory(memory, || memory_copy(0, ARRAY_ADDRESS)).unwrap();
    assert_eq!(actual, 0xfeed_beef);
    assert_eq!(memory.read_u64(ARRAY_ADDRESS + 16), Ok(0xfeed_beef));

    // SAFETY: the fixture accepts exactly six u64 arguments and returns a u64.
    let sum_six: extern "C" fn(u64, u64, u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(trampoline("sum_six")) };
    assert_eq!(sum_six(1, 2, 3, 4, 5, 6), 21);

    // SAFETY: the handle is owned by NativeBridge and is unloaded once.
    assert_eq!(unsafe { itf.unload_library.unwrap()(handle) }, 0);
}

fn reference_fibonacci(n: u64) -> u64 {
    let (mut current, mut next) = (0u64, 1u64);
    for _ in 0..n {
        (current, next) = (next, current.wrapping_add(next));
    }
    current
}

fn reference_array_sum(values: &[u64]) -> u64 {
    values.iter().fold(0, |sum, value| sum.wrapping_add(*value))
}

fn reference_hash_mix(value: u64) -> u64 {
    let mut value = value ^ 0x9e37;
    value = value.wrapping_shl(13);
    value ^= 0x7feb;
    value = value.wrapping_shr(7);
    value & 0xff
}

fn synthetic_library(functions: &[(&str, &[u32])]) -> Vec<u8> {
    let mut image = vec![0u8; FILE_LEN];
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2;
    image[5] = 1;
    image[6] = 1;
    put_u16(&mut image, 16, 3); // ET_DYN
    put_u16(&mut image, 18, 183); // EM_AARCH64
    put_u32(&mut image, 20, 1);
    put_u64(&mut image, 32, 64);
    put_u64(&mut image, 40, SECTION_HEADERS_OFF as u64);
    put_u16(&mut image, 52, 64);
    put_u16(&mut image, 54, 56);
    put_u16(&mut image, 56, 1);
    put_u16(&mut image, 58, 64);
    put_u16(&mut image, 60, 5);
    put_u16(&mut image, 62, 4);

    let program = 64;
    put_u32(&mut image, program, 1); // PT_LOAD
    put_u32(&mut image, program + 4, 5);
    put_u64(&mut image, program + 8, 0);
    put_u64(&mut image, program + 16, 0);
    put_u64(&mut image, program + 32, FILE_LEN as u64);
    put_u64(&mut image, program + 40, FILE_LEN as u64);
    put_u64(&mut image, program + 48, 0x1000);

    let mut strings = vec![0];
    let mut symbol_data = Vec::with_capacity((functions.len() + 1) * 24);
    symbol_data.resize(24, 0);
    let mut code = Vec::new();
    for (name, words) in functions {
        let name_offset = strings.len() as u32;
        strings.extend_from_slice(name.as_bytes());
        strings.push(0);
        let value = TEXT_OFF + code.len();
        for word in *words {
            code.extend_from_slice(&word.to_le_bytes());
        }
        let mut symbol = [0u8; 24];
        symbol[..4].copy_from_slice(&name_offset.to_le_bytes());
        symbol[4] = 0x12; // STB_GLOBAL | STT_FUNC
        symbol[6..8].copy_from_slice(&1u16.to_le_bytes());
        symbol[8..16].copy_from_slice(&(value as u64).to_le_bytes());
        symbol[16..24].copy_from_slice(&((words.len() * 4) as u64).to_le_bytes());
        symbol_data.extend_from_slice(&symbol);
    }
    image[TEXT_OFF..TEXT_OFF + code.len()].copy_from_slice(&code);
    image[DYNSTR_OFF..DYNSTR_OFF + strings.len()].copy_from_slice(&strings);
    image[DYNSYM_OFF..DYNSYM_OFF + symbol_data.len()].copy_from_slice(&symbol_data);

    let section_names = b"\0.text\0.dynsym\0.dynstr\0.shstrtab\0";
    image[SHSTRTAB_OFF..SHSTRTAB_OFF + section_names.len()].copy_from_slice(section_names);
    write_section(
        &mut image,
        Section {
            index: 1,
            name: 1,
            kind: 1,
            offset: TEXT_OFF as u64,
            size: code.len() as u64,
            link: 0,
            info: 0,
            alignment: 4,
            entry_size: 0,
        },
    );
    write_section(
        &mut image,
        Section {
            index: 2,
            name: 7,
            kind: 11,
            offset: DYNSYM_OFF as u64,
            size: symbol_data.len() as u64,
            link: 3,
            info: 1,
            alignment: 8,
            entry_size: 24,
        },
    );
    write_section(
        &mut image,
        Section {
            index: 3,
            name: 15,
            kind: 3,
            offset: DYNSTR_OFF as u64,
            size: strings.len() as u64,
            link: 0,
            info: 0,
            alignment: 1,
            entry_size: 0,
        },
    );
    write_section(
        &mut image,
        Section {
            index: 4,
            name: 23,
            kind: 3,
            offset: SHSTRTAB_OFF as u64,
            size: section_names.len() as u64,
            link: 0,
            info: 0,
            alignment: 1,
            entry_size: 0,
        },
    );
    image
}

struct Section {
    index: usize,
    name: u32,
    kind: u32,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
    alignment: u64,
    entry_size: u64,
}

fn write_section(image: &mut [u8], section: Section) {
    let Section {
        index,
        name,
        kind,
        offset,
        size,
        link,
        info,
        alignment,
        entry_size,
    } = section;
    let base = SECTION_HEADERS_OFF + index * 64;
    put_u32(image, base, name);
    put_u32(image, base + 4, kind);
    put_u64(image, base + 16, offset);
    put_u64(image, base + 24, offset);
    put_u64(image, base + 32, size);
    put_u32(image, base + 40, link);
    put_u32(image, base + 44, info);
    put_u64(image, base + 48, alignment);
    put_u64(image, base + 56, entry_size);
}

fn put_u16(image: &mut [u8], offset: usize, value: u16) {
    image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(image: &mut [u8], offset: usize, value: u64) {
    image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
