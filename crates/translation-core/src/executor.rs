//! Safe, bounded interpreter for the reference ARM64 instruction subset.

use crate::arm64::{AddressMode, Arm64Instruction as I, Condition, Shift, decode};
use crate::{GuestMemory, TranslationError};

/// Hard ceiling applied even if a caller supplies a larger execution budget.
pub const MAX_EXECUTION_STEPS: usize = 1_000_000;

/// Decoded ARM64 instructions with statically validated in-function branches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPlan {
    instructions: Vec<I>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Nzcv {
    n: bool,
    z: bool,
    c: bool,
    v: bool,
}

impl ExecutionPlan {
    /// Decode one function and reject branches that leave its instruction body.
    pub fn compile(code: &[u8]) -> Result<Self, TranslationError> {
        if code.is_empty() {
            return Err(TranslationError::EmptyInput);
        }
        if code.len() % 4 != 0 {
            let offset = code.len() / 4 * 4;
            return Err(TranslationError::TruncatedInstruction {
                offset,
                remaining: code.len() - offset,
            });
        }

        let instructions = code
            .chunks_exact(4)
            .enumerate()
            .map(|(index, chunk)| {
                decode(
                    u32::from_le_bytes(chunk.try_into().expect("instruction width is four")),
                    index * 4,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !instructions.contains(&I::Return) {
            return Err(TranslationError::MissingReturn);
        }
        for (index, instruction) in instructions.iter().enumerate() {
            if let Some(displacement) = branch_displacement(*instruction) {
                validate_target(index, displacement, instructions.len())?;
            }
        }
        Ok(Self { instructions })
    }

    /// Execute with six System V integer arguments and an explicit step budget.
    ///
    /// The reference model initializes ARM64 X0-X5 from the host arguments,
    /// X6-X30 to zero, and SP to the top of the sandbox stack. Guest pointer
    /// arguments are virtual addresses into `memory`, never host pointers.
    pub fn execute(
        &self,
        arguments: [u64; 6],
        memory: &mut GuestMemory,
        max_steps: usize,
    ) -> Result<u64, TranslationError> {
        let budget = max_steps.min(MAX_EXECUTION_STEPS);
        if budget == 0 {
            return Err(TranslationError::StepBudgetExceeded { max_steps: budget });
        }
        let mut registers = [0u64; 31];
        registers[..6].copy_from_slice(&arguments);
        let mut sp = memory.stack_pointer();
        let mut nzcv = Nzcv::default();
        let mut pc = 0usize;

        for _ in 0..budget {
            let instruction =
                *self
                    .instructions
                    .get(pc)
                    .ok_or(TranslationError::InvalidBranchTarget {
                        target: (pc as i64) * 4,
                    })?;
            let next_pc = pc + 1;
            pc = match instruction {
                I::Add { rd, rn, rm } => {
                    let left = read_register(&registers, rn);
                    let right = read_register(&registers, rm);
                    write_register(&mut registers, rd, left.wrapping_add(right));
                    next_pc
                }
                I::AddShifted {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                } => {
                    let left = read_register(&registers, rn);
                    let right = shift_value(read_register(&registers, rm), shift, amount);
                    write_register(&mut registers, rd, left.wrapping_add(right));
                    next_pc
                }
                I::Sub { rd, rn, rm } => {
                    let left = read_register(&registers, rn);
                    let right = read_register(&registers, rm);
                    write_register(&mut registers, rd, left.wrapping_sub(right));
                    next_pc
                }
                I::SubShifted {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                } => {
                    let left = read_register(&registers, rn);
                    let right = shift_value(read_register(&registers, rm), shift, amount);
                    write_register(&mut registers, rd, left.wrapping_sub(right));
                    next_pc
                }
                I::AddImmediate { rd, rn, immediate } => {
                    let left = read_sp_register(&registers, sp, rn);
                    write_sp_register(&mut registers, &mut sp, rd, left.wrapping_add(immediate));
                    next_pc
                }
                I::SubImmediate { rd, rn, immediate } => {
                    let left = read_sp_register(&registers, sp, rn);
                    write_sp_register(&mut registers, &mut sp, rd, left.wrapping_sub(immediate));
                    next_pc
                }
                I::MovRegister { rd, rm } => {
                    let value = read_register(&registers, rm);
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::MovImmediate { rd, immediate } => {
                    write_register(&mut registers, rd, immediate);
                    next_pc
                }
                I::And {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                } => {
                    let right = shift_value(read_register(&registers, rm), shift, amount);
                    let left = read_zero_register(&registers, rn);
                    write_register(&mut registers, rd, left & right);
                    next_pc
                }
                I::Orr {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                } => {
                    let right = shift_value(read_register(&registers, rm), shift, amount);
                    let left = read_zero_register(&registers, rn);
                    write_register(&mut registers, rd, left | right);
                    next_pc
                }
                I::Eor {
                    rd,
                    rn,
                    rm,
                    shift,
                    amount,
                } => {
                    let right = shift_value(read_register(&registers, rm), shift, amount);
                    let left = read_zero_register(&registers, rn);
                    write_register(&mut registers, rd, left ^ right);
                    next_pc
                }
                I::Lsl { rd, rn, amount } => {
                    let value = read_register(&registers, rn).wrapping_shl(u32::from(amount));
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::LslVariable { rd, rn, rm } => {
                    let amount = (read_register(&registers, rm) & 63) as u32;
                    let value = read_register(&registers, rn).wrapping_shl(amount);
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::Lsr { rd, rn, amount } => {
                    let value = read_register(&registers, rn).wrapping_shr(u32::from(amount));
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::LsrVariable { rd, rn, rm } => {
                    let amount = (read_register(&registers, rm) & 63) as u32;
                    let value = read_register(&registers, rn).wrapping_shr(amount);
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::Asr { rd, rn, amount } => {
                    let value = ((read_register(&registers, rn) as i64) >> amount) as u64;
                    write_register(&mut registers, rd, value);
                    next_pc
                }
                I::CompareRegister { rn, rm } => {
                    nzcv = compare(
                        read_register(&registers, rn),
                        read_zero_register(&registers, rm),
                    );
                    next_pc
                }
                I::CompareImmediate { rn, immediate } => {
                    nzcv = compare(read_register(&registers, rn), immediate);
                    next_pc
                }
                I::Branch { displacement } => {
                    branch_target(pc, displacement, self.instructions.len())?
                }
                I::BranchCondition {
                    condition,
                    displacement,
                } => {
                    if condition_holds(nzcv, condition) {
                        branch_target(pc, displacement, self.instructions.len())?
                    } else {
                        next_pc
                    }
                }
                I::CompareBranch {
                    rt,
                    nonzero,
                    displacement,
                } => {
                    let is_nonzero = read_zero_register(&registers, rt) != 0;
                    if is_nonzero == nonzero {
                        branch_target(pc, displacement, self.instructions.len())?
                    } else {
                        next_pc
                    }
                }
                I::BranchLink { displacement } => {
                    write_register(&mut registers, 30, (next_pc as u64) * 4);
                    branch_target(pc, displacement, self.instructions.len())?
                }
                I::Load { rt, rn, offset } => {
                    let address = effective_address(&registers, sp, rn, offset)?;
                    let value = memory.read_u64(address)?;
                    write_register(&mut registers, rt, value);
                    next_pc
                }
                I::Store { rt, rn, offset } => {
                    let address = effective_address(&registers, sp, rn, offset)?;
                    memory.write_u64(address, read_zero_register(&registers, rt))?;
                    next_pc
                }
                I::LoadStoreIndexed {
                    rt,
                    rn,
                    offset,
                    load,
                    mode,
                } => {
                    let base = read_sp_register(&registers, sp, rn);
                    let indexed = add_signed(base, offset)?;
                    let address = match mode {
                        AddressMode::Offset => indexed,
                        AddressMode::PreIndex => {
                            write_sp_register(&mut registers, &mut sp, rn, indexed);
                            indexed
                        }
                        AddressMode::PostIndex => base,
                    };
                    if load {
                        let value = memory.read_u64(address)?;
                        write_register(&mut registers, rt, value);
                    } else {
                        memory.write_u64(address, read_zero_register(&registers, rt))?;
                    }
                    if mode == AddressMode::PostIndex {
                        write_sp_register(&mut registers, &mut sp, rn, indexed);
                    }
                    next_pc
                }
                I::LoadStorePair {
                    rt,
                    rt2,
                    rn,
                    offset,
                    load,
                    mode,
                } => {
                    let original_base = read_sp_register(&registers, sp, rn);
                    let indexed = add_signed(original_base, offset)?;
                    let address = match mode {
                        AddressMode::Offset => indexed,
                        AddressMode::PreIndex => {
                            write_sp_register(&mut registers, &mut sp, rn, indexed);
                            indexed
                        }
                        AddressMode::PostIndex => original_base,
                    };
                    let second_address = address
                        .checked_add(8)
                        .ok_or(TranslationError::MemoryOutOfBounds { address, width: 16 })?;
                    if load {
                        let first = memory.read_u64(address)?;
                        let second = memory.read_u64(second_address)?;
                        write_register(&mut registers, rt, first);
                        write_register(&mut registers, rt2, second);
                    } else {
                        let first = read_zero_register(&registers, rt);
                        let second = read_zero_register(&registers, rt2);
                        memory.read_u64(second_address)?;
                        memory.write_u64(address, first)?;
                        memory.write_u64(second_address, second)?;
                    }
                    if mode == AddressMode::PostIndex {
                        write_sp_register(&mut registers, &mut sp, rn, indexed);
                    }
                    next_pc
                }
                I::Return => {
                    let link = registers[30];
                    if link == 0 {
                        return Ok(registers[0]);
                    }
                    branch_target(pc, (link as i64) - (pc as i64) * 4, self.instructions.len())?
                }
            };
        }
        Err(TranslationError::StepBudgetExceeded { max_steps: budget })
    }
}

fn branch_displacement(instruction: I) -> Option<i64> {
    match instruction {
        I::Branch { displacement }
        | I::BranchCondition { displacement, .. }
        | I::CompareBranch { displacement, .. }
        | I::BranchLink { displacement } => Some(displacement),
        _ => None,
    }
}

fn validate_target(
    instruction_index: usize,
    displacement: i64,
    instruction_count: usize,
) -> Result<(), TranslationError> {
    let target = (instruction_index as i64)
        .checked_mul(4)
        .and_then(|pc| pc.checked_add(displacement))
        .ok_or(TranslationError::InvalidBranchTarget {
            target: displacement,
        })?;
    if target < 0 || target % 4 != 0 || target >= (instruction_count as i64) * 4 {
        return Err(TranslationError::InvalidBranchTarget { target });
    }
    Ok(())
}

fn branch_target(
    current_pc: usize,
    displacement: i64,
    instruction_count: usize,
) -> Result<usize, TranslationError> {
    validate_target(current_pc, displacement, instruction_count)?;
    let target = (current_pc as i64) * 4 + displacement;
    Ok((target / 4) as usize)
}

fn read_register(registers: &[u64; 31], register: u8) -> u64 {
    registers.get(usize::from(register)).copied().unwrap_or(0)
}

fn read_zero_register(registers: &[u64; 31], register: u8) -> u64 {
    if register == 31 {
        0
    } else {
        read_register(registers, register)
    }
}

fn read_sp_register(registers: &[u64; 31], sp: u64, register: u8) -> u64 {
    if register == 31 {
        sp
    } else {
        read_register(registers, register)
    }
}

fn write_register(registers: &mut [u64; 31], register: u8, value: u64) {
    if register < 31 {
        registers[usize::from(register)] = value;
    }
}

fn write_sp_register(registers: &mut [u64; 31], sp: &mut u64, register: u8, value: u64) {
    if register == 31 {
        *sp = value;
    } else {
        write_register(registers, register, value);
    }
}

fn shift_value(value: u64, shift: Shift, amount: u8) -> u64 {
    match shift {
        Shift::Lsl => value.wrapping_shl(u32::from(amount)),
        Shift::Lsr => value.wrapping_shr(u32::from(amount)),
        Shift::Asr => ((value as i64) >> amount) as u64,
    }
}

fn compare(left: u64, right: u64) -> Nzcv {
    let result = left.wrapping_sub(right);
    let sign = 1u64 << 63;
    Nzcv {
        n: result & sign != 0,
        z: result == 0,
        c: left >= right,
        v: (left ^ right) & (left ^ result) & sign != 0,
    }
}

fn condition_holds(flags: Nzcv, condition: Condition) -> bool {
    match condition {
        Condition::Eq => flags.z,
        Condition::Ne => !flags.z,
        Condition::Cs => flags.c,
        Condition::Cc => !flags.c,
        Condition::Lt => flags.n != flags.v,
        Condition::Le => flags.z || flags.n != flags.v,
        Condition::Gt => !flags.z && flags.n == flags.v,
        Condition::Ge => flags.n == flags.v,
    }
}

fn effective_address(
    registers: &[u64; 31],
    sp: u64,
    base_register: u8,
    offset: i64,
) -> Result<u64, TranslationError> {
    add_signed(read_sp_register(registers, sp, base_register), offset)
}

fn add_signed(base: u64, offset: i64) -> Result<u64, TranslationError> {
    if offset >= 0 {
        base.checked_add(offset as u64)
    } else {
        base.checked_sub(offset.unsigned_abs())
    }
    .ok_or(TranslationError::MemoryOutOfBounds {
        address: base,
        width: 8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(words: &[u32]) -> ExecutionPlan {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        ExecutionPlan::compile(&bytes).unwrap()
    }

    #[test]
    fn executes_iterative_fibonacci_with_conditional_and_unconditional_branches() {
        let function = plan(&[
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
        ]);
        for (n, expected) in [(0, 0), (1, 1), (2, 1), (5, 5), (10, 55), (20, 6765)] {
            assert_eq!(
                function
                    .execute([n, 0, 0, 0, 0, 0], &mut GuestMemory::new().unwrap(), 10_000)
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn executes_bounded_array_sum_with_post_index_loads() {
        let function = plan(&[
            0xd280_0003, // movz x3, #0
            0xd280_0025, // movz x5, #1
            0xb400_00a1, // cbz x1, +0x14
            0xf840_8402, // ldr x2, [x0], #8
            0x8b02_0063, // add x3, x3, x2
            0xcb05_0021, // sub x1, x1, x5
            0xb5ff_ffa1, // cbnz x1, -0x0c
            0xaa03_03e0, // mov x0, x3
            0xd65f_03c0, // ret
        ]);
        let mut memory = GuestMemory::new().unwrap();
        memory
            .map_region(
                0x1000,
                [1u64, 2, 3, 4]
                    .into_iter()
                    .flat_map(u64::to_le_bytes)
                    .collect(),
            )
            .unwrap();
        assert_eq!(
            function
                .execute([0x1000, 4, 0, 0, 0, 0], &mut memory, 100)
                .unwrap(),
            10
        );
        assert!(matches!(
            function.execute([0x2000, 1, 0, 0, 0, 0], &mut memory, 100),
            Err(TranslationError::MemoryOutOfBounds { .. })
        ));
    }

    #[test]
    fn executes_bitwise_variable_shifts_and_masks() {
        let function = plan(&[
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
        ]);
        fn reference_hash_mix(value: u64) -> u64 {
            let mut value = value ^ 0x9e37;
            value = value.wrapping_shl(13);
            value ^= 0x7feb;
            value = value.wrapping_shr(7);
            value & 0x00ff
        }
        for input in [0, 1, 42, 0xdead_beef, u64::MAX] {
            assert_eq!(
                function
                    .execute(
                        [input, 0, 0, 0, 0, 0],
                        &mut GuestMemory::new().unwrap(),
                        100
                    )
                    .unwrap(),
                reference_hash_mix(input)
            );
        }
    }

    #[test]
    fn executes_immediate_lsl_lsr_and_signed_asr() {
        let left = plan(&[0xd37f_f820, 0xd65f_03c0]); // lsl x0, x1, #1; ret
        let logical_right = plan(&[0xd341_fc20, 0xd65f_03c0]); // lsr x0, x1, #1; ret
        let arithmetic_right = plan(&[0x9341_fc20, 0xd65f_03c0]); // asr x0, x1, #1; ret
        assert_eq!(
            left.execute([0, 3, 0, 0, 0, 0], &mut GuestMemory::new().unwrap(), 10),
            Ok(6)
        );
        assert_eq!(
            logical_right.execute(
                [0, 0x8000_0000_0000_0000, 0, 0, 0, 0],
                &mut GuestMemory::new().unwrap(),
                10
            ),
            Ok(0x4000_0000_0000_0000)
        );
        assert_eq!(
            arithmetic_right.execute(
                [0, (-8i64) as u64, 0, 0, 0, 0],
                &mut GuestMemory::new().unwrap(),
                10
            ),
            Ok((-4i64) as u64)
        );
    }

    #[test]
    fn executes_and_orr_and_eor_register_operations() {
        let operations = [
            (0x8a02_0020, 0x08), // and x0, x1, x2
            (0xaa02_0020, 0x0e), // orr x0, x1, x2
            (0xca02_0020, 0x06), // eor x0, x1, x2
        ];
        for (word, expected) in operations {
            let function = plan(&[word, 0xd65f_03c0]);
            assert_eq!(
                function
                    .execute(
                        [0, 0x0a, 0x0c, 0, 0, 0],
                        &mut GuestMemory::new().unwrap(),
                        10
                    )
                    .unwrap(),
                expected
            );
        }
    }

    #[test]
    fn cmp_and_conditional_branches_cover_signed_and_equality_conditions() {
        let cases = [
            (0, 5, 5, true),
            (1, 5, 5, false),
            (11, (-2i64) as u64, 1, true),
            (13, (-2i64) as u64, 1, true),
            (12, 3, 1, true),
            (10, 3, 1, true),
            (11, 3, 1, false),
            (12, (-2i64) as u64, 1, false),
        ];
        for (condition, left, right, expected) in cases {
            let branch = 0x5400_0060 | condition;
            let function = plan(&[
                0xeb01_001f, // cmp x0, x1
                branch,      // b.<cond> +12
                0xd280_0000, // movz x0, #0
                0xd65f_03c0, // ret
                0xd280_0020, // movz x0, #1
                0xd65f_03c0, // ret
            ]);
            assert_eq!(
                function
                    .execute(
                        [left, right, 0, 0, 0, 0],
                        &mut GuestMemory::new().unwrap(),
                        20
                    )
                    .unwrap(),
                u64::from(expected),
                "condition code {condition:#x}, {left:#x} vs {right:#x}"
            );
        }
    }

    #[test]
    fn cmp_immediate_updates_flags_for_conditional_branches() {
        let function = plan(&[
            0xf100_041f, // cmp x0, #1
            0x5400_0060, // b.eq +12
            0xd280_0000, // movz x0, #0
            0xd65f_03c0, // ret
            0xd280_0020, // movz x0, #1
            0xd65f_03c0, // ret
        ]);
        assert_eq!(
            function
                .execute([1, 0, 0, 0, 0, 0], &mut GuestMemory::new().unwrap(), 20)
                .unwrap(),
            1
        );
        assert_eq!(
            function
                .execute([2, 0, 0, 0, 0, 0], &mut GuestMemory::new().unwrap(), 20)
                .unwrap(),
            0
        );
    }

    #[test]
    fn stack_pairs_preserve_link_register_around_bl() {
        let function = plan(&[
            0xa9bf_7bfd, // stp x29, x30, [sp, #-16]!
            0x9400_0003, // bl +12
            0xa8c1_7bfd, // ldp x29, x30, [sp], #16
            0xd65f_03c0, // ret
            0xd280_0540, // movz x0, #42
            0xd65f_03c0, // ret
        ]);
        assert_eq!(
            function
                .execute([0; 6], &mut GuestMemory::new().unwrap(), 100)
                .unwrap(),
            42
        );
    }

    #[test]
    fn immediate_load_store_and_memory_bounds_are_checked() {
        let function = plan(&[
            0xf940_0402, // ldr x2, [x0, #8]
            0xf900_0802, // str x2, [x0, #16]
            0xaa02_03e0, // mov x0, x2
            0xd65f_03c0, // ret
        ]);
        let mut memory = GuestMemory::new().unwrap();
        memory.map_zeroed(0x1000, 24).unwrap();
        memory.write_u64(0x1008, 42).unwrap();
        assert_eq!(
            function
                .execute([0x1000, 0, 0, 0, 0, 0], &mut memory, 100)
                .unwrap(),
            42
        );
        assert_eq!(memory.read_u64(0x1010), Ok(42));
    }

    #[test]
    fn enforces_branch_targets_and_step_budget() {
        let loop_forever = plan(&[0x1400_0000, 0xd65f_03c0]);
        assert_eq!(
            loop_forever.execute([0; 6], &mut GuestMemory::new().unwrap(), 10),
            Err(TranslationError::StepBudgetExceeded { max_steps: 10 })
        );
        assert!(matches!(
            ExecutionPlan::compile(
                &[0x17ff_fffe, 0xd65f_03c0]
                    .into_iter()
                    .flat_map(u32::to_le_bytes)
                    .collect::<Vec<_>>()
            ),
            Err(TranslationError::InvalidBranchTarget { .. })
        ));
    }
}
