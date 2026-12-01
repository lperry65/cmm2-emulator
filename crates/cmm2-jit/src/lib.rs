//! The x86-64 JIT's home: a crate of its own over the core's public API, with the interpreter
//! as the fallback on every host.
//!
//! M0 builds no code generator and maps no executable memory. The only strategy here is a stub
//! that hands every instruction back to the interpreter, which lets the seam in `Cpu` and the
//! lockstep harness in `cmm2_core::oracle` be built and proved before any translated code
//! exists. The exports written for the JIT are `Processor::set_itstate`,
//! `Processor::account_cycles`, `Processor::catch_up_counters` and the read-only
//! `Processor::mask_state`, which the harness compares. This build calls none of the first
//! three: the stub hands every instruction back with `Cpu::step`.

use cmm2_core::{Cpu, ExecutionStrategy, Fault};

/// The JIT's strategy for this build: it translates nothing, and hands every instruction back
/// to the interpreter with `Cpu::step`.
pub struct Stub;

impl ExecutionStrategy for Stub {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        cpu.step()
    }
}

/// Whether this build runs translated code. It does not on any host yet: M0 has no code
/// generator, so the interpreter runs everywhere until the first one lands.
pub fn available() -> bool {
    host::TRANSLATES
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod host {
    /// The one host the translator will target, and it is not written yet.
    pub const TRANSLATES: bool = false;
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod host {
    /// Translated code will run on Linux x86-64 only, and this is not that host.
    pub const TRANSLATES: bool = false;
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_jit_reports_that_it_has_no_translator() {
        assert!(!super::available());
    }
}
