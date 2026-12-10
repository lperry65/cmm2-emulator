//! The encoding sweep: one instruction in a one-instruction native block against one
//! interpreter `step` on an identical machine, for every encoding in `rows`, over every
//! flag pre-state and the operand values that sit on the edges of the operation. The two
//! machines must agree on every register, the flags, the program counter, the IT state, the
//! mask state, the instruction count and the cycle count. Q and the GE bits are seeded before
//! each state and read back through `mrs` after it, and must be as seeded, in the rows leg and
//! in the 16-bit leg (`sixteen`), after every state in both; the rows leg meets every seed with
//! every flag pre-state. They are the only parts of the xPSR those legs read besides the flags
//! (there is no public read of the whole word), and the lockstep program in `blocks` compares
//! all of it.
//!
//! The interpreter is the oracle: what it does is the specification, flags included. One pair
//! of machines serves the whole sweep, because a machine costs half a second to build in a
//! debug build; each state is put on both with `block_exit` and compared with `block_enter`.
//!
//! The same machines serve the other tests, each in its own file: `forms` shows the rows reach
//! every form of the covered list; `blocks` runs blocks of several instructions chosen from
//! the rows, whose flags and registers flow from one instruction to the next, and the lockstep
//! harness with native blocks as its strategy, which sees every xPSR bit and not only the
//! flags; `branches` does for the branch forms what this file does for the data-processing
//! ones, with the outcome of each branch, the bail of a `BX` or `BLX` to an even address, the
//! handler mode and the Thumb bit; `controls` shows the comparison does see a difference, that
//! emitted code touches only its context, and that what the emitter and the runner must refuse
//! is refused.

use super::emit::EmitError;
use super::native::{NativeError, compile, run_native_block};
use super::pool::{self, CodePool};
use crate::block::{BlockEnd, BuiltBlock, Coverage, build_with};
use cmm2_core::oracle::{Config, Lockstep};
use cmm2_core::{
    CarryOut, Cpu, DataOp, DataOperands, ExecutionStrategy, FLASH_BASE, Fault, Firmware, Irqs,
    MemoryMap, Operand, ShiftKind, Stop,
};
use std::collections::BTreeSet;

mod branch_rows;
mod rows;
use branch_rows::BRANCH_ROWS;
use rows::ROWS;

const CODE: u32 = FLASH_BASE + 0x100;
const SP: u32 = 0x2000_8000;
/// Bytes between one row's first instruction and the next row's.
const SLOT: u32 = 8;
/// Bytes between one chain's first instruction and the next chain's.
const CHAIN_SLOT: u32 = 0x80;
const CHAINS: usize = 240;
const CHAIN_START: u32 = CODE + SLOT * ROWS.len() as u32;
/// The branch rows follow the chains, one slot each, and then come the chains that end in a
/// branch, one for each branch row, and `svc #0` and its handler.
const BRANCH_START: u32 = CHAIN_START + CHAIN_SLOT * CHAINS as u32;
const BRANCH_CHAIN_START: u32 = BRANCH_START + SLOT * BRANCH_ROWS.len() as u32;
const SVC_AT: u32 = BRANCH_CHAIN_START + CHAIN_SLOT * BRANCH_ROWS.len() as u32;
const HANDLER: u32 = SVC_AT + SLOT;

fn halfwords(row: u32) -> Vec<u16> {
    if row > 0xFFFF {
        vec![(row >> 16) as u16, row as u16]
    } else {
        vec![row as u16]
    }
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
}

/// The rows chosen for each chain, in order.
fn chains() -> Vec<Vec<u32>> {
    let mut rng = Lcg(0xC0FF_EE11);
    (0..CHAINS)
        .map(|_| {
            let length = 2 + (rng.next() % 11) as usize;
            (0..length)
                .map(|_| ROWS[rng.next() as usize % ROWS.len()])
                .collect()
        })
        .collect()
}

/// The chains that end in a branch: for each branch row, a run of the data rows and then
/// the branch.
fn branch_chains() -> Vec<Vec<u32>> {
    let mut rng = Lcg(0xB4A7_C4A1);
    BRANCH_ROWS
        .iter()
        .map(|branch| {
            let length = 1 + (rng.next() % 8) as usize;
            let mut chain: Vec<u32> = (0..length)
                .map(|_| ROWS[rng.next() as usize % ROWS.len()])
                .collect();
            chain.push(*branch);
            chain
        })
        .collect()
}

/// A vector table (the SVC vector at the handler), every row in its slot, then every chain in
/// its slot, then the branch rows and their chains, `svc #0` and the handler. Each slot is
/// padded with `b .`.
fn image() -> Firmware {
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    words[11] = HANDLER | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let mut place = |code: Vec<u16>, slot: u32| {
        let mut slot_bytes: Vec<u8> = code.iter().flat_map(|h| h.to_le_bytes()).collect();
        assert!(slot_bytes.len() < slot as usize);
        slot_bytes.resize(slot as usize, 0);
        for pair in slot_bytes[code.len() * 2..].chunks_mut(2) {
            pair.copy_from_slice(&0xE7FEu16.to_le_bytes());
        }
        bytes.extend(slot_bytes);
    };
    for row in ROWS {
        place(halfwords(row), SLOT);
    }
    for chain in chains() {
        place(chain.into_iter().flat_map(halfwords).collect(), CHAIN_SLOT);
    }
    for row in BRANCH_ROWS {
        place(halfwords(row), SLOT);
    }
    for chain in branch_chains() {
        place(chain.into_iter().flat_map(halfwords).collect(), CHAIN_SLOT);
    }
    place(vec![0xDF00], SLOT); // svc #0
    place(vec![], SLOT); // the handler: b .
    Firmware::from_bytes(bytes).unwrap()
}

fn machine(firmware: &Firmware) -> Cpu {
    Cpu::new(firmware, MemoryMap::new(), Irqs::new()).unwrap()
}

/// The machine's state: r0-r12, sp, lr, pc, then N Z C V.
#[derive(Clone, Copy, PartialEq, Debug)]
struct State {
    regs: [u32; 16],
    flags: [bool; 4],
}

fn state_of(cpu: &mut Cpu) -> State {
    let context = cpu.block_enter();
    let mut regs = [0; 16];
    regs[..13].copy_from_slice(&context.r);
    regs[13] = context.sp;
    regs[14] = context.lr;
    regs[15] = context.pc;
    State {
        regs,
        flags: [context.n, context.z, context.c, context.v],
    }
}

fn set_state(cpu: &mut Cpu, state: &State) {
    let mut context = cpu.block_enter();
    context.r.copy_from_slice(&state.regs[..13]);
    context.sp = state.regs[13];
    context.lr = state.regs[14];
    context.pc = state.regs[15];
    [context.n, context.z, context.c, context.v] = state.flags;
    cpu.block_exit(context, 0, 0);
}

/// What the two machines must agree on besides the registers and flags.
fn side_facts(cpu: &Cpu) -> (u64, u64, u8, String) {
    (
        cpu.cycle_count(),
        cpu.instruction_count(),
        cpu.it_state(),
        format!("{:?}", cpu.mask_state()),
    )
}

/// Hold the native machine to the interpreter's, or say how it differs.
fn agree(interpreter: &mut Cpu, native: &mut Cpu) -> Result<(), String> {
    let (a, b) = (state_of(interpreter), state_of(native));
    if a != b {
        return Err(format!("interpreter {a:x?}\n    native      {b:x?}"));
    }
    let (a, b) = (side_facts(interpreter), side_facts(native));
    if a != b {
        return Err(format!("counts and modes: interpreter {a:?}, native {b:?}"));
    }
    Ok(())
}

const EDGES: [u32; 9] = [
    0,
    1,
    0x7FFF_FFFF,
    0x8000_0000,
    0x8000_0001,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
    0x1234_5678,
    0xA5A5_A5A5,
];

/// Shift amounts as register values: the low byte is what counts, so the high bytes are
/// there to show that. 0, 1, 16, 31, 32, 33, 48 (16 and 48 are multiples of 16 and not of
/// 32), the next multiples of 32 and their neighbours, 255.
const AMOUNTS: [u32; 19] = [
    0,
    1,
    2,
    16,
    31,
    32,
    33,
    48,
    63,
    64,
    65,
    96,
    127,
    128,
    255,
    0x100,
    0x120,
    0x1FF,
    0xFFFF_FF21,
];

/// One state to try: the registers to set and the flags (bit 3 N, 2 Z, 1 C, 0 V).
struct Case {
    set: Vec<(u8, u32)>,
    flags: u8,
}

/// The cases for one described instruction: every flag pre-state, with the operand registers
/// taking the edge values the operation turns on.
fn cases(d: &DataOperands) -> Vec<Case> {
    let mut operands: Vec<Vec<(u8, u32)>> = Vec::new();
    match d.operand {
        Operand::None => operands.push(vec![]),
        Operand::Imm { value, .. } => match (d.op, d.rn, d.rd) {
            (DataOp::Movt, _, Some(rd)) => {
                operands.extend(EDGES.iter().map(|v| vec![(rd, *v)]));
            }
            (_, Some(rn), _) => {
                let near = [
                    value,
                    value.wrapping_add(1),
                    value.wrapping_sub(1),
                    value.wrapping_neg(),
                    !value,
                ];
                operands.extend(EDGES.iter().chain(&near).map(|v| vec![(rn, *v)]));
            }
            _ => operands.push(vec![]),
        },
        Operand::Reg { rm, .. } => match d.rn {
            Some(rn) => {
                for a in EDGES {
                    for b in EDGES {
                        operands.push(vec![(rn, a), (rm, b)]);
                    }
                }
            }
            None => operands.extend(EDGES.iter().map(|v| vec![(rm, *v)])),
        },
        Operand::ShiftedByReg { value, amount, .. } => {
            for v in EDGES {
                for a in AMOUNTS {
                    operands.push(vec![(value, v), (amount, a)]);
                }
            }
        }
    }
    let mut out = Vec::new();
    for set in operands {
        for flags in 0..16 {
            out.push(Case {
                set: set.clone(),
                flags,
            });
        }
    }
    out
}

/// A state with distinct words in every register, then the case's registers and flags.
fn state_for(case: &Case, pc: u32) -> State {
    let mut regs = [0u32; 16];
    for (i, r) in regs.iter_mut().enumerate() {
        *r = 0x0BAD_0000 | (i as u32) << 8 | 0xA5;
    }
    regs[13] = SP;
    regs[15] = pc;
    for (reg, value) in &case.set {
        regs[usize::from(*reg)] = *value;
    }
    State {
        regs,
        flags: [
            case.flags & 8 != 0,
            case.flags & 4 != 0,
            case.flags & 2 != 0,
            case.flags & 1 != 0,
        ],
    }
}

fn one_instruction_block(cpu: &mut Cpu, pc: u32) -> BuiltBlock {
    let mut at = state_of(cpu);
    at.regs[15] = pc;
    set_state(cpu, &at);
    let plan = cpu.plan_block(1);
    build_with(&plan, 1).expect("one instruction fetched")
}

struct Pair {
    interpreter: Cpu,
    native: Cpu,
    pool: CodePool,
}

fn pair() -> Pair {
    let firmware = image();
    let mut pair = Pair {
        interpreter: machine(&firmware),
        native: machine(&firmware),
        pool: CodePool::new(1 << 20).expect("a pool"),
    };
    // msr apsr_nzcvqg, r12; mrs r12, apsr
    let programs: Vec<u8> = [0xF38Cu16, 0x8C00, 0xF3EF, 0x8C00]
        .iter()
        .flat_map(|h| h.to_le_bytes())
        .collect();
    for cpu in [&mut pair.interpreter, &mut pair.native] {
        cpu.memory().load(APSR_PROGRAM, &programs).unwrap();
    }
    pair
}

/// Where the two instructions that write and read the APSR are, in RAM on both machines. The
/// core has no public read of the whole xPSR, so Q and GE are set and read through the
/// interpreter's own `msr` and `mrs`, which is how a program sees them.
const APSR_PROGRAM: u32 = 0x2400_1000;
/// Q, and the four GE bits.
const Q_AND_GE: u32 = 0x080F_0000;
/// The Q and GE values the sweep cycles through: none, all, Q alone, two of the GE bits.
const SEEDS: [u32; 4] = [0, Q_AND_GE, 0x0800_0000, 0x0005_0000];

/// Run the instruction at `pc` on `cpu` with every register as it is.
fn step_at(cpu: &mut Cpu, pc: u32) {
    let mut context = cpu.block_enter();
    context.pc = pc;
    cpu.block_exit(context, 0, 0);
    assert_eq!(cpu.step(), None);
}

/// Set Q and GE to `bits` (r12 is used and left changed).
fn seed_apsr(cpu: &mut Cpu, bits: u32) {
    let mut context = cpu.block_enter();
    context.r[12] = bits;
    cpu.block_exit(context, 0, 0);
    step_at(cpu, APSR_PROGRAM);
}

/// The APSR as `mrs` reads it (r12 is used and left changed).
fn read_apsr(cpu: &mut Cpu) -> u32 {
    step_at(cpu, APSR_PROGRAM + 4);
    cpu.reg(12)
}

/// Whether `after` differs from `before` in any register or flag. The pc always moves.
fn changed(before: &State, after: &State) -> bool {
    before.regs[..15] != after.regs[..15] || before.flags != after.flags
}

/// Seed Q and GE on both machines before a state.
fn seed_both(interpreter: &mut Cpu, native: &mut Cpu, seed: u32) {
    seed_apsr(interpreter, seed);
    seed_apsr(native, seed);
}

/// After a state: the APSR, as `mrs` reads it, is the same on both machines, and Q and GE,
/// which no covered instruction writes, are as seeded.
fn check_apsr(interpreter: &mut Cpu, native: &mut Cpu, seed: u32, what: &str) {
    let (a, b) = (read_apsr(interpreter), read_apsr(native));
    assert_eq!(a, b, "{what}: the APSR differs");
    assert_eq!(a & Q_AND_GE, seed, "{what}: Q and GE were disturbed");
}

/// The seed for the `n`th case of a row, whose flag pre-state is `n % 16`. The operand set
/// changes every 16 cases, so adding it in moves the seed on against the flags and, over the
/// rows, every seed meets every flag pre-state.
fn seed_for(n: usize) -> u32 {
    SEEDS[(n % 16 + n / 16) % SEEDS.len()]
}

/// Run every case of one row; the number of states, and how many changed the machine. The
/// (seed, flags) pairs met are added to `met`.
fn run_row(pair: &mut Pair, index: usize, met: &mut BTreeSet<(u32, u8)>) -> (usize, usize) {
    let pc = CODE + SLOT * index as u32;
    let row = ROWS[index];
    let block = one_instruction_block(&mut pair.native, pc);
    assert_eq!(block.instructions.len(), 1, "row {row:#x}");
    assert_eq!(
        block.instructions[0].coverage,
        Coverage::Covered,
        "row {row:#x}"
    );
    assert_eq!(block.static_cycles, 1, "row {row:#x}");
    assert_eq!(block.end, BlockEnd::Cap, "row {row:#x}");
    let text = block.instructions[0].instr.to_string();
    let described = block.instructions[0]
        .instr
        .operands()
        .unwrap_or_else(|| panic!("row {row:#x} ({text}) is not described"));
    let native_block = compile(&mut pair.pool, &block)
        .unwrap_or_else(|e| panic!("row {row:#x} ({text}) did not compile: {e:?}"));
    let (mut states, mut moved) = (0, 0);
    for (n, case) in cases(&described).into_iter().enumerate() {
        let before = state_for(&case, pc);
        let seed = seed_for(n);
        met.insert((seed, case.flags));
        seed_both(&mut pair.interpreter, &mut pair.native, seed);
        set_state(&mut pair.interpreter, &before);
        set_state(&mut pair.native, &before);
        assert_eq!(pair.interpreter.step(), None, "row {row:#x} ({text})");
        native_block.run(&mut pair.native).unwrap();
        if let Err(difference) = agree(&mut pair.interpreter, &mut pair.native) {
            panic!(
                "row {row:#x} ({text}) from {before:x?}:\n    {difference}\n    \
                 described {described:?}"
            );
        }
        states += 1;
        if changed(&before, &state_of(&mut pair.interpreter)) {
            moved += 1;
        }
        check_apsr(
            &mut pair.interpreter,
            &mut pair.native,
            seed,
            &format!("row {row:#x} ({text})"),
        );
    }
    (states, moved)
}

#[test]
fn every_covered_encoding_runs_natively_as_the_interpreter_runs_it() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let (mut states, mut moved) = (0, 0);
    let mut met = BTreeSet::new();
    for (index, row) in ROWS.iter().enumerate() {
        let (row_states, row_moved) = run_row(&mut pair, index, &mut met);
        let nop = *row == 0xBF00 || *row == 0xF3AF_8000;
        assert!(
            nop || row_moved > 0,
            "row {row:#x}: no state changed anything, so the comparison saw nothing"
        );
        states += row_states;
        moved += row_moved;
    }
    eprintln!(
        "sweep: {} rows, {states} states, {moved} of them changed the machine",
        ROWS.len()
    );
    assert!(states > 100_000, "only {states} states");
    assert_eq!(
        met.len(),
        SEEDS.len() * 16,
        "every Q and GE seed meets every flag pre-state"
    );
}

mod blocks;
mod branch_modes;
mod branches;
mod controls;
mod forms;
mod sixteen;
