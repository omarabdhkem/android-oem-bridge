//! Decoder for the minimal, strictly documented ARM64 subset.
//!
//! Supported 64-bit instructions (A64, little-endian):
//!
//! - `ADD Xd, Xn, Xm` (shifted register, `LSL #0`, no flags)
//! - `SUB Xd, Xn, Xm` (shifted register, `LSL #0`, no flags)
//! - `MOV Xd, Xm` (the `ORR Xd, XZR, Xm` alias)
//! - `MOVZ Xd, #imm16` (`LSL #0`)
//! - `RET` (`RET X30`)
//!
//! Operand registers must be `X0..X7`, which map onto the x86_64 System V
//! argument registers. `XZR` is only accepted as the source marker of the
//! `MOV` alias. Everything else is rejected with
//! [`TranslationError::UnsupportedInstruction`] or
//! [`TranslationError::UnsupportedRegister`].

use crate::error::TranslationError;

/// Number of guest registers the reference backend can address.
pub const SUPPORTED_REGISTER_COUNT: u8 = 8;

/// A decoded instruction from the supported subset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm64Instruction {
    /// `ADD Xd, Xn, Xm` (64-bit, shifted register, no flags).
    Add {
        /// Destination register (`Xd`).
        rd: u8,
        /// First source register (`Xn`).
        rn: u8,
        /// Second source register (`Xm`).
        rm: u8,
    },
    /// `SUB Xd, Xn, Xm` (64-bit, shifted register, no flags).
    Sub {
        /// Destination register (`Xd`).
        rd: u8,
        /// First source register (`Xn`).
        rn: u8,
        /// Second source register (`Xm`).
        rm: u8,
    },
    /// `MOV Xd, Xm` alias (`ORR Xd, XZR, Xm`).
    MovRegister {
        /// Destination register (`Xd`).
        rd: u8,
        /// Source register (`Xm`).
        rm: u8,
    },
    /// `MOVZ Xd, #imm16` (logical shift left 0).
    MovImmediate {
        /// Destination register (`Xd`).
        rd: u8,
        /// Zero-extended 16-bit immediate value.
        immediate: u64,
    },
    /// `RET X30`.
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

    // RET X30: 1101011 0 0 10111111 000000 Rn 00000.
    if word & 0xffff_fc1f == 0xd65f_0000 {
        if rn == 30 {
            return Ok(Arm64Instruction::Return);
        }
        return Err(TranslationError::UnsupportedInstruction { word, offset });
    }

    // ADD/SUB (shifted register): sf op S 01011 shift 0 Rm imm6 Rn Rd.
    let op = (word >> 30) & 1;
    let set_flags = (word >> 29) & 1;
    let arithmetic_group = (word >> 24) & 0x1f;
    let shift = (word >> 22) & 0x3;
    let bit_21 = (word >> 21) & 1;
    let imm6 = (word >> 10) & 0x3f;
    if sf == 1
        && set_flags == 0
        && arithmetic_group == 0b0_1011
        && shift == 0
        && bit_21 == 0
        && imm6 == 0
    {
        check_registers(&[rd, rn, rm], offset)?;
        return Ok(if op == 0 {
            Arm64Instruction::Add { rd, rn, rm }
        } else {
            Arm64Instruction::Sub { rd, rn, rm }
        });
    }

    // MOV Xd, Xm alias of ORR (shifted register): sf 01 01010 shift 0 Rm imm6 11111 Rd.
    let opc = (word >> 29) & 0x3;
    let logical_group = (word >> 24) & 0x1f;
    if sf == 1
        && opc == 0b01
        && logical_group == 0b0_1010
        && shift == 0
        && bit_21 == 0
        && imm6 == 0
        && rn == 31
    {
        check_registers(&[rd, rm], offset)?;
        return Ok(Arm64Instruction::MovRegister { rd, rm });
    }

    // MOVZ Xd, #imm16, LSL #0: sf 10 100101 hw imm16 Rd.
    let move_group = (word >> 23) & 0x3f;
    let hw = (word >> 21) & 0x3;
    if sf == 1 && opc == 0b10 && move_group == 0b100101 && hw == 0 {
        check_registers(&[rd], offset)?;
        let immediate = u64::from((word >> 5) & 0xffff);
        return Ok(Arm64Instruction::MovImmediate { rd, immediate });
    }

    Err(TranslationError::UnsupportedInstruction { word, offset })
}

fn check_registers(registers: &[u8], offset: usize) -> Result<(), TranslationError> {
    for &register in registers {
        if register >= SUPPORTED_REGISTER_COUNT {
            return Err(TranslationError::UnsupportedRegister { register, offset });
        }
    }
    Ok(())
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
                rm: 1
            })
        );
        assert_eq!(
            decode(0xcb02_0003, 4),
            Ok(Arm64Instruction::Sub {
                rd: 3,
                rn: 0,
                rm: 2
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
        // ADD with a shifted operand.
        assert!(matches!(
            decode(0x8b01_0400, 0),
            Err(TranslationError::UnsupportedInstruction { .. })
        ));
        // RET X1 is an indirect branch, not a function return.
        assert!(matches!(
            decode(0xd65f_0020, 0),
            Err(TranslationError::UnsupportedInstruction { .. })
        ));
    }

    #[test]
    fn rejects_registers_outside_the_subset() {
        // ADD X8, X0, X1
        assert_eq!(
            decode(0x8b01_0008, 0),
            Err(TranslationError::UnsupportedRegister {
                register: 8,
                offset: 0
            })
        );
    }
}
