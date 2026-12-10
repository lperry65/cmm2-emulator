//! The strategy: what runs each block of the guest's code, natively when it can and on the
//! interpreter when it cannot.
//!
//! Each call looks at the machine first. If any term of the entry guard (`guard`) says no, the
//! next instruction is one interpreter step. Otherwise the block at the pc comes from the cache,
//! or is built from `Cpu::plan_block` and compiled into the pool on the first visit, and runs
//! over the machine. A block never holds more instructions than the run has left to run, so no
//! native block spans a boundary the caller looks at; a longer block is stepped instead, because
//! the cache holds the one block a pc has, whatever budget happens to ask for it. A block that
//! ends in an instruction the generated code does not run is its covered part: the interpreter
//! steps the rest, one instruction, on the next call. A block that leaves in front of its own
//! branch (a `BX` to an address with bit 0 clear) is followed by one step of that branch.
//!
//! The cache is keyed by the guest address and holds no address of generated code: an entry
//! holds the pool's [`Slot`] for the block's region, what the guard needs to know of the block,
//! and the generation of the machine's memory it was built under. A change of generation drops
//! the whole cache, and so does a rotation of the pool, because the slots of the old mapping
//! name nothing in the new one. A flush only clears the table and never unmaps (`flush_cache`
//! is the one place the invalidation lives, for the 256-byte granule of a later stage to
//! replace). Blocks in the DTCM are never built: `plan_block` refuses them, because no counter
//! sees a store to that window.
//!
//! The pool is made when the first block needs it. If the host refuses memory, at that point or
//! later, the strategy is the interpreter for the rest of the run, with the cache dropped.

use std::collections::HashMap;
use std::rc::Rc;

use crate::block::{BLOCK_CAP, BlockEnd, BuiltBlock, Coverage, build};
use crate::counters::Counters;
use crate::guard::{self, BlockFacts as GuardBlock, MachineFacts, Refusal};
use crate::host::native::{BlockFacts, Exit, NativeError, compile, run_code};
use crate::host::pool::{CodePool, Slot};
use cmm2_core::{Cpu, ExecutionStrategy, Fault};

/// The pool's size. Pages are handed out a region at a time and cost memory only as they are
/// used, so a large mapping is cheap.
const POOL_BYTES: usize = 4 * 1024 * 1024;

/// What the cache holds for an address.
#[derive(Clone)]
enum Entry {
    /// The instruction at the address is the interpreter's.
    Interpret,
    /// A block in the pool.
    Native { slot: Slot, facts: Rc<BlockFacts> },
}

/// A cache entry and the generation of the machine's memory it was built under.
struct Cached {
    generation: u64,
    entry: Entry,
}

/// Why an instruction went to the interpreter, for the counters.
#[derive(Clone, Copy)]
enum Why {
    Uncovered,
    Budget,
    Guard(Refusal),
    Stub,
    Internal,
}

/// The execution strategy of this crate: a block translator over the interpreter, which stays
/// the fallback for every instruction and every moment the generated code does not take.
///
/// A `Jit` keeps blocks built from one machine's memory, keyed by address, so it belongs to one
/// `Cpu` for as long as it lives: run against another, it would run the first one's blocks.
pub struct Jit {
    pool: Option<CodePool>,
    pool_bytes: usize,
    /// The host refused memory: every instruction is the interpreter's from here on.
    refused: bool,
    cache: HashMap<u32, Cached>,
    /// The generation the cache was last judged against; `None` before the first block.
    generation: Option<u64>,
    counters: Counters,
}

impl Jit {
    /// A strategy with the pool at its usual size.
    pub fn new() -> Jit {
        Jit::with_pool_bytes(POOL_BYTES)
    }

    /// A strategy whose pool holds `bytes`, rounded up to whole pages. A small pool rotates
    /// often, which is how a test makes the pool fill; a size the host cannot map is the same
    /// as the host refusing memory.
    ///
    /// A region takes whole pages and is sized at 192 bytes an instruction and 16 over, so a
    /// block of 32 instructions asks for 6,160 bytes. A pool that cannot hold one region of the
    /// longest block it meets refuses it with `RegionTooLarge`, which turns the strategy into
    /// the interpreter for the rest of the run, and a pool that holds only one region rotates
    /// on every block.
    pub fn with_pool_bytes(bytes: usize) -> Jit {
        Jit {
            pool: None,
            pool_bytes: bytes,
            refused: false,
            cache: HashMap::new(),
            generation: None,
            counters: Counters::default(),
        }
    }

    /// What the strategy has done so far.
    pub fn counters(&self) -> Counters {
        self.counters
    }

    /// Whether a block, or the knowledge that the instruction is the interpreter's, is cached
    /// for the guest address `address`.
    pub fn cached(&self, address: u32) -> bool {
        self.cache.contains_key(&address)
    }

    /// Whether the host refused memory and the strategy is the interpreter now.
    pub fn is_interpreter(&self) -> bool {
        self.refused
    }

    /// Drops every cached block, and no mapping: old regions stay where they are until the pool
    /// fills. The one place the cache is invalidated, so that a finer rule can replace it.
    fn flush_cache(&mut self) {
        self.cache.clear();
        self.counters.cache_flushes += 1;
    }

    /// The host refused memory: stop translating for the rest of the run.
    fn refuse(&mut self) {
        self.refused = true;
        self.pool = None;
        self.flush_cache();
    }

    /// One interpreter step, counted against `why`.
    fn step(&mut self, cpu: &mut Cpu, why: Why) -> Option<Fault> {
        let counters = &mut self.counters;
        match why {
            Why::Uncovered => counters.steps_uncovered += 1,
            Why::Budget => counters.steps_budget += 1,
            Why::Stub => counters.steps_stub += 1,
            Why::Internal => counters.internal_errors += 1,
            Why::Guard(refusal) => match refusal {
                Refusal::StopAt => counters.guard.stop_at += 1,
                Refusal::ItState => counters.guard.it_state += 1,
                Refusal::Interrupt => counters.guard.interrupt += 1,
                Refusal::ThumbClear => counters.guard.thumb_clear += 1,
                Refusal::HandlerMode => counters.guard.handler_mode += 1,
                Refusal::SysTick => counters.guard.systick += 1,
                Refusal::Wake => counters.guard.wake += 1,
            },
        }
        cpu.step()
    }

    /// The cached entry for `pc`, built from the machine's memory when there is none.
    fn entry_for(&mut self, cpu: &mut Cpu, pc: u32, generation: u64) -> Result<Entry, Why> {
        match self.cache.get(&pc) {
            Some(cached) if cached.generation == generation => Ok(cached.entry.clone()),
            _ => self.translate(cpu, pc, generation),
        }
    }

    fn insert(&mut self, pc: u32, generation: u64, entry: Entry) -> Entry {
        let cached = Cached {
            generation,
            entry: entry.clone(),
        };
        self.cache.insert(pc, cached);
        entry
    }

    /// Plan, build and compile the block at `pc`. A fetch the plan refuses (a device window,
    /// unmapped space, the DTCM) caches nothing: the interpreter owns it.
    fn translate(&mut self, cpu: &mut Cpu, pc: u32, generation: u64) -> Result<Entry, Why> {
        let plan = cpu.plan_block(BLOCK_CAP);
        let Some(block) = build(&plan) else {
            return Err(Why::Uncovered);
        };
        let native = block
            .instructions
            .iter()
            .take_while(|planned| planned.coverage == Coverage::Covered)
            .count();
        if native == 0 {
            return Ok(self.insert(pc, generation, Entry::Interpret));
        }
        // The block ends in an instruction the generated code does not run: compile what comes
        // before it, and the next call finds the interpreter's instruction at its own address.
        let block = if native == block.instructions.len() {
            block
        } else {
            BuiltBlock {
                static_cycles: block.cycles_before(native),
                instructions: block.instructions[..native].to_vec(),
                end: BlockEnd::Cap,
                needs_thread_mode: false,
            }
        };
        if self.pool.is_none() {
            self.pool = CodePool::new(self.pool_bytes).ok();
        }
        let Some(pool) = self.pool.as_mut() else {
            self.refuse();
            return Err(Why::Stub);
        };
        let rotations = pool.rotations();
        let compiled = compile(pool, &block)
            .map(|native| (native.slot(), native.facts().clone(), native.compile_time()));
        let rotated = pool.rotations() - rotations;
        if rotated > 0 {
            // The slots of the old mapping name nothing in the new one.
            self.counters.pool_rotations += rotated as u64;
            self.flush_cache();
        }
        match compiled {
            Ok((slot, facts, time)) => {
                self.counters.translations += 1;
                self.counters.pool_time += time.pool;
                self.counters.emit_time += time.emit;
                let facts = Rc::new(facts);
                Ok(self.insert(pc, generation, Entry::Native { slot, facts }))
            }
            Err(NativeError::Pool(_)) => {
                self.refuse();
                Err(Why::Stub)
            }
            Err(_) => {
                // The builder covered an instruction the emitter does not take: nothing to run
                // here, and the same answer every time, so the cache remembers it.
                self.insert(pc, generation, Entry::Interpret);
                Err(Why::Internal)
            }
        }
    }
}

impl Default for Jit {
    fn default() -> Jit {
        Jit::new()
    }
}

/// The terms of the guard that read the machine alone.
fn machine_facts(cpu: &Cpu, stop_at: Option<u32>) -> MachineFacts {
    MachineFacts {
        stop_at: stop_at.is_some(),
        it_state: cpu.it_state(),
        irq_line_waiting: cpu.irq_line_waiting(),
        pending_exceptions: cpu.pending_exception_count(),
        sleeping: cpu.is_sleeping(),
        locked_up: cpu.is_locked_up(),
        thumb: cpu.epsr_t(),
    }
}

/// The terms that read a block against the machine.
fn block_facts(cpu: &Cpu, facts: &BlockFacts) -> GuardBlock {
    GuardBlock {
        needs_thread_mode: facts.needs_thread_mode(),
        handler_mode: cpu.mask_state().handler_mode,
        max_cycles: facts.max_cycles(),
        cycle_count: cpu.cycle_count(),
        systick_expiry: cpu.cycles_to_systick_expiry(),
        next_wake: cpu.next_wake(),
    }
}

impl ExecutionStrategy for Jit {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault> {
        if self.refused {
            return self.step(cpu, Why::Stub);
        }
        if let Some(refusal) = guard::machine_refusal(&machine_facts(cpu, stop_at)) {
            return self.step(cpu, Why::Guard(refusal));
        }
        let pc = cpu.pc();
        let generation = cpu.code_generation();
        if self.generation != Some(generation) {
            if self.generation.is_some() {
                self.flush_cache();
            }
            self.generation = Some(generation);
        }
        let entry = match self.entry_for(cpu, pc, generation) {
            Ok(entry) => entry,
            Err(why) => return self.step(cpu, why),
        };
        let Entry::Native { slot, facts } = entry else {
            return self.step(cpu, Why::Uncovered);
        };
        if facts.instructions() > budget {
            return self.step(cpu, Why::Budget);
        }
        if let Some(refusal) = guard::block_refusal(&block_facts(cpu, &facts)) {
            return self.step(cpu, Why::Guard(refusal));
        }
        let result = match self.pool.as_ref().and_then(|pool| pool.checkout(slot)) {
            Some(code) => run_code(&code, &facts, cpu),
            None => {
                // A slot of a mapping the pool no longer holds. The cache is dropped when the
                // pool rotates, so nothing but a bug leaves one here. It is a miss all the same:
                // the entry goes, this instruction is one step, and the next visit builds the
                // block again.
                self.cache.remove(&pc);
                return self.step(cpu, Why::Internal);
            }
        };
        match result {
            Ok(Exit::Finished) => {
                self.counters.native_blocks += 1;
                self.counters.native_instructions += facts.instructions();
                None
            }
            Ok(Exit::Bailed { completed }) => {
                self.counters.native_blocks += 1;
                self.counters.native_instructions += completed as u64;
                self.counters.steps_bail += 1;
                cpu.step()
            }
            Err(NativeError::ItState(_)) => self.step(cpu, Why::Guard(Refusal::ItState)),
            Err(NativeError::HandlerMode) => self.step(cpu, Why::Guard(Refusal::HandlerMode)),
            Err(_) => self.step(cpu, Why::Internal),
        }
    }
}

#[cfg(test)]
mod tests;
