//! Minimal x86_64 encoder for the reference ARM64 backend.
//!
//! Only the instructions needed by [`crate::arm64`]'s subset are emitted.
//! The generated function follows the System V AMD64 ABI: guest `X0..X7`
//! live in the argument registers and the guest `X0` is moved into `RAX`
//! before returning.

use crate::arm64::Arm64Instruction;
use crate::error::TranslationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct X86Register(u8);

const RAX: X86Register = X86Register(0);
const RCX: X86Register = X86Register(1);
const RDX: X86Register = X86Register(2);
const RSI: X86Register = X86Register(6);
const RDI: X86Register = X86Register(7);
const R8: X86Register = X86Register(8);
const R9: X86Register = X86Register(9);
const R10: X86Register = X86Register(10);
const R11: X86Register = X86Register(11);

/// Map a guest `X0..X7` onto a System V argument register.
pub(crate) fn guest_register(index: u8, offset: usize) -> Result<X86Register, TranslationError> {
    Ok(match index {
        0 => RDI,
        1 => RSI,
        2 => RDX,
        3 => RCX,
        4 => R8,
        5 => R9,
        6 => R10,
        7 => R11,
        register => return Err(TranslationError::UnsupportedRegister { register, offset }),
    })
}

/// Encode one decoded instruction.
pub(crate) fn emit(
    code: &mut Vec<u8>,
    instruction: Arm64Instruction,
    offset: usize,
) -> Result<(), TranslationError> {
    match instruction {
        Arm64Instruction::Add { rd, rn, rm, .. } => {
            let destination = guest_register(rd, offset)?;
            let left = guest_register(rn, offset)?;
            let right = guest_register(rm, offset)?;
            if destination == left {
                add_reg64(code, destination, right);
            } else if destination == right {
                add_reg64(code, destination, left);
            } else {
                mov_reg64(code, destination, left);
                add_reg64(code, destination, right);
            }
        }
        Arm64Instruction::Sub { rd, rn, rm, .. } => {
            let destination = guest_register(rd, offset)?;
            let left = guest_register(rn, offset)?;
            let right = guest_register(rm, offset)?;
            if destination == left {
                sub_reg64(code, destination, right);
            } else {
                mov_reg64(code, destination, left);
                sub_reg64(code, destination, right);
            }
        }
        Arm64Instruction::MovRegister { rd, rm } => {
            mov_reg64(
                code,
                guest_register(rd, offset)?,
                guest_register(rm, offset)?,
            );
        }
        Arm64Instruction::MovImmediate { rd, immediate } => {
            mov_imm64(code, guest_register(rd, offset)?, immediate);
        }
        Arm64Instruction::Return => {
            mov_reg64(code, RAX, RDI);
            code.push(0xc3); // ret
        }
        _ => {
            return Err(TranslationError::BackendFailure {
                reason: "instruction requires the reference executor".into(),
            });
        }
    }
    Ok(())
}

fn rex(code: &mut Vec<u8>, w: bool, reg: X86Register, rm: X86Register) {
    let byte = 0x40 | (u8::from(w) << 3) | ((reg.0 >> 3) << 2) | (rm.0 >> 3);
    code.push(byte);
}

fn mov_reg64(code: &mut Vec<u8>, destination: X86Register, source: X86Register) {
    rex(code, true, source, destination);
    code.push(0x89); // mov r/m64, r64
    code.push(0xc0 | ((source.0 & 7) << 3) | (destination.0 & 7));
}

fn add_reg64(code: &mut Vec<u8>, destination: X86Register, source: X86Register) {
    rex(code, true, source, destination);
    code.push(0x01); // add r/m64, r64
    code.push(0xc0 | ((source.0 & 7) << 3) | (destination.0 & 7));
}

fn sub_reg64(code: &mut Vec<u8>, destination: X86Register, source: X86Register) {
    rex(code, true, source, destination);
    code.push(0x29); // sub r/m64, r64
    code.push(0xc0 | ((source.0 & 7) << 3) | (destination.0 & 7));
}

fn mov_imm64(code: &mut Vec<u8>, destination: X86Register, immediate: u64) {
    rex(code, true, X86Register(0), destination);
    code.push(0xb8 + (destination.0 & 7)); // mov r64, imm64
    code.extend_from_slice(&immediate.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec_mem::ExecutableCode;

    fn compile(instructions: &[Arm64Instruction]) -> ExecutableCode {
        let mut code = Vec::new();
        for (offset, instruction) in instructions.iter().enumerate() {
            emit(&mut code, *instruction, offset * 4).unwrap();
        }
        ExecutableCode::from_code(&code).unwrap()
    }

    fn run_binary(code: ExecutableCode, left: u64, right: u64) -> u64 {
        let function: extern "C" fn(u64, u64) -> u64 = unsafe {
            // SAFETY: `compile` only emits the supported subset, whose
            // generated code follows the System V ABI with two integer
            // arguments and an X0/RAX return.
            std::mem::transmute(code.as_ptr())
        };
        function(left, right)
    }

    #[test]
    fn executes_add_and_return() {
        let code = compile(&[
            Arm64Instruction::Add {
                rd: 0,
                rn: 0,
                rm: 1,
            },
            Arm64Instruction::Return,
        ]);
        assert_eq!(run_binary(code, 20, 22), 42);
    }

    #[test]
    fn executes_sub_and_return() {
        let code = compile(&[
            Arm64Instruction::Sub {
                rd: 0,
                rn: 0,
                rm: 1,
            },
            Arm64Instruction::Return,
        ]);
        assert_eq!(run_binary(code, 50, 8), 42);
    }

    #[test]
    fn executes_mov_register_and_immediate() {
        let code = compile(&[
            Arm64Instruction::MovRegister { rd: 2, rm: 1 },
            Arm64Instruction::MovImmediate {
                rd: 0,
                immediate: 7,
            },
            Arm64Instruction::Add {
                rd: 0,
                rn: 0,
                rm: 2,
            },
            Arm64Instruction::Return,
        ]);
        assert_eq!(run_binary(code, 0, 35), 42);
    }

    #[test]
    fn executes_add_with_distinct_destination() {
        let code = compile(&[
            Arm64Instruction::Add {
                rd: 2,
                rn: 0,
                rm: 1,
            },
            Arm64Instruction::MovRegister { rd: 0, rm: 2 },
            Arm64Instruction::Return,
        ]);
        assert_eq!(run_binary(code, 19, 23), 42);
    }
}
