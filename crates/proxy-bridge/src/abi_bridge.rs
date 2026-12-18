//! System V AMD64 entry stubs for safely interpreted ARM64 execution plans.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;

use translation_core::{ExecutableCode, ExecutionPlan, GuestMemory, MAX_EXECUTION_STEPS};

use crate::native_bridge::set_last_error;

thread_local! {
    static ACTIVE_MEMORY: RefCell<Option<GuestMemory>> = const { RefCell::new(None) };
}

/// The first eight AAPCS64 integer argument registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Aapcs64Registers(pub [u64; 8]);

/// The six integer argument registers in the System V AMD64 ABI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemVArguments(pub [u64; 6]);

impl From<SystemVArguments> for Aapcs64Registers {
    fn from(arguments: SystemVArguments) -> Self {
        let mut registers = [0; 8];
        registers[..6].copy_from_slice(&arguments.0);
        Self(registers)
    }
}

/// Run a NativeBridge trampoline with a temporary virtual guest-memory map.
///
/// The memory is restored to the caller after the function returns, including
/// stores performed by the guest. The override is thread-local and cannot be
/// nested.
pub fn with_guest_memory<R>(
    memory: GuestMemory,
    callback: impl FnOnce() -> R,
) -> Result<(R, GuestMemory), &'static str> {
    let previous = ACTIVE_MEMORY.with(|active| active.replace(Some(memory)));
    if let Some(previous) = previous {
        ACTIVE_MEMORY.with(|active| active.replace(Some(previous)));
        return Err("guest-memory scopes cannot be nested");
    }
    let scope = MemoryScope;
    let result = callback();
    let memory = ACTIVE_MEMORY.with(|active| active.replace(None));
    std::mem::forget(scope);
    memory
        .map(|memory| (result, memory))
        .ok_or("guest-memory scope was unexpectedly cleared")
}

struct MemoryScope;

impl Drop for MemoryScope {
    fn drop(&mut self) {
        ACTIVE_MEMORY.with(|active| {
            active.replace(None);
        });
    }
}

/// Create a W^X System V stub for one immutable interpreter plan.
///
/// The returned plan Arc must be retained for at least as long as the
/// executable code. The bridge keeps both for process lifetime.
pub fn create_trampoline(
    plan: Arc<ExecutionPlan>,
) -> io::Result<(ExecutableCode, Arc<ExecutionPlan>)> {
    #[cfg(target_arch = "x86_64")]
    {
        let mut code = Vec::with_capacity(96);
        emit_sub_rsp(&mut code, 56);

        // Save the incoming SysV arguments in a local array. This also keeps
        // the stack 16-byte aligned at the subsequent CALL instruction.
        for (register, displacement) in [(7, 0), (6, 8), (2, 16), (1, 24), (8, 32), (9, 40)] {
            emit_store_rsp(&mut code, register, displacement);
        }

        // dispatch(plan, &guest_arguments)
        emit_mov_imm64(&mut code, 7, Arc::as_ptr(&plan) as u64);
        emit_lea_rsp(&mut code, 6);
        emit_mov_imm64(&mut code, 0, dispatch as *const () as usize as u64);
        code.extend_from_slice(&[0xff, 0xd0]); // call rax
        code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x38]); // add rsp, 56
        code.push(0xc3); // ret

        let executable = ExecutableCode::from_code(&code)?;
        Ok((executable, plan))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = plan;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the NativeBridge trampoline currently requires x86_64",
        ))
    }
}

#[cfg(target_arch = "x86_64")]
fn emit_sub_rsp(code: &mut Vec<u8>, amount: u8) {
    code.extend_from_slice(&[0x48, 0x83, 0xec, amount]);
}

#[cfg(target_arch = "x86_64")]
fn emit_store_rsp(code: &mut Vec<u8>, source: u8, displacement: u8) {
    code.push(if source >= 8 { 0x4c } else { 0x48 });
    code.push(0x89);
    code.push(0x44 | ((source & 7) << 3));
    code.push(0x24);
    code.push(displacement);
}

#[cfg(target_arch = "x86_64")]
fn emit_mov_imm64(code: &mut Vec<u8>, register: u8, value: u64) {
    code.push(if register >= 8 { 0x49 } else { 0x48 });
    code.push(0xb8 + (register & 7));
    code.extend_from_slice(&value.to_le_bytes());
}

#[cfg(target_arch = "x86_64")]
fn emit_lea_rsp(code: &mut Vec<u8>, destination: u8) {
    code.push(if destination >= 8 { 0x4c } else { 0x48 });
    code.push(0x8d);
    code.push(0x04 | ((destination & 7) << 3));
    code.push(0x24);
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" fn dispatch(plan: *const ExecutionPlan, arguments: *const [u64; 6]) -> u64 {
    if plan.is_null() || arguments.is_null() {
        set_last_error("execution trampoline received a null internal argument");
        return 0;
    }
    // SAFETY: the generated stub embeds an Arc-owned plan pointer and passes
    // a pointer to its live 48-byte stack argument array for this call.
    let plan = unsafe { &*plan };
    // SAFETY: the generated stub allocates and initializes all six u64 slots
    // before calling this function, and the pointer is valid for this call.
    let arguments = unsafe { *arguments };
    let result = ACTIVE_MEMORY.with(|active| {
        let mut active = active.borrow_mut();
        if let Some(memory) = active.as_mut() {
            plan.execute(arguments, memory, MAX_EXECUTION_STEPS)
        } else {
            let mut memory = match GuestMemory::new() {
                Ok(memory) => memory,
                Err(error) => return Err(error),
            };
            plan.execute(arguments, &mut memory, MAX_EXECUTION_STEPS)
        }
    });
    match result {
        Ok(value) => {
            set_last_error("no error");
            value
        }
        Err(error) => {
            set_last_error(format!("execution: {error}"));
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_six_system_v_arguments_to_aapcs64_x0_through_x5() {
        let mapped = Aapcs64Registers::from(SystemVArguments([10, 20, 30, 40, 50, 60]));
        assert_eq!(mapped.0, [10, 20, 30, 40, 50, 60, 0, 0]);
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn generated_entry_preserves_six_sysv_arguments() {
        let code = [0x8b05_0000u32, 0xd65f_03c0]; // add x0, x0, x5; ret
        let bytes: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
        let plan = Arc::new(ExecutionPlan::compile(&bytes).unwrap());
        let (executable, _plan) = create_trampoline(plan).unwrap();
        let function: extern "C" fn(u64, u64, u64, u64, u64, u64) -> u64 = unsafe {
            // SAFETY: the generated stub accepts six u64 System V arguments,
            // passes their saved values to the interpreter, and returns u64.
            std::mem::transmute(executable.as_ptr())
        };
        assert_eq!(function(1, 2, 3, 4, 5, 6), 7);
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn generated_entry_uses_only_registered_guest_memory() {
        let code = [0xf940_0020u32, 0xd65f_03c0]; // ldr x0, [x1]; ret
        let bytes: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
        let plan = Arc::new(ExecutionPlan::compile(&bytes).unwrap());
        let (executable, _plan) = create_trampoline(plan).unwrap();
        let function: extern "C" fn(u64, u64, u64, u64, u64, u64) -> u64 = unsafe {
            // SAFETY: the generated stub and compiled plan use this exact
            // six-argument System V signature.
            std::mem::transmute(executable.as_ptr())
        };
        let mut memory = GuestMemory::new().unwrap();
        memory
            .map_region(0x1000, 42u64.to_le_bytes().to_vec())
            .unwrap();
        let (result, _memory) =
            with_guest_memory(memory, || function(0, 0x1000, 0, 0, 0, 0)).unwrap();
        assert_eq!(result, 42);
    }
}
