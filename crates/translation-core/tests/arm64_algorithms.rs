//! Differential validation of the AArch64 algorithm fixtures.
//!
//! The v0.4 control-flow/memory engine is not merged yet, so this test runs
//! the fixture machine code through a small A64 interpreter that covers
//! exactly the instruction forms the fixtures use, then compares the result
//! with the Rust reference implementations in
//! `tests/fixtures/arm64_algorithms.rs`. Once the engine lands, the same
//! fixtures can be translated and executed for real; this interpreter stays
//! as an independent oracle.

#[path = "fixtures/arm64_algorithms.rs"]
mod arm64_algorithms;

use std::collections::HashSet;

use arm64_algorithms as fixtures;

/// Guest address where array fixtures are placed in the interpreter memory.
const ARRAY_BASE: u64 = 0x1000;
/// Flat interpreter memory: code is fetched from `code`, data lives here.
const MEMORY_LEN: usize = 0x4000;
/// Guards against a malformed loop fixture.
const MAX_STEPS: usize = 1_000_000;

#[derive(Clone, Copy, Default)]
struct Flags {
    negative: bool,
    zero: bool,
    carry: bool,
    overflow: bool,
}

struct Machine {
    registers: [u64; 31],
    pc: u64,
    flags: Flags,
    memory: Vec<u8>,
}

impl Machine {
    fn new() -> Self {
        Self {
            registers: [0; 31],
            pc: 0,
            flags: Flags::default(),
            memory: vec![0; MEMORY_LEN],
        }
    }

    /// Read a general-purpose register; `X31` is `XZR` and reads as zero.
    fn register(&self, index: u32) -> u64 {
        if index == 31 {
            0
        } else {
            self.registers[index as usize]
        }
    }

    /// Write a general-purpose register; writes to `X31` are discarded.
    fn set_register(&mut self, index: u32, value: u64) {
        if index != 31 {
            self.registers[index as usize] = value;
        }
    }

    fn store(&mut self, address: u64, value: u64) {
        let start = address as usize;
        self.memory[start..start + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn load(&self, address: u64) -> Result<u64, String> {
        let start = usize::try_from(address)
            .map_err(|_| format!("address 0x{address:x} does not fit in usize"))?;
        let bytes = self
            .memory
            .get(start..start + 8)
            .ok_or_else(|| format!("load at 0x{address:x} is outside interpreter memory"))?;
        Ok(u64::from_le_bytes(bytes.try_into().expect("eight bytes")))
    }

    fn condition_holds(&self, condition: u32) -> bool {
        let Flags {
            negative: n,
            zero: z,
            carry: c,
            overflow: v,
        } = self.flags;
        match condition {
            0b0000 => z,            // EQ
            0b0001 => !z,           // NE
            0b0010 => c,            // CS / HS
            0b0011 => !c,           // CC / LO
            0b0100 => n,            // MI
            0b0101 => !n,           // PL
            0b0110 => v,            // VS
            0b0111 => !v,           // VC
            0b1000 => c && !z,      // HI
            0b1001 => !c || z,      // LS
            0b1010 => n == v,       // GE
            0b1011 => n != v,       // LT
            0b1100 => !z && n == v, // GT
            0b1101 => z || n != v,  // LE
            _ => true,              // AL / NV
        }
    }

    fn run(&mut self, code: &[u32]) -> Result<u64, String> {
        for _ in 0..MAX_STEPS {
            let index = usize::try_from(self.pc / 4)
                .map_err(|_| format!("pc 0x{:x} does not fit in usize", self.pc))?;
            let word = *code
                .get(index)
                .ok_or_else(|| format!("pc 0x{:x} is outside the code stream", self.pc))?;
            if self.step(word)? {
                return Ok(self.register(0));
            }
        }
        Err(format!(
            "fixture did not terminate within {MAX_STEPS} steps"
        ))
    }

    /// Execute one instruction; returns `true` when `RET` was executed.
    #[allow(clippy::too_many_lines)]
    fn step(&mut self, word: u32) -> Result<bool, String> {
        let pc = self.pc;
        let rd = word & 0x1f;
        let rn = (word >> 5) & 0x1f;
        let rm = (word >> 16) & 0x1f;

        // RET X30.
        if word & 0xffff_fc1f == 0xd65f_0000 {
            if rn != 30 {
                return Err(format!("RET X{rn} is not supported by the fixtures"));
            }
            self.pc = self.pc.wrapping_add(4);
            return Ok(true);
        }

        // MOVZ Xd, #imm16, LSL #0.
        if word & 0xff80_0000 == 0xd280_0000 && (word >> 21) & 0x3 == 0 {
            self.set_register(rd, u64::from((word >> 5) & 0xffff));
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        // MOV Xd, Xm (the ORR Xd, XZR, Xm alias).
        if word & 0xffe0_ffe0 == 0xaa00_03e0 {
            self.set_register(rd, self.register(rm));
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        // ADD / SUB / SUBS (CMP) shifted register, LSL #0.
        let arithmetic = word & 0xffe0_fc00;
        if matches!(arithmetic, 0x8b00_0000 | 0xcb00_0000 | 0xeb00_0000) {
            let left = self.register(rn);
            let right = self.register(rm);
            if arithmetic == 0x8b00_0000 {
                self.set_register(rd, left.wrapping_add(right));
            } else {
                let result = left.wrapping_sub(right);
                self.set_register(rd, result);
                if arithmetic == 0xeb00_0000 {
                    self.flags = Flags {
                        negative: result >> 63 != 0,
                        zero: result == 0,
                        carry: left >= right,
                        overflow: ((left ^ right) & (left ^ result)) >> 63 != 0,
                    };
                }
            }
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        // B.cond.
        if word & 0xff00_0010 == 0x5400_0000 {
            let offset = i64::from(sign_extend((word >> 5) & 0x7ffff, 19)) << 2;
            let condition = word & 0xf;
            self.pc = if self.condition_holds(condition) {
                pc.wrapping_add(offset as u64)
            } else {
                pc.wrapping_add(4)
            };
            return Ok(false);
        }

        // B.
        if word & 0xfc00_0000 == 0x1400_0000 {
            let offset = i64::from(sign_extend(word & 0x03ff_ffff, 26)) << 2;
            self.pc = pc.wrapping_add(offset as u64);
            return Ok(false);
        }

        // CBZ / CBNZ.
        if word & 0xff00_0000 == 0xb400_0000 || word & 0xff00_0000 == 0xb500_0000 {
            let is_cbz = word & 0xff00_0000 == 0xb400_0000;
            let offset = i64::from(sign_extend((word >> 5) & 0x7ffff, 19)) << 2;
            let value = self.register(rd);
            let take = if is_cbz { value == 0 } else { value != 0 };
            self.pc = if take {
                pc.wrapping_add(offset as u64)
            } else {
                pc.wrapping_add(4)
            };
            return Ok(false);
        }

        // LDR Xt, [Xn], #imm (post-index, 64-bit).
        if word & 0xffe0_0c00 == 0xf840_0400 {
            let address = self.register(rn);
            let value = self.load(address)?;
            let offset = i64::from(sign_extend((word >> 12) & 0x1ff, 9));
            self.set_register(rn, address.wrapping_add(offset as u64));
            self.set_register(rd, value);
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        // EOR / AND shifted register, LSL #0.
        let logical = word & 0xffe0_fc00;
        if matches!(logical, 0xca00_0000 | 0x8a00_0000) {
            let value = if logical == 0xca00_0000 {
                self.register(rn) ^ self.register(rm)
            } else {
                self.register(rn) & self.register(rm)
            };
            self.set_register(rd, value);
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        // LSLV / LSRV (the LSL / LSR register aliases).
        if matches!(logical, 0x9ac0_2000 | 0x9ac0_2400) {
            let shift = (self.register(rm) & 63) as u32;
            let value = if logical == 0x9ac0_2000 {
                self.register(rn).wrapping_shl(shift)
            } else {
                self.register(rn).wrapping_shr(shift)
            };
            self.set_register(rd, value);
            self.pc = self.pc.wrapping_add(4);
            return Ok(false);
        }

        Err(format!("unsupported instruction 0x{word:08x} at 0x{pc:x}"))
    }
}

fn sign_extend(value: u32, bits: u32) -> i32 {
    let shift = 32 - bits;
    ((value << shift) as i32) >> shift
}

fn run_scalar(code: &[u32], input: u64) -> u64 {
    let mut machine = Machine::new();
    machine.set_register(0, input);
    machine.run(code).expect("scalar fixture must terminate")
}

fn run_array_sum(code: &[u32], values: &[u64]) -> u64 {
    let mut machine = Machine::new();
    for (index, value) in values.iter().enumerate() {
        machine.store(ARRAY_BASE + index as u64 * 8, *value);
    }
    machine.set_register(0, ARRAY_BASE);
    machine.set_register(1, values.len() as u64);
    machine.run(code).expect("array fixture must terminate")
}

/// Mnemonic of an instruction word, for coverage assertions only.
fn mnemonic(word: u32) -> &'static str {
    if word & 0xffff_fc1f == 0xd65f_0000 {
        "RET"
    } else if word & 0xff80_0000 == 0xd280_0000 {
        "MOVZ"
    } else if word & 0xffe0_ffe0 == 0xaa00_03e0 {
        "MOV"
    } else {
        match word & 0xffe0_fc00 {
            0x8b00_0000 => "ADD",
            0xcb00_0000 => "SUB",
            0xeb00_0000 => "CMP",
            0xca00_0000 => "EOR",
            0x8a00_0000 => "AND",
            0x9ac0_2000 => "LSL",
            0x9ac0_2400 => "LSR",
            _ if word & 0xff00_0010 == 0x5400_0000 => "B.cond",
            _ if word & 0xfc00_0000 == 0x1400_0000 => "B",
            _ if word & 0xff00_0000 == 0xb400_0000 => "CBZ",
            _ if word & 0xff00_0000 == 0xb500_0000 => "CBNZ",
            _ if word & 0xffe0_0c00 == 0xf840_0400 => "LDR",
            _ => "UNKNOWN",
        }
    }
}

#[test]
fn reference_implementations_match_known_values() {
    for &(n, expected) in fixtures::FIBONACCI_CASES {
        assert_eq!(fixtures::fibonacci(n), expected, "fibonacci({n})");
    }
    assert_eq!(fixtures::array_sum(&[]), 0);
    assert_eq!(fixtures::array_sum(&[1, 2, 3, 4]), 10);
    assert_eq!(fixtures::array_sum(&[u64::MAX, 1]), 0, "wrapping sum");
    for &value in fixtures::HASH_MIX_CASES {
        assert!(fixtures::hash_mix(value) <= 0xff, "masked to 8 bits");
    }
}

#[test]
fn fixtures_are_well_formed_streams() {
    for fixture in fixtures::ALGORITHMS {
        assert!(!fixture.code.is_empty(), "{}", fixture.name);
        assert_eq!(
            *fixture.code.last().unwrap(),
            0xd65f_03c0,
            "{} must end with RET",
            fixture.name
        );
        let bytes = fixtures::instruction_bytes(fixture.code);
        assert_eq!(bytes.len(), fixture.code.len() * 4);
        for (word, chunk) in fixture.code.iter().zip(bytes.chunks_exact(4)) {
            assert_eq!(
                *word,
                u32::from_le_bytes(chunk.try_into().unwrap()),
                "{} is not little-endian",
                fixture.name
            );
        }
    }
}

#[test]
fn fixtures_cover_the_advertised_instructions() {
    for fixture in fixtures::ALGORITHMS {
        let mnemonics: HashSet<&str> = fixture.code.iter().map(|&word| mnemonic(word)).collect();
        assert!(
            !mnemonics.contains("UNKNOWN"),
            "{} contains an unrecognized encoding",
            fixture.name
        );
        for expected in fixture.exercised {
            assert!(
                mnemonics.contains(expected),
                "{} does not exercise {expected} (found {mnemonics:?})",
                fixture.name
            );
        }
    }
}

#[test]
fn fibonacci_machine_code_matches_reference() {
    for n in 0..=40 {
        assert_eq!(
            run_scalar(fixtures::FIBONACCI_CODE, n),
            fixtures::fibonacci(n),
            "fibonacci({n})"
        );
    }
}

#[test]
fn array_sum_machine_code_matches_reference() {
    for values in fixtures::ARRAY_SUM_CASES {
        assert_eq!(
            run_array_sum(fixtures::ARRAY_SUM_CODE, values),
            fixtures::array_sum(values),
            "array_sum({values:?})"
        );
    }

    let long: Vec<u64> = (0..256).map(|index| index * 3).collect();
    assert_eq!(
        run_array_sum(fixtures::ARRAY_SUM_CODE, &long),
        fixtures::array_sum(&long)
    );
}

#[test]
fn hash_mix_machine_code_matches_reference() {
    for &value in fixtures::HASH_MIX_CASES {
        assert_eq!(
            run_scalar(fixtures::HASH_MIX_CODE, value),
            fixtures::hash_mix(value),
            "hash_mix({value:#x})"
        );
    }
    for value in 0..1024 {
        assert_eq!(
            run_scalar(fixtures::HASH_MIX_CODE, value),
            fixtures::hash_mix(value),
            "hash_mix({value:#x})"
        );
    }
}
