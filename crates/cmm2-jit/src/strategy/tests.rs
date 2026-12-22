//! The refused-memory paths of the strategy, which no integration test can reach: the pool's
//! failure hooks are the crate's own.

use super::*;
use crate::host::pool::test_lock;
use cmm2_core::oracle::{Config, Lockstep};
use cmm2_core::{FLASH_BASE, Firmware, Irqs, MemoryMap, Stop};
use std::cell::RefCell;

const CODE: u32 = FLASH_BASE + 0x100;

/// movs r0,#0; adds r0,#1; cmp r0,#50; bne .-4; b .
const COUNT: [u16; 5] = [0x2000, 0x3001, 0x2832, 0xD1FC, 0xE7FE];

/// `blocks` pairs of `adds r0,#1; b next`, the last one branching back to the first.
fn chain(blocks: u32) -> Vec<u16> {
    let mut code = Vec::new();
    for block in 0..blocks {
        let at = 4 * block;
        let target = if block + 1 == blocks { 0 } else { at + 4 };
        let offset = (target as i32 - (at as i32 + 2 + 4)) >> 1;
        code.push(0x3001);
        code.push(0xE000 | (offset & 0x7FF) as u16);
    }
    code
}

fn firmware(code: &[u16]) -> Firmware {
    let mut words = vec![0u32; 64];
    words[0] = 0x2000_8000;
    words[1] = CODE | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    bytes.extend(code.iter().flat_map(|half| half.to_le_bytes()));
    Firmware::from_bytes(bytes).unwrap()
}

fn machine(firmware: &Firmware) -> Cpu {
    Cpu::new(firmware, MemoryMap::new(), Irqs::new()).unwrap()
}

/// The strategy behind a handle, so that it can be read after the run.
struct Shared(Rc<RefCell<Jit>>);

impl ExecutionStrategy for Shared {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault> {
        self.0.borrow_mut().run_block(cpu, budget, stop_at)
    }
}

/// Runs `instructions` of `code` against the interpreter, at 32 instructions a block, with no
/// difference, and gives back the strategy.
fn lockstep(code: &[u16], jit: Jit, instructions: u64) -> Rc<RefCell<Jit>> {
    let firmware = firmware(code);
    let jit = Rc::new(RefCell::new(jit));
    let mut pair = Lockstep::new(
        machine(&firmware),
        machine(&firmware),
        Shared(jit.clone()),
        Config {
            block: 32,
            ram_every: 100,
        },
    );
    let report = pair.run(instructions).expect("no difference");
    assert_eq!(report.stop, Stop::InstructionLimit);
    assert_eq!(report.instructions, instructions);
    jit
}

#[test]
fn a_host_that_refuses_the_pool_makes_the_strategy_the_interpreter_and_nothing_panics() {
    let _guard = test_lock();
    // A size no host maps: the first block that wants the pool finds none.
    let jit = lockstep(&COUNT, Jit::with_pool_bytes(usize::MAX), 120);
    let jit = jit.borrow();
    let counters = jit.counters();
    assert!(jit.is_interpreter());
    assert_eq!(counters.translations, 0, "{counters:?}");
    assert_eq!(counters.native_blocks, 0, "{counters:?}");
    // Every instruction of the run is a step, the first the one that found the pool refused.
    assert_eq!(counters.steps_stub, 120, "{counters:?}");
    assert_eq!(counters.steps(), 120, "{counters:?}");
    assert!(!jit.cached(CODE));
}

#[test]
fn the_strategy_after_a_refusal_matches_the_stub_instruction_for_instruction() {
    let _guard = test_lock();
    let firmware = firmware(&COUNT);
    let (mut stub_machine, mut jit_machine) = (machine(&firmware), machine(&firmware));
    let mut jit = Jit::with_pool_bytes(usize::MAX);
    for _ in 0..90 {
        assert_eq!(
            stub_machine.run_until_with(1, None, &mut crate::Stub),
            Stop::InstructionLimit
        );
        assert_eq!(
            jit_machine.run_until_with(1, None, &mut jit),
            Stop::InstructionLimit
        );
        assert_eq!(stub_machine.pc(), jit_machine.pc());
        assert_eq!(stub_machine.cycle_count(), jit_machine.cycle_count());
        assert_eq!(
            stub_machine.instruction_count(),
            jit_machine.instruction_count()
        );
        for register in 0..13 {
            assert_eq!(stub_machine.reg(register), jit_machine.reg(register));
        }
    }
}

#[test]
fn a_remap_the_host_refuses_when_the_pool_fills_turns_the_strategy_into_the_interpreter() {
    let _guard = test_lock();
    // Two pages: a third block needs a fresh mapping, and the host will not give one.
    let mut jit = Jit::with_pool_bytes(2 * 4096);
    let mut pool = CodePool::new(2 * 4096).unwrap();
    pool.force_next_mmap_failure();
    jit.pool = Some(pool);
    let jit = lockstep(&chain(6), jit, 200);
    let jit = jit.borrow();
    let counters = jit.counters();
    assert!(jit.is_interpreter(), "{counters:?}");
    assert_eq!(counters.translations, 2, "{counters:?}");
    assert!(counters.steps_stub > 150, "{counters:?}");
    // The cache was dropped with the pool, and nothing of it is left to name an old region.
    assert!(!jit.cached(CODE));
    assert!(counters.cache_flushes >= 1, "{counters:?}");
}

#[test]
fn a_protect_the_host_refuses_when_a_block_is_sealed_turns_the_strategy_into_the_interpreter() {
    let _guard = test_lock();
    let mut jit = Jit::with_pool_bytes(64 * 1024);
    let mut pool = CodePool::new(64 * 1024).unwrap();
    pool.force_next_protect_failure();
    jit.pool = Some(pool);
    let jit = lockstep(&COUNT, jit, 120);
    let jit = jit.borrow();
    let counters = jit.counters();
    assert!(jit.is_interpreter(), "{counters:?}");
    assert_eq!(counters.translations, 0, "{counters:?}");
    assert_eq!(counters.native_blocks, 0, "{counters:?}");
    assert_eq!(counters.steps_stub, 120, "{counters:?}");
}

#[test]
fn a_pool_that_works_runs_the_same_program_natively() {
    let _guard = test_lock();
    let jit = lockstep(&COUNT, Jit::new(), 120);
    let jit = jit.borrow();
    let counters = jit.counters();
    assert!(!jit.is_interpreter());
    assert!(counters.native_blocks > 20, "{counters:?}");
    assert_eq!(counters.steps_stub, 0, "{counters:?}");
}

/// Every entry the cache holds is in the index of its granules, and the index holds nothing else.
fn assert_index_matches_cache(jit: &Jit) {
    let mut indexed: Vec<(u32, u32)> = jit
        .index
        .iter()
        .flat_map(|(&granule, pcs)| pcs.iter().map(move |&pc| (pc, granule)))
        .collect();
    indexed.sort_unstable();
    let mut cached: Vec<(u32, u32)> = jit
        .cache
        .iter()
        .flat_map(|(&pc, entry)| entry.granules().map(move |granule| (pc, granule)))
        .collect();
    cached.sort_unstable();
    assert_eq!(indexed, cached);
}

#[test]
fn the_index_holds_the_cached_entries_and_no_others_after_rotations_and_drops() {
    let _guard = test_lock();
    // Twelve blocks in a pool of four pages: it rotates again and again.
    let jit = lockstep(&chain(12), Jit::with_pool_bytes(4 * 4096), 200);
    let jit = jit.borrow();
    assert!(jit.counters().pool_rotations > 1, "{:?}", jit.counters());
    assert!(!jit.cache.is_empty());
    assert_index_matches_cache(&jit);
}

#[test]
fn a_written_granule_leaves_nothing_of_its_blocks_in_the_index() {
    let _guard = test_lock();
    let firmware = firmware(&chain(3));
    let mut cpu = machine(&firmware);
    let mut jit = Jit::new();
    assert_eq!(
        cpu.run_until_with(30, None, &mut jit),
        Stop::InstructionLimit
    );
    assert_eq!(jit.cache.len(), 3);
    assert_index_matches_cache(&jit);
    cpu.memory().mark_code(0x2400_0000, 2);
    // A block from AXI SRAM stands in the index for the granule that is then written.
    let granule = 0x2400_0000;
    jit.cache
        .insert(granule, Cached::new(Entry::Interpret, granule, 2));
    jit.index.entry(granule).or_default().push(granule);
    cpu.memory().write16(granule, 0);
    assert_eq!(
        cpu.run_until_with(1, None, &mut jit),
        Stop::InstructionLimit
    );
    assert!(!jit.cache.contains_key(&granule));
    assert!(!jit.index.contains_key(&granule));
    assert_index_matches_cache(&jit);
}

#[test]
fn an_entry_over_two_granules_leaves_the_index_when_either_is_written() {
    let _guard = test_lock();
    let firmware = firmware(&chain(3));
    let mut cpu = machine(&firmware);
    let mut jit = Jit::new();
    assert_eq!(
        cpu.run_until_with(30, None, &mut jit),
        Stop::InstructionLimit
    );
    // Four bytes from 0x2400_00FE, two in each of two granules.
    let (pc, first, second) = (0x2400_00FE, 0x2400_0000, 0x2400_0100);
    for written in [pc, second] {
        jit.insert(&mut cpu, pc, 4, Entry::Interpret);
        assert_eq!(jit.index.get(&first), Some(&vec![pc]));
        assert_eq!(jit.index.get(&second), Some(&vec![pc]));
        cpu.memory().write16(written, 0);
        assert_eq!(
            cpu.run_until_with(1, None, &mut jit),
            Stop::InstructionLimit
        );
        assert!(!jit.cache.contains_key(&pc), "written at {written:#x}");
        assert!(!jit.index.contains_key(&first), "written at {written:#x}");
        assert!(!jit.index.contains_key(&second), "written at {written:#x}");
        assert_index_matches_cache(&jit);
        // A whole flush would empty the index too.
        assert_eq!(jit.counters().cache_flushes, 0);
    }
}
