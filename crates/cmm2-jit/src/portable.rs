//! The strategy where there is no translator: every instruction is the interpreter's.

use crate::counters::Counters;
use cmm2_core::{Cpu, ExecutionStrategy, Fault};

/// The strategy of a host with no translator. It steps every instruction and counts them as the
/// translating strategy counts the steps it takes after the host refuses memory.
#[derive(Default)]
pub struct Jit {
    counters: Counters,
}

impl Jit {
    pub fn new() -> Jit {
        Jit::default()
    }

    /// There is no pool here: the size is ignored.
    pub fn with_pool_bytes(_bytes: usize) -> Jit {
        Jit::default()
    }

    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Nothing is ever cached.
    pub fn cached(&self, _address: u32) -> bool {
        false
    }

    /// Always: there is no translator.
    pub fn is_interpreter(&self) -> bool {
        true
    }
}

impl ExecutionStrategy for Jit {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        self.counters.steps_stub += 1;
        cpu.step()
    }
}
