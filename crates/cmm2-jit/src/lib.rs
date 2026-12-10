//! The x86-64 JIT's home: a crate of its own over the core's public API, with the interpreter
//! as the fallback on every host.
//!
//! M0 built no code generator and mapped no executable memory. This build adds the machinery a
//! translator emits into: on Linux x86-64, `host` owns one fixed executable-memory pool whose
//! pages are writable or executable and never both, and `writer` assembles bytes into a buffer
//! with label references that close to branch displacements. On top of that it emits x86-64 for
//! the data-processing instructions of the covered list and for the branch that ends a block,
//! and can run one such block over a machine. No strategy chooses blocks yet, so the library
//! still translates nothing in a real run: `available()` is false on every host, and `Stub`
//! still hands every instruction back to the interpreter. The bytes that run are the
//! emitter's, under its tests and the encoding sweep, and the hand-written snippets of the
//! self-tests and the pool tests.
//! The exports written for the JIT are `Processor::set_itstate`,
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

mod host;
// Outside its own tests the writer is used by the pool and the host self-tests, and the
// pool's first user outside its own tests is slice D's emitter and its sweep (plan 9.3);
// the first shipping user is slice E's strategy, which has not landed yet, so the
// production build carries both unused by design. The exemption is `not(test)`: every test
// build still sees the full dead-code lint over the writer.
#[cfg_attr(not(test), allow(dead_code))]
mod writer;
// The block builder's first user is slice D's emitter and slice E's strategy, neither of
// which has landed; unit-tested here, unused in the production build by design. As for
// `writer`, the exemption is `not(test)`, so test builds keep the full dead-code lint.
#[cfg_attr(not(test), allow(dead_code))]
mod block;

#[cfg(test)]
mod tests {
    #[test]
    fn the_jit_reports_that_it_has_no_translator() {
        assert!(!super::available());
    }
}
