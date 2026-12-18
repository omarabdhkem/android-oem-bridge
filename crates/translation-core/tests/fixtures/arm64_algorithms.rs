//! AArch64 algorithm fixtures for the v0.4 control-flow and memory work.
//!
//! Every [`AlgorithmFixture::code`] stream is a sequence of 32-bit
//! little-endian A64 instruction words (use [`instruction_bytes`] to get the
//! raw machine code). The streams are hand-assembled from encodings verified
//! with `llvm-mc -triple=aarch64`, and each one implements exactly the
//! documented Rust reference function next to it:
//!
//! | Fixture | Reference | Exercised instructions |
//! | --- | --- | --- |
//! | [`FIBONACCI`] | [`fibonacci`] | `MOVZ`, `CMP`, `B.cond`, `ADD`, `SUB`, `MOV`, `B`, `RET` |
//! | [`ARRAY_SUM`] | [`array_sum`] | `MOVZ`, `CBZ`, `LDR` (post-index), `ADD`, `SUB`, `CBNZ`, `MOV`, `RET` |
//! | [`HASH_MIX`] | [`hash_mix`] | `MOVZ`, `EOR`, `LSL`, `LSR`, `AND`, `RET` |
//!
//! Register convention (System V-like): arguments arrive in `X0`, `X1`, and
//! the result is returned in `X0`.
//!
//! The v0.4 engine can translate a stream, execute the trampoline, and compare
//! its result against the reference function for the same inputs. Until that
//! engine is merged, `tests/arm64_algorithms.rs` validates the streams with a
//! small interpreter and the known-value case tables below.

#![allow(dead_code)]

/// One algorithm fixture: a machine-code stream plus the instructions it is
/// meant to exercise.
pub struct AlgorithmFixture {
    /// Stable name used by tests and benchmarks.
    pub name: &'static str,
    /// A64 instruction words, executed from index 0.
    pub code: &'static [u32],
    /// Mnemonics the stream is designed to cover.
    pub exercised: &'static [&'static str],
}

/// Iterative Fibonacci: `u64 fibonacci(u64 n)`, argument in `X0`, result in
/// `X0`. Iterates while `n != 0`, so it exercises `CMP` + `B.cond` plus the
/// loop-carried `ADD`/`SUB`.
pub const FIBONACCI: AlgorithmFixture = AlgorithmFixture {
    name: "fibonacci",
    code: FIBONACCI_CODE,
    exercised: &["CMP", "B.cond", "ADD", "SUB"],
};

pub const FIBONACCI_CODE: &[u32] = &[
    0xd2800001, // movz x1, #0       ; a = 0
    0xd2800022, // movz x2, #1       ; b = 1
    0xd2800003, // movz x3, #0       ; zero
    0xd2800025, // movz x5, #1       ; one
    0xeb03001f, // cmp  x0, x3       ; loop: n == 0 ?
    0x540000c0, // b.eq +0x18        ;       -> done
    0x8b020024, // add  x4, x1, x2   ; next = a + b
    0xaa0203e1, // mov  x1, x2       ; a = b
    0xaa0403e2, // mov  x2, x4       ; b = next
    0xcb050000, // sub  x0, x0, x5   ; n -= 1
    0x17fffffa, // b    -0x18        ;       -> loop
    0xaa0103e0, // mov  x0, x1       ; done: return a
    0xd65f03c0, // ret
];

/// Exact Rust semantics of [`FIBONACCI_CODE`] (wrapping, like the machine
/// `ADD`).
pub fn fibonacci(n: u64) -> u64 {
    let mut a = 0u64;
    let mut b = 1u64;
    for _ in 0..n {
        let next = a.wrapping_add(b);
        a = b;
        b = next;
    }
    a
}

/// Array summation: `u64 array_sum(const u64* values, u64 len)`, pointer in
/// `X0`, length in `X1`, result in `X0`. Walks the array with post-index
/// `LDR` and stops on `CBZ`/`CBNZ`.
pub const ARRAY_SUM: AlgorithmFixture = AlgorithmFixture {
    name: "array-sum",
    code: ARRAY_SUM_CODE,
    exercised: &["LDR", "ADD", "CBZ", "CBNZ"],
};

pub const ARRAY_SUM_CODE: &[u32] = &[
    0xd2800003, // movz x3, #0       ; sum = 0
    0xd2800025, // movz x5, #1       ; one = 1
    0xb40000a1, // cbz  x1, +0x14    ; if len == 0 -> done
    0xf8408402, // ldr  x2, [x0], #8 ; loop: value = *ptr++
    0x8b020063, // add  x3, x3, x2   ; sum += value
    0xcb050021, // sub  x1, x1, x5   ; len -= 1
    0xb5ffffa1, // cbnz x1, -0x0c    ;       while len != 0
    0xaa0303e0, // mov  x0, x3       ; done: return sum
    0xd65f03c0, // ret
];

/// Exact Rust semantics of [`ARRAY_SUM_CODE`] (wrapping, like the machine
/// `ADD`).
pub fn array_sum(values: &[u64]) -> u64 {
    values
        .iter()
        .fold(0u64, |sum, &value| sum.wrapping_add(value))
}

/// Bitwise hash mixer: `u64 hash_mix(u64 value)`, argument and result in
/// `X0`. XOR-shift style mixing with `EOR`, variable `LSL`/`LSR`, and `AND`.
pub const HASH_MIX: AlgorithmFixture = AlgorithmFixture {
    name: "hash-mix",
    code: HASH_MIX_CODE,
    exercised: &["EOR", "LSL", "LSR", "AND"],
};

pub const HASH_MIX_CODE: &[u32] = &[
    0xd293c6e1, // movz x1, #0x9e37
    0xca010000, // eor  x0, x0, x1
    0xd28001a4, // movz x4, #13
    0x9ac42000, // lsl  x0, x0, x4
    0xd28ffd62, // movz x2, #0x7feb
    0xca020000, // eor  x0, x0, x2
    0xd28000e4, // movz x4, #7
    0x9ac42400, // lsr  x0, x0, x4
    0xd2801fe3, // movz x3, #0xff
    0x8a030000, // and  x0, x0, x3
    0xd65f03c0, // ret
];

/// Exact Rust semantics of [`HASH_MIX_CODE`]: AArch64 `LSL`/`LSR` discard the
/// shifted-out bits, matching `wrapping_shl`/`wrapping_shr`.
pub fn hash_mix(value: u64) -> u64 {
    let mut value = value ^ 0x9e37;
    value = value.wrapping_shl(13);
    value ^= 0x7feb;
    value = value.wrapping_shr(7);
    value & 0x00ff
}

/// All fixtures, for tests and benchmarks that iterate over the set.
pub const ALGORITHMS: &[AlgorithmFixture] = &[FIBONACCI, ARRAY_SUM, HASH_MIX];

/// Raw little-endian machine code for an instruction stream.
pub fn instruction_bytes(code: &[u32]) -> Vec<u8> {
    code.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Independently known Fibonacci values, used to check the reference
/// implementation before it is used as a differential oracle.
pub const FIBONACCI_CASES: &[(u64, u64)] = &[
    (0, 0),
    (1, 1),
    (2, 1),
    (3, 2),
    (4, 3),
    (5, 5),
    (10, 55),
    (20, 6765),
    (50, 12_586_269_025),
];

/// Array inputs for [`array_sum`], including the empty, single-element, and
/// wrapping-overflow cases.
pub const ARRAY_SUM_CASES: &[&[u64]] = &[
    &[],
    &[42],
    &[1, 2, 3, 4],
    &[u64::MAX, 1, 0],
    &[u64::MAX, u64::MAX],
];

/// Scalar inputs for [`hash_mix`].
pub const HASH_MIX_CASES: &[u64] = &[0, 1, 42, 0xdead_beef, u64::MAX];
