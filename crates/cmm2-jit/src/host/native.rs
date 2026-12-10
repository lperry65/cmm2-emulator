//! The native-block runner: build the context from the machine, run one block's generated
//! code over it, put the context back and charge the block.
//!
//! A block that ends in a branch charges the cost of the outcome that happened. The generated
//! code says which in the context's `exit` word: [`EXIT_FELL`] when the block ran to its end or
//! a conditional branch did not branch, [`EXIT_BRANCHED`] when the branch was taken, and
//! [`EXIT_BAILED`] when the code left in front of an instruction it does not run and said how
//! many instructions it had finished. A bail leaves the machine exactly as it was in front of
//! that instruction, so the interpreter's own `step` runs it.

use super::emit::{EmitError, emit_block};
use super::pool::{CodePool, CodeRef, PoolError, Slot};
use crate::block::{BuiltBlock, Planned, terminator_cycles};
use crate::writer::Writer;
use cmm2_core::{BranchKind, BranchOperands, Cpu};
use std::time::Instant;

/// The generated code's whole world. It is the JIT's own `repr(C)` mirror of the machine state
/// a block can touch, not `BlockContext` itself: `BlockContext` has no fixed layout and holds
/// `bool`s, and the generated code needs byte offsets it can count on. The registers are
/// r0-r12, SP, LR and PC by number, the flags one word each holding 0 or 1. Then come the two
/// words the code answers with: how the block ended, and how many instructions a bail finished.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativeContext {
    pub(crate) regs: [u32; 16],
    pub(crate) n: u32,
    pub(crate) z: u32,
    pub(crate) c: u32,
    pub(crate) v: u32,
    pub(crate) exit: u32,
    pub(crate) done: u32,
}

/// The block ran to its end, or its conditional branch did not branch.
pub(super) const EXIT_FELL: u32 = 0;
/// The block's branch was taken; the pc word holds the target.
pub(super) const EXIT_BRANCHED: u32 = 1;
/// The block left in front of an instruction it does not run; `done` instructions were
/// finished and the pc word holds the address of the one left.
pub(super) const EXIT_BAILED: u32 = 2;

/// How a run of a block ended, for a caller that has more to do after a bail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exit {
    /// The whole block ran, and the machine is at the next instruction.
    Finished,
    /// The code left in front of an instruction it does not run, after `completed` of the
    /// block's instructions. The machine is as it was in front of that instruction and the
    /// interpreter's `step` runs it.
    Bailed { completed: usize },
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
    /// The block names `BX` or `BLX` register and the machine is in handler mode, where `BX`
    /// can be an exception return, so the block was not run.
    HandlerMode,
    /// The generated code left an exit word that is none of the three. The machine is as it
    /// was in front of the block.
    BadExit(u32),
    /// The generated code bailed after more instructions than the block holds. The machine is
    /// as it was in front of the block.
    BadDone(u32),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeError::Emit(error) => write!(f, "cannot emit: {error:?}"),
            NativeError::Pool(error) => write!(f, "executable memory: {error:?}"),
            NativeError::ItState(state) => write!(f, "inside an IT block (state {state:#04x})"),
            NativeError::HandlerMode => {
                write!(f, "in handler mode, and the block needs thread mode")
            }
            NativeError::BadExit(word) => write!(f, "generated code left the exit word {word}"),
            NativeError::BadDone(done) => write!(f, "generated code bailed after {done}"),
        }
    }
}

/// What the hand-off back to the machine needs to know of a block, and the guard of the
/// strategy needs to judge it: everything about a compiled block that is not its code. A plain
/// value: the strategy keeps it in its cache next to the pool's [`Slot`], and no address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BlockFacts {
    first_pc: u32,
    /// The address after the block's last instruction: where the machine goes when the block
    /// falls through.
    next_pc: u32,
    instructions: u64,
    /// What the block charges when it ends in [`EXIT_FELL`] and in [`EXIT_BRANCHED`].
    cycles_fell: u32,
    cycles_branched: u32,
    /// The cycles of the first `n` instructions, for `n` from 0 to the block's length: what a
    /// bail after `n` of them has used.
    cycles_before: Vec<u32>,
    needs_thread_mode: bool,
}

impl BlockFacts {
    /// How many instructions the block holds: the most it can run.
    pub(crate) fn instructions(&self) -> u64 {
        self.instructions
    }

    /// The most cycles the block can charge on any way out of it.
    pub(crate) fn max_cycles(&self) -> u32 {
        self.cycles_fell.max(self.cycles_branched)
    }

    /// Whether the block names `BX` or `BLX` register, and so refuses handler mode.
    pub(crate) fn needs_thread_mode(&self) -> bool {
        self.needs_thread_mode
    }
}

/// How long compiling a block took, split between the pool (the region, the seal and any
/// rotation) and the emitter that wrote the bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompileTime {
    pub(crate) pool: std::time::Duration,
    pub(crate) emit: std::time::Duration,
}

/// A block's code in the pool, with what the hand-off back to the machine needs.
pub(crate) struct NativeBlock<'p> {
    code: CodeRef<'p>,
    facts: BlockFacts,
    time: CompileTime,
}

/// The most bytes one instruction's code can take, with room to spare, for sizing the region.
pub(super) const BYTES_PER_INSTRUCTION: usize = 192;

/// The length in bytes of a native instruction of either family.
fn size_of(planned: &Planned) -> Option<u8> {
    match (planned.instr.operands(), planned.instr.branch_operands()) {
        (Some(d), _) => Some(d.size),
        (None, Some(b)) => Some(b.size),
        (None, None) => None,
    }
}

/// Emit `block` into a region of `pool` and seal it. Every instruction must be a native
/// data-processing form, and the last may be a branch; the first that is not is an error and
/// nothing is sealed.
///
/// Whether the block needs thread mode is read from its instructions here, whatever flag the
/// caller's block carries: a block that names `BX` or `BLX` register needs it.
pub(crate) fn compile<'p>(
    pool: &'p mut CodePool,
    block: &BuiltBlock,
) -> Result<NativeBlock<'p>, NativeError> {
    compile_with(pool, block, emit_block)
}

/// [`compile`] with the emitter as a parameter, so a test can seal code of its own.
pub(super) fn compile_with<'p>(
    pool: &'p mut CodePool,
    block: &BuiltBlock,
    emit: fn(&mut Writer<'_>, &BuiltBlock) -> Result<(), EmitError>,
) -> Result<NativeBlock<'p>, NativeError> {
    let first = block
        .instructions
        .first()
        .ok_or(NativeError::Emit(EmitError::NotNative { index: 0 }))?;
    let last = block.instructions.last().unwrap_or(first);
    let size = size_of(last).ok_or(NativeError::Emit(EmitError::NotNative {
        index: block.instructions.len() - 1,
    }))?;
    let bytes = BYTES_PER_INSTRUCTION * block.instructions.len() + 16;
    let started = Instant::now();
    let mut emitter = pool.begin(bytes).map_err(NativeError::Pool)?;
    let begun = Instant::now();
    emit(emitter.writer(), block).map_err(NativeError::Emit)?;
    let emitted = Instant::now();
    let code = emitter.seal().map_err(NativeError::Pool)?;
    let sealed = Instant::now();
    let ends_in_branch = last.instr.branch_operands().is_some();
    let terminator = last.instr.shape().op;
    let length = block.instructions.len();
    let facts = BlockFacts {
        first_pc: first.address,
        next_pc: last.address.wrapping_add(u32::from(size)),
        instructions: length as u64,
        cycles_fell: if ends_in_branch {
            block.cycles_before(length - 1) + terminator_cycles(terminator, false)
        } else {
            block.static_cycles
        },
        cycles_branched: if ends_in_branch {
            block.cycles_before(length - 1) + terminator_cycles(terminator, true)
        } else {
            block.static_cycles
        },
        cycles_before: (0..=length).map(|n| block.cycles_before(n)).collect(),
        needs_thread_mode: block.instructions.iter().any(|p| {
            matches!(
                p.instr.branch_operands(),
                Some(BranchOperands {
                    kind: BranchKind::Register { .. },
                    ..
                })
            )
        }),
    };
    Ok(NativeBlock {
        code,
        facts,
        time: CompileTime {
            pool: (begun - started) + (sealed - emitted),
            emit: emitted - begun,
        },
    })
}

impl NativeBlock<'_> {
    /// Test-only: whether the compiled block refuses handler mode.
    #[cfg(test)]
    pub(crate) fn needs_thread_mode(&self) -> bool {
        self.facts.needs_thread_mode
    }

    /// Test-only: the entry address, for a test that calls the code through its own
    /// trampoline.
    #[cfg(test)]
    pub(crate) fn entry_addr(&self) -> usize {
        self.code.addr()
    }

    /// The token to keep in place of the block's address.
    pub(crate) fn slot(&self) -> Slot {
        self.code.slot()
    }

    /// What the block is, without its code.
    pub(crate) fn facts(&self) -> &BlockFacts {
        &self.facts
    }

    /// How long it took to compile.
    pub(crate) fn compile_time(&self) -> CompileTime {
        self.time
    }

    /// Run the block on `cpu`; see [`run_code`].
    #[cfg(test)]
    pub(crate) fn run(&self, cpu: &mut Cpu) -> Result<Exit, NativeError> {
        run_code(&self.code, &self.facts, cpu)
    }
}

/// Run the block whose code is `code` and whose facts are `facts` on `cpu`, which must be at
/// the block's first instruction: take the machine's state, run the generated code over it,
/// and hand the state back with the instruction count and the cycle sum of what happened. A
/// block that bails hands back what it had finished and says so in the [`Exit`]; the caller
/// runs the next instruction on the interpreter.
///
/// Inside an IT block it runs nothing and returns `NativeError::ItState`, with the machine
/// untouched: the descriptors give the flags an instruction sets outside an IT block, and the
/// emitter skips nothing for a condition. A block that names `BX` or `BLX` register runs
/// nothing and returns `NativeError::HandlerMode` in handler mode, again with the machine
/// untouched: there a `BX` to a target whose bits 31:28 are all ones is an exception return,
/// which pops a frame and changes the mode, the stack bank, IPSR and the IT state, and no
/// generated code does that. The strategy's entry check refuses both too, each at every entry
/// because blocks are cached and mode and IT state are runtime state; the runner checks them
/// anyway because the cost is two reads and the answer a wrong machine, whoever calls it.
///
/// Every error it returns leaves the machine as it was in front of the block: `ItState` when
/// the machine is inside an IT block, `HandlerMode` as above, `BadExit` when the generated
/// code leaves an exit word that is none of the three the runner knows, and `BadDone` when
/// the generated code says it bailed after more instructions than the block holds. The last
/// two mean the emitter is wrong, and are values so the runner never panics on what generated
/// code wrote. `Emit` and `Pool` come from `compile`, not from here.
///
/// A `BX` or `BLX` to a target with bit 0 set leaves EPSR.T as it was, and the interpreter
/// would set it. On the chip the two agree, because T is set whenever code runs. This core
/// goes on running with T clear after a branch to an even address that the chip would fault
/// on, and from there a translated branch would leave T clear where the interpreter sets it,
/// so the strategy's entry check refuses a block while T is clear.
pub(crate) fn run_code(
    code: &CodeRef<'_>,
    facts: &BlockFacts,
    cpu: &mut Cpu,
) -> Result<Exit, NativeError> {
    let it_state = cpu.it_state();
    if it_state != 0 {
        return Err(NativeError::ItState(it_state));
    }
    if facts.needs_thread_mode && cpu.mask_state().handler_mode {
        return Err(NativeError::HandlerMode);
    }
    let mut state = cpu.block_enter();
    assert_eq!(
        state.pc, facts.first_pc,
        "the block was built for another pc"
    );
    let mut context = NativeContext {
        regs: [0; 16],
        n: u32::from(state.n),
        z: u32::from(state.z),
        c: u32::from(state.c),
        v: u32::from(state.v),
        exit: EXIT_FELL,
        done: 0,
    };
    context.regs[..13].copy_from_slice(&state.r);
    context.regs[13] = state.sp;
    context.regs[14] = state.lr;
    context.regs[15] = facts.next_pc;
    code.invoke(&mut context);
    state.r.copy_from_slice(&context.regs[..13]);
    state.sp = context.regs[13];
    state.lr = context.regs[14];
    state.pc = context.regs[15];
    state.n = context.n != 0;
    state.z = context.z != 0;
    state.c = context.c != 0;
    state.v = context.v != 0;
    let (instructions, cycles, exit) = match context.exit {
        EXIT_FELL => (facts.instructions, facts.cycles_fell, Exit::Finished),
        EXIT_BRANCHED => (facts.instructions, facts.cycles_branched, Exit::Finished),
        EXIT_BAILED => {
            let completed = context.done as usize;
            let cycles = *facts
                .cycles_before
                .get(completed)
                .ok_or(NativeError::BadDone(context.done))?;
            (u64::from(context.done), cycles, Exit::Bailed { completed })
        }
        other => return Err(NativeError::BadExit(other)),
    };
    cpu.block_exit(state, instructions, cycles);
    Ok(exit)
}

/// Compile `block` and run it once.
#[cfg(test)]
pub(crate) fn run_native_block(
    cpu: &mut Cpu,
    block: &BuiltBlock,
    pool: &mut CodePool,
) -> Result<Exit, NativeError> {
    compile(pool, block)?.run(cpu)
}

#[cfg(test)]
mod tests {
    use super::super::emit::{DONE, EXIT, FLAG_C, FLAG_N, FLAG_V, FLAG_Z};
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn the_context_lays_the_registers_and_flags_where_the_emitter_counts_on_them() {
        assert_eq!(offset_of!(NativeContext, regs), 0);
        assert_eq!(offset_of!(NativeContext, n), usize::from(FLAG_N));
        assert_eq!(offset_of!(NativeContext, z), usize::from(FLAG_Z));
        assert_eq!(offset_of!(NativeContext, c), usize::from(FLAG_C));
        assert_eq!(offset_of!(NativeContext, v), usize::from(FLAG_V));
        assert_eq!(offset_of!(NativeContext, exit), usize::from(EXIT));
        assert_eq!(offset_of!(NativeContext, done), usize::from(DONE));
        assert_eq!(std::mem::size_of::<NativeContext>(), 88);
    }
}
