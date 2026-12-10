//! The native-block runner: build the context from the machine, run one block's generated
//! code over it, put the context back and charge the block.

use super::emit::{EmitError, emit_block};
use super::pool::{CodePool, CodeRef, PoolError};
use crate::block::BuiltBlock;
use cmm2_core::Cpu;

/// The generated code's whole world. It is the JIT's own `repr(C)` mirror of the machine state
/// a data-processing block can touch, not `BlockContext` itself: `BlockContext` has no fixed
/// layout and holds `bool`s, and the generated code needs byte offsets it can count on. The
/// registers are r0-r12, SP, LR and PC by number, the flags one word each holding 0 or 1.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeContext {
    pub(crate) regs: [u32; 16],
    pub(crate) n: u32,
    pub(crate) z: u32,
    pub(crate) c: u32,
    pub(crate) v: u32,
}

/// Why a block could not become native code.
#[derive(Debug)]
pub(crate) enum NativeError {
    /// The block holds something the emitter does not translate.
    Emit(EmitError),
    /// The pool could not take or seal the region: refused memory is the interpreter's cue.
    Pool(PoolError),
    /// The machine is inside an IT block, so the block was not run.
    ItState(u8),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeError::Emit(error) => write!(f, "cannot emit: {error:?}"),
            NativeError::Pool(error) => write!(f, "executable memory: {error:?}"),
            NativeError::ItState(state) => write!(f, "inside an IT block (state {state:#04x})"),
        }
    }
}

/// A block's code in the pool, with what the hand-off back to the machine needs.
pub(crate) struct NativeBlock<'p> {
    code: CodeRef<'p>,
    first_pc: u32,
    next_pc: u32,
    instructions: u64,
    cycles: u32,
}

/// The most bytes one instruction's code can take, with room to spare, for sizing the region.
pub(super) const BYTES_PER_INSTRUCTION: usize = 192;

/// Emit `block` into a region of `pool` and seal it. Every instruction must be a native
/// data-processing form; the first that is not is an error and nothing is sealed.
pub(crate) fn compile<'p>(
    pool: &'p mut CodePool,
    block: &BuiltBlock,
) -> Result<NativeBlock<'p>, NativeError> {
    let first = block
        .instructions
        .first()
        .ok_or(NativeError::Emit(EmitError::NotNative { index: 0 }))?;
    let last = block.instructions.last().unwrap_or(first);
    let size = last
        .instr
        .operands()
        .ok_or(NativeError::Emit(EmitError::NotNative {
            index: block.instructions.len() - 1,
        }))?
        .size;
    let bytes = BYTES_PER_INSTRUCTION * block.instructions.len() + 16;
    let mut emitter = pool.begin(bytes).map_err(NativeError::Pool)?;
    emit_block(emitter.writer(), block).map_err(NativeError::Emit)?;
    let code = emitter.seal().map_err(NativeError::Pool)?;
    Ok(NativeBlock {
        code,
        first_pc: first.address,
        next_pc: last.address.wrapping_add(u32::from(size)),
        instructions: block.instructions.len() as u64,
        cycles: block.static_cycles,
    })
}

impl NativeBlock<'_> {
    /// Test-only: the entry address, for a test that calls the code through its own
    /// trampoline.
    #[cfg(test)]
    pub(crate) fn entry_addr(&self) -> usize {
        self.code.addr()
    }

    /// Run the block on `cpu`, which must be at the block's first instruction: take the
    /// machine's state, run the generated code over it, and hand the state back with the
    /// block's instruction count and cycle sum.
    ///
    /// Inside an IT block it runs nothing and returns `NativeError::ItState`, with the machine
    /// untouched: the descriptors give the flags an instruction sets outside an IT block, and
    /// the emitter skips nothing for a condition. The strategy's entry guard will refuse an
    /// open IT block too; the runner checks it anyway because the cost is one read and the
    /// answer a wrong result in the flags, whoever calls it.
    pub(crate) fn run(&self, cpu: &mut Cpu) -> Result<(), NativeError> {
        let it_state = cpu.it_state();
        if it_state != 0 {
            return Err(NativeError::ItState(it_state));
        }
        let mut state = cpu.block_enter();
        assert_eq!(
            state.pc, self.first_pc,
            "the block was built for another pc"
        );
        let mut context = NativeContext {
            regs: [0; 16],
            n: u32::from(state.n),
            z: u32::from(state.z),
            c: u32::from(state.c),
            v: u32::from(state.v),
        };
        context.regs[..13].copy_from_slice(&state.r);
        context.regs[13] = state.sp;
        context.regs[14] = state.lr;
        self.code.invoke(&mut context);
        state.r.copy_from_slice(&context.regs[..13]);
        state.sp = context.regs[13];
        state.lr = context.regs[14];
        state.pc = self.next_pc;
        state.n = context.n != 0;
        state.z = context.z != 0;
        state.c = context.c != 0;
        state.v = context.v != 0;
        cpu.block_exit(state, self.instructions, self.cycles);
        Ok(())
    }
}

/// Compile `block` and run it once.
pub(crate) fn run_native_block(
    cpu: &mut Cpu,
    block: &BuiltBlock,
    pool: &mut CodePool,
) -> Result<(), NativeError> {
    compile(pool, block)?.run(cpu)
}

#[cfg(test)]
mod tests {
    use super::super::emit::{FLAG_C, FLAG_N, FLAG_V, FLAG_Z};
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn the_context_lays_the_registers_and_flags_where_the_emitter_counts_on_them() {
        assert_eq!(offset_of!(NativeContext, regs), 0);
        assert_eq!(offset_of!(NativeContext, n), usize::from(FLAG_N));
        assert_eq!(offset_of!(NativeContext, z), usize::from(FLAG_Z));
        assert_eq!(offset_of!(NativeContext, c), usize::from(FLAG_C));
        assert_eq!(offset_of!(NativeContext, v), usize::from(FLAG_V));
        assert_eq!(std::mem::size_of::<NativeContext>(), 80);
    }
}
