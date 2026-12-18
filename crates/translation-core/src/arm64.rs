//! Decoder for the implemented 64-bit ARMv8 integer/control-flow subset.

use crate::error::TranslationError;

/// A64 conditional branch conditions supported by the reference executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Eq,
    Ne,
    Cs,
    Cc,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shift {
    Lsl,
    Lsr,
    Asr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressMode {
    Offset,
    PreIndex,
    PostIndex,
}

/// A decoded instruction from the reference subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm64Instruction {
    Add {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Sub {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    AddShifted {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: Shift,
        amount: u8,
    },
    SubShifted {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: Shift,
        amount: u8,
    },
    AddImmediate {
        rd: u8,
        rn: u8,
        immediate: u64,
    },
    SubImmediate {
        rd: u8,
        rn: u8,
        immediate: u64,
    },
    MovRegister {
        rd: u8,
        rm: u8,
    },
    MovImmediate {
        rd: u8,
        immediate: u64,
    },
    And {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: Shift,
        amount: u8,
    },
    Orr {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: Shift,
        amount: u8,
    },
    Eor {
        rd: u8,
        rn: u8,
        rm: u8,
        shift: Shift,
        amount: u8,
    },
    Lsl {
        rd: u8,
        rn: u8,
        amount: u8,
    },
    LslVariable {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Lsr {
        rd: u8,
        rn: u8,
        amount: u8,
    },
    LsrVariable {
        rd: u8,
        rn: u8,
        rm: u8,
    },
    Asr {
        rd: u8,
        rn: u8,
        amount: u8,
    },
    CompareRegister {
        rn: u8,
        rm: u8,
    },
    CompareImmediate {
        rn: u8,
        immediate: u64,
    },
    Branch {
        displacement: i64,
    },
    BranchCondition {
        condition: Condition,
        displacement: i64,
    },
    CompareBranch {
        rt: u8,
        nonzero: bool,
        displacement: i64,
    },
    BranchLink {
        displacement: i64,
    },
    Load {
        rt: u8,
        rn: u8,
        offset: i64,
    },
    Store {
        rt: u8,
        rn: u8,
        offset: i64,
    },
    LoadStoreIndexed {
        rt: u8,
        rn: u8,
        offset: i64,
        load: bool,
        mode: AddressMode,
    },
    LoadStorePair {
        rt: u8,
        rt2: u8,
        rn: u8,
        offset: i64,
        load: bool,
        mode: AddressMode,
    },
    Return,
}

/// Decode one 32-bit A64 instruction word.
///
/// `offset` is the byte offset of the instruction inside the function, used
/// only for error reporting.
pub fn decode(word: u32, offset: usize) -> Result<Arm64Instruction, TranslationError> {
    let sf = word >> 31;
    let rd = (word & 0x1f) as u8;
    let rn = ((word >> 5) & 0x1f) as u8;
    let rm = ((word >> 16) & 0x1f) as u8;

    // B and BL (signed imm26, relative to the instruction address).
    if word & 0xfc00_0000 == 0x1400_0000 || word & 0xfc00_0000 == 0x9400_0000 {
        let immediate = sign_extend(u64::from(word & 0x03ff_ffff), 26) << 2;
        if word & 0xfc00_0000 == 0x9400_0000 {
            return Ok(Arm64Instruction::BranchLink {
                displacement: immediate,
            });
        }
        return Ok(Arm64Instruction::Branch {
            displacement: immediate,
        });
    }

    // B.cond (only the explicitly supported condition codes).
    if word & 0xff00_0010 == 0x5400_0000 {
        let condition = match word & 0xf {
            0 => Condition::Eq,
            1 => Condition::Ne,
            2 => Condition::Cs,
            3 => Condition::Cc,
            10 => Condition::Ge,
            11 => Condition::Lt,
            12 => Condition::Gt,
            13 => Condition::Le,
            _ => return Err(TranslationError::UnsupportedInstruction { word, offset }),
        };
        let immediate = sign_extend(u64::from((word >> 5) & 0x7ffff), 19) << 2;
        return Ok(Arm64Instruction::BranchCondition {
            condition,
            displacement: immediate,
        });
    }

    // CBZ / CBNZ Xn, signed imm19.
    if word & 0x7e00_0000 == 0x3400_0000 && sf == 1 {
        let rt = rd;
        check_gpr_or_zero(rt, offset)?;
        return Ok(Arm64Instruction::CompareBranch {
            rt,
            nonzero: (word >> 24) & 1 != 0,
            displacement: sign_extend(u64::from((word >> 5) & 0x7ffff), 19) << 2,
        });
    }

    // RET X30 only. BL updates X30 and the executor treats a RET to the
    // in-function link address as a subroutine return.
    if word & 0xffff_fc1f == 0xd65f_0000 {
        if rn == 30 {
            return Ok(Arm64Instruction::Return);
        }
        return Err(TranslationError::UnsupportedInstruction { word, offset });
    }

    let op = (word >> 30) & 1;
    let set_flags = (word >> 29) & 1;
    let arithmetic_group = (word >> 24) & 0x1f;
    let shift_bits = (word >> 22) & 0x3;
    let bit_21 = (word >> 21) & 1;
    let imm6 = (word >> 10) & 0x3f;

    // CMP Xn, Xm is SUBS XZR, Xn, Xm (shifted-register form).
    if sf == 1
        && op == 1
        && set_flags == 1
        && arithmetic_group == 0b0_1011
        && shift_bits == 0
        && bit_21 == 0
        && imm6 == 0
        && rd == 31
    {
        check_gpr(rn, offset)?;
        check_gpr_or_zero(rm, offset)?;
        return Ok(Arm64Instruction::CompareRegister { rn, rm });
    }

    // ADD/SUB (shifted register), including the documented LSL/LSR/ASR
    // operand shifts. Flag-setting variants are only accepted for CMP.
    if sf == 1 && set_flags == 0 && arithmetic_group == 0b0_1011 && shift_bits <= 2 && bit_21 == 0 {
        check_registers(&[rd, rn, rm], offset)?;
        let shift = decode_shift(shift_bits);
        return Ok(if op == 0 && shift == Shift::Lsl && imm6 == 0 {
            Arm64Instruction::Add { rd, rn, rm }
        } else if op == 1 && shift == Shift::Lsl && imm6 == 0 {
            Arm64Instruction::Sub { rd, rn, rm }
        } else if op == 0 {
            Arm64Instruction::AddShifted {
                rd,
                rn,
                rm,
                shift,
                amount: imm6 as u8,
            }
        } else {
            Arm64Instruction::SubShifted {
                rd,
                rn,
                rm,
                shift,
                amount: imm6 as u8,
            }
        });
    }

    let opc = (word >> 29) & 0x3;
    let logical_group = (word >> 24) & 0x1f;
    let variable_shift = word & 0xffe0_fc00;
    if variable_shift == 0x9ac0_2000 || variable_shift == 0x9ac0_2400 {
        check_registers(&[rd, rn, rm], offset)?;
        return Ok(if variable_shift == 0x9ac0_2000 {
            Arm64Instruction::LslVariable { rd, rn, rm }
        } else {
            Arm64Instruction::LsrVariable { rd, rn, rm }
        });
    }

    // Logical (shifted-register), 64-bit, with LSL/LSR/ASR.
    if sf == 1 && logical_group == 0b0_1010 && shift_bits <= 2 && bit_21 == 0 {
        check_registers(&[rd, rm], offset)?;
        let shift = decode_shift(shift_bits);
        if opc == 1 && rn == 31 && shift == Shift::Lsl && imm6 == 0 {
            return Ok(Arm64Instruction::MovRegister { rd, rm });
        }
        check_gpr_or_zero(rn, offset)?;
        return match opc {
            0 => Ok(Arm64Instruction::And {
                rd,
                rn,
                rm,
                shift,
                amount: imm6 as u8,
            }),
            1 => Ok(Arm64Instruction::Orr {
                rd,
                rn,
                rm,
                shift,
                amount: imm6 as u8,
            }),
            2 => Ok(Arm64Instruction::Eor {
                rd,
                rn,
                rm,
                shift,
                amount: imm6 as u8,
            }),
            _ => Err(TranslationError::UnsupportedInstruction { word, offset }),
        };
    }

    // MOVZ Xd, #imm16, LSL #0.
    let move_group = (word >> 23) & 0x3f;
    let hw = (word >> 21) & 0x3;
    if sf == 1 && opc == 0b10 && move_group == 0b100101 && hw == 0 {
        check_registers(&[rd], offset)?;
        let immediate = u64::from((word >> 5) & 0xffff);
        return Ok(Arm64Instruction::MovImmediate { rd, immediate });
    }

    // ADD/SUB (immediate), including SP adjustments used by stack frames.
    if sf == 1 && word & 0x1f00_0000 == 0x1100_0000 && set_flags == 0 {
        check_gpr_or_sp(rd, offset)?;
        check_gpr_or_sp(rn, offset)?;
        let immediate =
            u64::from((word >> 10) & 0xfff) << (if (word >> 22) & 1 == 0 { 0 } else { 12 });
        return Ok(if op == 0 {
            Arm64Instruction::AddImmediate { rd, rn, immediate }
        } else {
            Arm64Instruction::SubImmediate { rd, rn, immediate }
        });
    }

    // CMP Xn, #imm12{, LSL #12}: SUBS XZR, Xn, #imm.
    if sf == 1 && word & 0x1f00_0000 == 0x1100_0000 && set_flags == 1 && rd == 31 && op == 1 {
        check_gpr(rn, offset)?;
        let immediate =
            u64::from((word >> 10) & 0xfff) << (if (word >> 22) & 1 == 0 { 0 } else { 12 });
        return Ok(Arm64Instruction::CompareImmediate { rn, immediate });
    }

    // LSR/LSL are UBFM aliases; ASR is an SBFM alias.
    let bitfield_opcode = word & 0x7f80_0000;
    if sf == 1 && matches!(bitfield_opcode, 0x5300_0000 | 0x1300_0000) && (word >> 22) & 1 == 1 {
        check_registers(&[rd, rn], offset)?;
        let immr = ((word >> 16) & 0x3f) as u8;
        let imms = ((word >> 10) & 0x3f) as u8;
        if opc == 0b10 {
            if imms == 63 {
                return Ok(Arm64Instruction::Lsr {
                    rd,
                    rn,
                    amount: immr,
                });
            }
            if immr == (imms.wrapping_add(1) & 0x3f) {
                let amount = 63 - imms;
                return Ok(Arm64Instruction::Lsl { rd, rn, amount });
            }
        } else if opc == 0 && imms == 63 {
            return Ok(Arm64Instruction::Asr {
                rd,
                rn,
                amount: immr,
            });
        }
    }

    // Unsigned-offset 64-bit LDR/STR.
    let memory_opcode = word & 0xffc0_0000;
    if memory_opcode == 0xf940_0000 || memory_opcode == 0xf900_0000 {
        check_gpr_or_zero(rd, offset)?;
        check_gpr_or_sp(rn, offset)?;
        let byte_offset = i64::from((word >> 10) & 0xfff) * 8;
        return Ok(if memory_opcode == 0xf940_0000 {
            Arm64Instruction::Load {
                rt: rd,
                rn,
                offset: byte_offset,
            }
        } else {
            Arm64Instruction::Store {
                rt: rd,
                rn,
                offset: byte_offset,
            }
        });
    }

    // Signed unscaled immediate LDR/STR, including pre/post-index forms.
    let unscaled_opcode = word & 0xffe0_0000;
    if unscaled_opcode == 0xf840_0000 || unscaled_opcode == 0xf800_0000 {
        let mode = match (word >> 10) & 0x3 {
            0 => AddressMode::Offset,
            1 => AddressMode::PostIndex,
            3 => AddressMode::PreIndex,
            _ => return Err(TranslationError::UnsupportedInstruction { word, offset }),
        };
        check_gpr_or_zero(rd, offset)?;
        check_gpr_or_sp(rn, offset)?;
        return Ok(Arm64Instruction::LoadStoreIndexed {
            rt: rd,
            rn,
            offset: sign_extend(u64::from((word >> 12) & 0x1ff), 9),
            load: (word >> 22) & 1 != 0,
            mode,
        });
    }

    // STP/LDP 64-bit integer pair with offset, pre-index, or post-index.
    if word & 0x3e00_0000 == 0x2800_0000 && (word >> 30) & 0x3 == 0b10 {
        let mode = match (word >> 23) & 0x3 {
            0b01 => AddressMode::PostIndex,
            0b10 => AddressMode::Offset,
            0b11 => AddressMode::PreIndex,
            _ => return Err(TranslationError::UnsupportedInstruction { word, offset }),
        };
        let rt2 = ((word >> 10) & 0x1f) as u8;
        check_gpr_or_zero(rd, offset)?;
        check_gpr_or_zero(rt2, offset)?;
        check_gpr_or_sp(rn, offset)?;
        let pair_offset = sign_extend(u64::from((word >> 15) & 0x7f), 7) * 8;
        return Ok(Arm64Instruction::LoadStorePair {
            rt: rd,
            rt2,
            rn,
            offset: pair_offset,
            load: (word >> 22) & 1 != 0,
            mode,
        });
    }

    // CBZ/CBNZ and branch patterns are intentionally accepted only above.
    Err(TranslationError::UnsupportedInstruction { word, offset })
}

fn decode_shift(bits: u32) -> Shift {
    match bits {
        0 => Shift::Lsl,
        1 => Shift::Lsr,
        2 => Shift::Asr,
        _ => unreachable!("caller checks the encoding"),
    }
}

fn sign_extend(value: u64, bits: u32) -> i64 {
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

fn check_gpr(register: u8, offset: usize) -> Result<(), TranslationError> {
    if !supported_gpr(register) {
        return Err(TranslationError::UnsupportedRegister { register, offset });
    }
    Ok(())
}

fn check_gpr_or_zero(register: u8, offset: usize) -> Result<(), TranslationError> {
    if register == 31 || supported_gpr(register) {
        Ok(())
    } else {
        Err(TranslationError::UnsupportedRegister { register, offset })
    }
}

fn check_gpr_or_sp(register: u8, offset: usize) -> Result<(), TranslationError> {
    check_gpr_or_zero(register, offset)
}

fn check_registers(registers: &[u8], offset: usize) -> Result<(), TranslationError> {
    for &register in registers {
        if !supported_gpr(register) {
            return Err(TranslationError::UnsupportedRegister { register, offset });
        }
    }
    Ok(())
}

fn supported_gpr(register: u8) -> bool {
    register < 8 || matches!(register, 29 | 30)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_supported_subset() {
        assert_eq!(
            decode(0x8b01_0000, 0),
            Ok(Arm64Instruction::Add {
                rd: 0,
                rn: 0,
                rm: 1,
            })
        );
        assert_eq!(
            decode(0xcb02_0003, 4),
            Ok(Arm64Instruction::Sub {
                rd: 3,
                rn: 0,
                rm: 2,
            })
        );
        assert_eq!(
            decode(0xaa01_03e0, 8),
            Ok(Arm64Instruction::MovRegister { rd: 0, rm: 1 })
        );
        assert_eq!(
            decode(0xd280_0540, 12),
            Ok(Arm64Instruction::MovImmediate {
                rd: 0,
                immediate: 42
            })
        );
        assert_eq!(decode(0xd65f_03c0, 16), Ok(Arm64Instruction::Return));
    }

    #[test]
    fn rejects_instructions_outside_the_subset() {
        // MUL X0, X0, X1
        assert_eq!(
            decode(0x9b01_7c00, 0),
            Err(TranslationError::UnsupportedInstruction {
                word: 0x9b01_7c00,
                offset: 0
            })
        );
        // RET X1 is an indirect branch, not a function return.
        assert!(matches!(
            decode(0xd65f_0020, 0),
            Err(TranslationError::UnsupportedInstruction { .. })
        ));
    }

    #[test]
    fn rejects_registers_outside_the_subset() {
        // ADD X31, X0, X1 (zero register is unsupported as a destination).
        assert_eq!(
            decode(0x8b01_001f, 0),
            Err(TranslationError::UnsupportedRegister {
                register: 31,
                offset: 0
            })
        );
    }
}
