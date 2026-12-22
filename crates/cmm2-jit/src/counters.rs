//! What the strategy counts, for a caller that wants to know how much ran natively and why the
//! rest did not. Plain values, read through [`crate::Jit::counters`]; counting costs an add.

use std::time::Duration;

/// The terms of the entry guard, in the order the guard asks them. A guard that fails costs one
/// interpreter step, and the step is counted against the first term that failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuardStops {
    /// The run set `stop_at`: a native block must not run past it.
    pub stop_at: u64,
    /// The machine was inside an IT block.
    pub it_state: u64,
    /// An interrupt line was waiting, an exception was pended, the core was asleep or it was
    /// locked up.
    pub interrupt: u64,
    /// EPSR.T was clear.
    pub thumb_clear: u64,
    /// The block names `BX` or `BLX` register and the machine was in handler mode.
    pub handler_mode: u64,
    /// The block's cycles would reach the SysTick counter's next expiry.
    pub systick: u64,
    /// The block's cycles would reach the next device wake.
    pub wake: u64,
}

impl GuardStops {
    /// All of them.
    pub fn total(&self) -> u64 {
        self.stop_at
            + self.it_state
            + self.interrupt
            + self.thumb_clear
            + self.handler_mode
            + self.systick
            + self.wake
    }
}

/// What a strategy has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// Blocks built, emitted and sealed.
    pub translations: u64,
    /// Native blocks run, to their end or to a bail.
    pub native_blocks: u64,
    /// Guest instructions the native blocks ran.
    pub native_instructions: u64,
    /// Interpreter steps because the entry guard refused, by the term that refused.
    pub guard: GuardStops,
    /// Interpreter steps because the instruction is not on the covered list, or because the
    /// fetch was refused (a device window, unmapped space or the DTCM).
    pub steps_uncovered: u64,
    /// Interpreter steps for the instruction a native block left in front of, because its
    /// branch target was not one the generated code takes.
    pub steps_bail: u64,
    /// Interpreter steps because the block was longer than what the run had left to run.
    pub steps_budget: u64,
    /// Interpreter steps after the executable memory was refused: the strategy is the
    /// interpreter for the rest of the run.
    pub steps_stub: u64,
    /// Blocks the runner or the code itself refused or got wrong, each followed by one
    /// interpreter step. Nothing but a bug raises it.
    pub internal_errors: u64,
    /// Times the whole cache was dropped.
    pub cache_flushes: u64,
    /// Written granules the strategy acted on by dropping the blocks built from them.
    pub granule_changes: u64,
    /// Cached blocks dropped for a written granule.
    pub blocks_dropped: u64,
    /// Times the pool took a fresh mapping because the old one was full.
    pub pool_rotations: u64,
    /// Time in the pool: taking a region, sealing it, rotating.
    pub pool_time: Duration,
    /// Time in the emitter: writing the bytes.
    pub emit_time: Duration,
}

impl Counters {
    /// All the interpreter steps, whatever the reason.
    pub fn steps(&self) -> u64 {
        self.guard.total()
            + self.steps_uncovered
            + self.steps_bail
            + self.steps_budget
            + self.steps_stub
            + self.internal_errors
    }
}
