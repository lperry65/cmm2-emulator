//! The x86-64 JIT's home: a crate of its own over the core's public API, with the interpreter
//! as the fallback on every host.
//!
//! On Linux x86-64 the crate translates. `host` owns one executable-memory pool whose pages are
//! writable or executable and never both, `writer` assembles bytes into a buffer with label
//! references that close to branch displacements, and `host::emit` writes x86-64 for the
//! data-processing instructions of the covered list and for the branch that ends a block. [`Jit`]
//! is the strategy that chooses blocks: it checks at every block entry that nothing timed or
//! interrupt-driven can fire inside the block, runs the block's generated code over the machine
//! from a cache of blocks it has built, and hands every other instruction, and every guarded
//! moment, back to the interpreter one `Cpu::step` at a time. Where the host refuses executable
//! memory, `Jit` is the interpreter, as [`Stub`] is. On every other host `Jit` and `Stub` are
//! the same thing, and [`available`] says so.
//! The exports written for the JIT are `Processor::set_itstate`,
//! `Processor::account_cycles`, `Processor::catch_up_counters`, the read-only
//! `Processor::mask_state`, which the harness compares, and the read-only
//! `Processor::code_writes`, which counts the writes to the flash. The strategy calls the third
//! through the core's block exit and the fifth through `Cpu::flash_writes`, and neither of the
//! first two.

use cmm2_core::{Cpu, ExecutionStrategy, Fault};

/// A strategy that translates nothing and hands every instruction back to the interpreter with
/// `Cpu::step`. [`Jit`] is the crate's strategy; this one is kept for the older tests and as the
/// baseline a run is compared against.
pub struct Stub;

impl ExecutionStrategy for Stub {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        cpu.step()
    }
}

/// Whether this build runs translated code: on Linux x86-64 it does, and everywhere else the
/// interpreter runs every instruction.
pub fn available() -> bool {
    host::TRANSLATES
}

const _: () = assert!(
    host::TRANSLATES == cfg!(all(target_os = "linux", target_arch = "x86_64")),
    "the JIT translates on Linux x86-64 and nowhere else"
);

mod counters;
mod host;
pub use counters::{Counters, GuardStops};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod guard;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod strategy;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use strategy::Jit;

/// Where there is no translator, the strategy is the interpreter, counted as the strategy that
/// stepped everything would count itself.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod portable;
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub use portable::Jit;
// The writer and the block builder are the translator's: on a host with no translator nothing
// uses them outside their own tests. The exemption is `not(test)`, so every test build still
// sees the full dead-code lint over them.
#[cfg_attr(not(test), allow(dead_code))]
mod block;
#[cfg_attr(not(test), allow(dead_code))]
mod writer;

#[cfg(test)]
mod tests {
    #[test]
    fn the_jit_is_available_on_linux_x86_64_and_nowhere_else() {
        assert_eq!(
            super::available(),
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
        );
    }
}
