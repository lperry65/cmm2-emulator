//! The branch legs of the sweep: every covered branch encoding in a one-instruction native
//! block against one interpreter `step` on an identical machine, over every flag pre-state and
//! the register values a target or a test turns on; the chains of data-processing forms that
//! end in each branch form; the machine in handler mode; the Thumb bit through the lockstep
//! harness; and the BLX immediate encoding, which this chip does not have.
//!
//! A `BX` or `BLX` register whose target has bit 0 clear does not run natively: the block
//! bails in front of it and the interpreter's own `step` runs it, so the native machine here
//! does exactly that, and the comparison is made after. Every outcome is read two ways, from
//! the cycle count and from the pc, so a conditional branch that is taken and one that is not
//! cannot be told apart by a wrong cost alone.

use super::super::native::{Exit, NativeBlock};
use super::*;
use crate::block::BlockEnd;
use branch_rows::BRANCH_ROWS;
use cmm2_core::{BranchKind, BranchOperands};
use std::cell::Cell;
use std::rc::Rc;

/// Branch targets for `BX` and `BLX`: both values of bit 0 over addresses in flash and RAM,
/// the extremes, and the values whose bits 31:28 are all ones, which are an exception return
/// in handler mode and an ordinary address in thread mode.
const TARGETS: [u32; 16] = [
    0x0800_1235,
    0x0800_1234,
    0x0800_0001,
    0,
    1,
    0x2400_0101,
    0x2400_0100,
    0xF000_0001,
    0xF000_0000,
    0xFFFF_FFFF,
    0xFFFF_FFFE,
    0xEFFF_FFFF,
    0xEFFF_FFFE,
    0x8000_0000,
    0x7FFF_FFFF,
    0xFFFF_FFF9,
];

/// What `CBZ` and `CBNZ` test: zero, and what is not, at the edges of a word.
const TESTED: [u32; 6] = [0, 1, 0x8000_0000, 0xFFFF_FFFF, 0x100, 0xFFFF_FF00];

/// The cases for one described branch: every flag pre-state, with the register it reads taking
/// the values it turns on.
pub(super) fn branch_cases(b: &BranchOperands) -> Vec<Case> {
    let sets: Vec<Vec<(u8, u32)>> = match b.kind {
        BranchKind::Register { rm, .. } => TARGETS.iter().map(|t| vec![(rm, *t)]).collect(),
        BranchKind::CompareZero { rn, .. } => TESTED.iter().map(|v| vec![(rn, *v)]).collect(),
        _ => vec![vec![]],
    };
    let mut out = Vec::new();
    for set in sets {
        for flags in 0..16 {
            out.push(Case {
                set: set.clone(),
                flags,
            });
        }
    }
    out
}

/// What a run of branch rows met.
#[derive(Default)]
pub(super) struct Met {
    /// (condition, flags, taken) of every conditional branch.
    pub(super) conditions: BTreeSet<(String, u8, bool)>,
    /// How often a compare-and-branch went and did not.
    pub(super) compare: [usize; 2],
    /// How often a register branch ran natively and bailed.
    pub(super) register: [usize; 2],
    pub(super) states: usize,
    /// The seeds of Q and GE with the flag pre-states they were met with.
    pub(super) seeds: BTreeSet<(u32, u8)>,
}

/// The descriptor of the one instruction at `pc`, and the block of it.
pub(super) fn branch_block(cpu: &mut Cpu, pc: u32) -> (BuiltBlock, BranchOperands) {
    let block = one_instruction_block(cpu, pc);
    assert_eq!(block.instructions.len(), 1, "pc {pc:#x}");
    assert_eq!(
        block.instructions[0].coverage,
        Coverage::Covered,
        "pc {pc:#x}"
    );
    assert_eq!(block.end, BlockEnd::Branch, "pc {pc:#x}");
    let described = block.instructions[0]
        .instr
        .branch_operands()
        .unwrap_or_else(|| panic!("pc {pc:#x} is not a described branch"));
    (block, described)
}

/// Run the native block on `cpu` and, when it bailed, the interpreter's step for the
/// instruction it left. Returns the exit.
fn run_and_finish(code: &NativeBlock<'_>, cpu: &mut Cpu) -> Exit {
    let exit = code.run(cpu).expect("a branch block runs");
    if let Exit::Bailed { .. } = exit {
        assert_eq!(
            cpu.step(),
            None,
            "the interpreter's step of the left branch"
        );
    }
    exit
}

/// Run every case of one branch row on the pair.
pub(super) fn run_branch_row(pair: &mut Pair, index: usize, met: &mut Met) {
    let pc = BRANCH_START + SLOT * index as u32;
    let row = BRANCH_ROWS[index];
    let (block, d) = branch_block(&mut pair.native, pc);
    let text = block.instructions[0].instr.to_string();
    let native_block = compile(&mut pair.pool, &block)
        .unwrap_or_else(|e| panic!("row {row:#x} ({text}) did not compile: {e:?}"));
    for (n, case) in branch_cases(&d).into_iter().enumerate() {
        let before = state_for(&case, pc);
        let seed = seed_for(n);
        met.seeds.insert((seed, case.flags));
        seed_both(&mut pair.interpreter, &mut pair.native, seed);
        set_state(&mut pair.interpreter, &before);
        set_state(&mut pair.native, &before);
        let cycles = pair.interpreter.cycle_count();
        assert_eq!(pair.interpreter.step(), None, "row {row:#x} ({text})");
        let billed = pair.interpreter.cycle_count() - cycles;
        let went = state_of(&mut pair.interpreter).regs[15] != pc + u32::from(d.size);
        let exit = run_and_finish(&native_block, &mut pair.native);
        let bails = match d.kind {
            BranchKind::Register { rm, .. } => before.regs[usize::from(rm)] & 1 == 0,
            _ => false,
        };
        assert_eq!(
            exit,
            if bails {
                Exit::Bailed { completed: 0 }
            } else {
                Exit::Finished
            },
            "row {row:#x} ({text}) from {before:x?}: the exit"
        );
        if let Err(difference) = agree(&mut pair.interpreter, &mut pair.native) {
            panic!(
                "row {row:#x} ({text}) from {before:x?}:\n    {difference}\n    \
                 described {d:?}"
            );
        }
        check_apsr(
            &mut pair.interpreter,
            &mut pair.native,
            seed,
            &format!("row {row:#x} ({text})"),
        );
        met.states += 1;
        match d.kind {
            BranchKind::Conditional { cond, .. } => {
                // Read from the cost, not the pc: a branch whose target is the next
                // instruction goes nowhere and is still taken.
                let taken = billed == 3;
                assert_eq!(billed, if taken { 3 } else { 1 }, "row {row:#x} ({text})");
                met.conditions
                    .insert((format!("{cond:?}"), case.flags, taken));
            }
            BranchKind::CompareZero { .. } => met.compare[usize::from(went)] += 1,
            BranchKind::Register { .. } => met.register[usize::from(!bails)] += 1,
            _ => {}
        }
    }
}

#[test]
fn every_covered_branch_encoding_runs_natively_as_the_interpreter_runs_it() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut met = Met::default();
    for index in 0..BRANCH_ROWS.len() {
        run_branch_row(&mut pair, index, &mut met);
    }
    eprintln!(
        "branch sweep: {} rows, {} states",
        BRANCH_ROWS.len(),
        met.states
    );
    assert!(met.states > 6000, "only {} states", met.states);
    // Both outcomes of every condition, each from a pre-state that decides it.
    let names: BTreeSet<&String> = met.conditions.iter().map(|(c, _, _)| c).collect();
    assert_eq!(names.len(), 14);
    for name in names {
        for taken in [true, false] {
            let flags: BTreeSet<u8> = met
                .conditions
                .iter()
                .filter(|(c, _, t)| c == name && *t == taken)
                .map(|(_, f, _)| *f)
                .collect();
            assert!(
                !flags.is_empty(),
                "{name}: no pre-state with taken = {taken}"
            );
        }
        // Each condition decides each pre-state one way only.
        let all: BTreeSet<u8> = met
            .conditions
            .iter()
            .filter(|(c, _, _)| c == name)
            .map(|(_, f, _)| *f)
            .collect();
        assert_eq!(all.len(), 16, "{name}: every pre-state is met");
        assert_eq!(
            met.conditions.iter().filter(|(c, _, _)| c == name).count(),
            16,
            "{name}: one outcome for each pre-state"
        );
    }
    assert!(met.compare.iter().all(|n| *n > 100), "{:?}", met.compare);
    assert!(met.register.iter().all(|n| *n > 100), "{:?}", met.register);
    assert_eq!(
        met.seeds.len(),
        SEEDS.len() * 16,
        "every Q and GE seed meets every flag pre-state"
    );
}

/// The registers of a chain ending in a branch, set to the edges, and the flags.
fn chain_case(rng: &mut Lcg, pc: u32) -> State {
    let mut set = Vec::new();
    for reg in 0..15u8 {
        if reg != 13 {
            let value = match rng.next() % 3 {
                0 => EDGES[rng.next() as usize % EDGES.len()],
                1 => TARGETS[rng.next() as usize % TARGETS.len()],
                _ => rng.next() as u32 ^ (rng.next() as u32) << 20,
            };
            set.push((reg, value));
        }
    }
    state_for(
        &Case {
            set,
            flags: (rng.next() % 16) as u8,
        },
        pc,
    )
}

#[test]
fn a_run_of_data_forms_ending_in_each_branch_form_leaves_what_the_same_steps_leave() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut rng = Lcg(0xC4A1_5EED);
    let chains = branch_chains();
    let mut exits = [0usize; 2];
    for (index, chain) in chains.iter().enumerate() {
        let pc = BRANCH_CHAIN_START + CHAIN_SLOT * index as u32;
        let mut at = state_of(&mut pair.native);
        at.regs[15] = pc;
        set_state(&mut pair.native, &at);
        let plan = pair.native.plan_block(chain.len());
        let block = build_with(&plan, 32).expect("a chain builds");
        assert_eq!(block.instructions.len(), chain.len(), "chain {index}");
        assert_eq!(block.end, BlockEnd::Branch, "chain {index}");
        assert!(
            block
                .instructions
                .iter()
                .all(|p| p.coverage == Coverage::Covered),
            "chain {index}"
        );
        let native_block = compile(&mut pair.pool, &block).expect("a chain compiles");
        for _ in 0..8 {
            let before = chain_case(&mut rng, pc);
            set_state(&mut pair.interpreter, &before);
            set_state(&mut pair.native, &before);
            for _ in 0..chain.len() {
                assert_eq!(pair.interpreter.step(), None, "chain {index}");
            }
            let exit = run_and_finish(&native_block, &mut pair.native);
            exits[usize::from(exit == Exit::Finished)] += 1;
            if let Err(difference) = agree(&mut pair.interpreter, &mut pair.native) {
                panic!("chain {index} {chain:x?} from {before:x?}:\n    {difference}");
            }
        }
    }
    assert!(
        exits.iter().all(|n| *n > 50),
        "bailed and finished: {exits:?}"
    );
}

/// A strategy that runs the leading covered instructions of each block, a branch included, as
/// one native block, and hands the rest back to the interpreter one step at a time. A block
/// that bails or is refused hands its next instruction to the interpreter.
struct NativeBranches {
    pool: CodePool,
    native_instructions: Rc<Cell<u64>>,
    bails: Rc<Cell<u64>>,
}

impl ExecutionStrategy for NativeBranches {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        let cap = budget.min(32) as usize;
        let plan = cpu.plan_block(cap);
        let Some(block) = build_with(&plan, cap) else {
            return cpu.step();
        };
        let native = block
            .instructions
            .iter()
            .take_while(|p| p.coverage == Coverage::Covered)
            .count();
        if native == 0 {
            return cpu.step();
        }
        let block = if native == block.instructions.len() {
            block
        } else {
            BuiltBlock {
                instructions: block.instructions[..native].to_vec(),
                end: BlockEnd::Cap,
                static_cycles: native as u32,
                needs_thread_mode: false,
            }
        };
        match run_native_block(cpu, &block, &mut self.pool) {
            Ok(Exit::Finished) => {
                self.native_instructions
                    .set(self.native_instructions.get() + native as u64);
                None
            }
            Ok(Exit::Bailed { completed }) => {
                self.native_instructions
                    .set(self.native_instructions.get() + completed as u64);
                self.bails.set(self.bails.get() + 1);
                cpu.step()
            }
            Err(NativeError::HandlerMode) => cpu.step(),
            Err(other) => panic!("a native block: {other}"),
        }
    }
}

#[test]
fn the_thumb_bit_after_every_register_branch_is_the_interpreters_in_every_xpsr_bit() {
    // The program is eight hops. Each loads a register with the address of the next segment,
    // with bit 0 clear or set, and branches with BX or BLX. The core has no view of EPSR.T (it
    // reads as zero through `mrs`), but the harness compares the whole xPSR at every block,
    // so a branch to an even address that left T alone shows at once. This core runs on with
    // T clear after such a branch, where the chip would fault, so each even hop is followed
    // by an `ldr pc` of an odd address, which the interpreter runs and which sets T again:
    // translated code branches only with T set, as it does in every run of real code.
    const PROGRAM: [u16; 56] = [
        0xF240, 0x100A, 0xF6C0, 0x0000, 0x4700, 0xF8DF, 0xF054, 0xF240, 0x1119, 0xF6C0, 0x0100,
        0x4708, 0xF240, 0x1222, 0xF6C0, 0x0200, 0x4790, 0xF8DF, 0xF040, 0xF240, 0x1331, 0xF6C0,
        0x0300, 0x4798, 0xF240, 0x1E3A, 0xF6C0, 0x0E00, 0x4770, 0xF8DF, 0xF02C, 0xF240, 0x1E49,
        0xF6C0, 0x0E00, 0x47F0, 0xF240, 0x1C52, 0xF6C0, 0x0C00, 0x47E0, 0xF8DF, 0xF018, 0xF240,
        0x0501, 0xF2CF, 0x0500, 0x4728, 0x010F, 0x0800, 0x0127, 0x0800, 0x013F, 0x0800, 0x0157,
        0x0800,
    ];
    let _guard = pool::test_lock();
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(PROGRAM.iter().flat_map(|h| h.to_le_bytes()));
    let firmware = Firmware::from_bytes(bytes).unwrap();
    let native_instructions = Rc::new(Cell::new(0));
    let bails = Rc::new(Cell::new(0));
    let strategy = NativeBranches {
        pool: CodePool::new(1 << 16).unwrap(),
        native_instructions: native_instructions.clone(),
        bails: bails.clone(),
    };
    let mut lockstep = Lockstep::new(
        machine(&firmware),
        machine(&firmware),
        strategy,
        Config {
            block: 32,
            ram_every: 1,
        },
    );
    let report = lockstep.run(28).expect("no difference");
    assert_eq!(report.stop, Stop::InstructionLimit);
    assert_eq!(report.instructions, 28);
    // Eight hops of two moves and a branch, and four `ldr pc`. Four hops go to even addresses
    // and bail in front of the branch; the other four, the last of them to a target with bits
    // 31:28 set, run whole.
    assert_eq!(bails.get(), 4, "the even targets bail");
    assert_eq!(native_instructions.get(), 4 * 2 + 4 * 3);
    assert_eq!(lockstep.jit().reg(14), lockstep.interpreter().reg(14));
}
