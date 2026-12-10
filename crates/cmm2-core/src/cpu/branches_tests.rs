//! `GuestInstr::branch_operands`, pinned by a second route. The descriptor is read off the
//! core's decoded instruction; these tests do not read it back from there. They run each branch
//! on the interpreter and compare what it did (the next pc, `LR`, EPSR.T, the flags, the cycles
//! and the instruction count) with a reference written here from the architecture's rules and
//! driven only by the descriptor, so an offset of the wrong sign, a swapped register, a
//! condition that is another condition, or a cost of the wrong outcome makes the reference and
//! the interpreter disagree.
//!
//! Every 16-bit encoding is run, and a spread of the 32-bit branch encodings: B (T3 and T4), BL,
//! and the BLX immediate encoding that has no form on this chip.

use super::operands_tests::{Lcg, RAM, State, machine, random_state, set_state, state_of};
use super::*;
use std::collections::BTreeSet;

const T_BIT: u32 = 1 << 24;

/// Whether the condition holds on N, Z, C, V, from the architecture's table of conditions.
fn holds(cond: BranchCondition, [n, z, c, v]: [bool; 4]) -> bool {
    match cond {
        BranchCondition::Eq => z,
        BranchCondition::Ne => !z,
        BranchCondition::Cs => c,
        BranchCondition::Cc => !c,
        BranchCondition::Mi => n,
        BranchCondition::Pl => !n,
        BranchCondition::Vs => v,
        BranchCondition::Vc => !v,
        BranchCondition::Hi => c && !z,
        BranchCondition::Ls => !c || z,
        BranchCondition::Ge => n == v,
        BranchCondition::Lt => n != v,
        BranchCondition::Gt => !z && n == v,
        BranchCondition::Le => z || n != v,
    }
}

/// What a branch leaves: the state, EPSR.T and the cycles it takes.
struct Expected {
    state: State,
    thumb: bool,
    cycles: u64,
    branched: bool,
}

fn reference(d: &BranchOperands, addr: u32, before: &State) -> Expected {
    let pc_value = addr.wrapping_add(4);
    let reg = |n: u8| {
        if n == 15 {
            pc_value
        } else {
            before.regs[usize::from(n)]
        }
    };
    let mut after = *before;
    let fall_through = addr.wrapping_add(u32::from(d.size));
    let mut thumb = true;
    let (next, cycles, branched) = match d.kind {
        BranchKind::Jump { offset } => (pc_value.wrapping_add_signed(offset) & !1, 3, true),
        BranchKind::Conditional { cond, offset } => {
            if holds(cond, before.flags) {
                (pc_value.wrapping_add_signed(offset) & !1, 3, true)
            } else {
                (fall_through, 1, false)
            }
        }
        BranchKind::Link { offset } => {
            after.regs[14] = pc_value | 1;
            (pc_value.wrapping_add_signed(offset) & !1, 4, true)
        }
        BranchKind::Register { rm, link } => {
            let target = reg(rm);
            if link {
                after.regs[14] = addr.wrapping_add(2) | 1;
            }
            thumb = target & 1 == 1;
            (target & !1, 3, true)
        }
        BranchKind::CompareZero {
            rn,
            offset,
            if_zero,
        } => {
            if (reg(rn) == 0) == if_zero {
                (pc_value.wrapping_add(offset) & !1, 1, true)
            } else {
                (fall_through, 1, false)
            }
        }
    };
    after.regs[15] = next;
    Expected {
        state: after,
        thumb,
        cycles,
        branched,
    }
}

fn is_branch(op: InstrOp) -> bool {
    matches!(
        op,
        InstrOp::Branch
            | InstrOp::BranchCond
            | InstrOp::BranchLink
            | InstrOp::BranchExchange
            | InstrOp::BranchLinkRegister
            | InstrOp::CompareZero
            | InstrOp::CompareNonZero
    )
}

/// What a run saw, so the tests can say they were not empty.
#[derive(Default)]
struct Seen {
    described: usize,
    kinds: BTreeSet<&'static str>,
    conditions: BTreeSet<String>,
    taken: usize,
    not_taken: usize,
    sizes: BTreeSet<u8>,
}

fn kind_name(kind: BranchKind) -> &'static str {
    match kind {
        BranchKind::Jump { .. } => "jump",
        BranchKind::Conditional { .. } => "conditional",
        BranchKind::Link { .. } => "link",
        BranchKind::Register { link: false, .. } => "bx",
        BranchKind::Register { link: true, .. } => "blx",
        BranchKind::CompareZero { if_zero: true, .. } => "cbz",
        BranchKind::CompareZero { if_zero: false, .. } => "cbnz",
    }
}

fn thumb_of(cpu: &Cpu) -> bool {
    cpu.processor().psr.value & T_BIT != 0
}

fn set_thumb(cpu: &mut Cpu) {
    cpu.processor_mut().psr.value |= T_BIT;
}

/// Run one encoding: plan it from RAM, hold the descriptor to the shape, and when it is a branch
/// run the interpreter over `states` machines and hold it to the reference.
fn check(cpu: &mut Cpu, opcode: u32, wide: bool, states: usize, seen: &mut Seen) {
    let bytes: Vec<u8> = if wide {
        [(opcode >> 16) as u16, opcode as u16]
            .iter()
            .flat_map(|h| h.to_le_bytes())
            .collect()
    } else {
        (opcode as u16).to_le_bytes().to_vec()
    };
    cpu.memory().load(RAM, &bytes).unwrap();
    cpu.memory().load(RAM + 4, &[0xFE, 0xE7]).unwrap();
    let mut context = cpu.block_enter();
    context.pc = RAM;
    cpu.block_exit(context, 0, 0);
    let plan = cpu.plan_block(1);
    let instr = plan.code[0].1;
    let label = format!("{opcode:#x} ({instr})");
    let described = instr.branch_operands();
    if !is_branch(instr.shape().op) {
        assert_eq!(described, None, "{label}: not a branch");
        return;
    }
    let d = described.unwrap_or_else(|| panic!("{label}: a branch must be described"));
    assert_eq!(usize::from(d.size), if wide { 4 } else { 2 }, "{label}");
    seen.described += 1;
    seen.kinds.insert(kind_name(d.kind));
    seen.sizes.insert(d.size);
    if let BranchKind::Conditional { cond, .. } = d.kind {
        seen.conditions.insert(format!("{cond:?}"));
    }
    let mut rng = Lcg(u64::from(opcode) ^ 0x9E37_79B9_7F4A_7C15);
    for n in 0..states {
        let before = random_state(&mut rng, n * 5 + n / 3, RAM);
        set_state(cpu, &before);
        set_thumb(cpu);
        let cycles = cpu.cycle_count();
        let counted = cpu.instruction_count();
        assert_eq!(cpu.step(), None, "{label}");
        let expected = reference(&d, RAM, &before);
        assert_eq!(
            state_of(cpu),
            expected.state,
            "{label}: {d:?} from {before:?}"
        );
        assert_eq!(thumb_of(cpu), expected.thumb, "{label}: EPSR.T of {d:?}");
        assert_eq!(
            cpu.cycle_count() - cycles,
            expected.cycles,
            "{label}: cycles of {d:?}"
        );
        assert_eq!(cpu.instruction_count() - counted, 1, "{label}: count");
        assert_eq!(cpu.it_state(), 0, "{label}: IT state");
        if expected.branched {
            seen.taken += 1;
        } else {
            seen.not_taken += 1;
        }
    }
}

#[test]
fn every_16_bit_encoding_runs_as_its_branch_descriptor_says() {
    let mut cpu = machine();
    let mut seen = Seen::default();
    for opcode in 0..=0xFFFFu32 {
        if matches!(opcode >> 11, 0b11101..=0b11111) {
            continue; // the first halfword of a 32-bit encoding
        }
        check(&mut cpu, opcode, false, 12, &mut seen);
    }
    assert!(seen.described > 1000, "only {} described", seen.described);
    assert_eq!(seen.sizes, BTreeSet::from([2]));
    assert_eq!(
        seen.kinds,
        BTreeSet::from(["jump", "conditional", "bx", "blx", "cbz", "cbnz"])
    );
    assert_eq!(seen.conditions.len(), 14, "{:?}", seen.conditions);
    assert!(seen.taken > 1000 && seen.not_taken > 1000);
}

#[test]
fn a_spread_of_32_bit_encodings_runs_as_its_branch_descriptor_says() {
    let mut cpu = machine();
    let mut seen = Seen::default();
    let mut rng = Lcg(0x0B2A_9C11);
    for _ in 0..6000 {
        let s = rng.next() as u32 & 1;
        let (j1, j2) = (rng.next() as u32 & 1, rng.next() as u32 & 1);
        let imm11 = rng.next() as u32 & 0x7FF;
        let imm10 = rng.next() as u32 & 0x3FF;
        let imm6 = rng.next() as u32 & 0x3F;
        let cond = rng.next() as u32 & 0xF;
        // The two ends of every field are in the spread as well as the middle.
        let (imm11, imm10, imm6) = match rng.next() % 8 {
            0 => (0, 0, 0),
            1 => (0x7FF, 0x3FF, 0x3F),
            _ => (imm11, imm10, imm6),
        };
        let top = 0xF000_0000 | s << 26 | j1 << 13 | j2 << 11 | imm11;
        let encodings = [
            top | cond << 22 | imm6 << 16 | 0x8000, // the T3 form of a conditional B.W
            top | imm10 << 16 | 0x9000,             // the T4 form of B.W
            top | imm10 << 16 | 0xD000,             // the BL form
            top | imm10 << 16 | 0xC000,             // the BLX immediate form, UNDEFINED here
        ];
        for opcode in encodings {
            check(&mut cpu, opcode, true, 4, &mut seen);
        }
    }
    assert_eq!(seen.sizes, BTreeSet::from([4]));
    assert_eq!(seen.kinds, BTreeSet::from(["jump", "conditional", "link"]));
    assert_eq!(seen.conditions.len(), 14, "{:?}", seen.conditions);
    assert!(seen.taken > 1000 && seen.not_taken > 100);
}

#[test]
fn the_branch_descriptor_of_a_few_forms_is_what_the_text_says() {
    // A direct read of fields, for the forms the reference test cannot show are not swapped on
    // both sides. Each encoding was assembled with GNU as for Thumb-2.
    let mut cpu = machine();
    let mut describe = |opcode: u32, wide: bool| {
        let halves: Vec<u16> = if wide {
            vec![(opcode >> 16) as u16, opcode as u16]
        } else {
            vec![opcode as u16]
        };
        let bytes: Vec<u8> = halves.iter().flat_map(|h| h.to_le_bytes()).collect();
        cpu.memory().load(RAM, &bytes).unwrap();
        let mut context = cpu.block_enter();
        context.pc = RAM;
        cpu.block_exit(context, 0, 0);
        cpu.plan_block(1).code[0].1.branch_operands().unwrap()
    };
    let case = |kind, size| BranchOperands { kind, size };
    // b.n .+8 (pc value 4 ahead, so an offset of 4)
    assert_eq!(
        describe(0xE002, false),
        case(BranchKind::Jump { offset: 4 }, 2)
    );
    // b.n .-4 (an offset of -8)
    assert_eq!(
        describe(0xE7FC, false),
        case(BranchKind::Jump { offset: -8 }, 2)
    );
    // bne.n .+6 (an offset of 2)
    assert_eq!(
        describe(0xD101, false),
        case(
            BranchKind::Conditional {
                cond: BranchCondition::Ne,
                offset: 2
            },
            2
        )
    );
    // bhi.w .+0x100 (an offset of 0xFC)
    assert_eq!(
        describe(0xF200_807E, true),
        case(
            BranchKind::Conditional {
                cond: BranchCondition::Hi,
                offset: 0xFC
            },
            4
        )
    );
    // bl .+0x20 (an offset of 0x1C)
    assert_eq!(
        describe(0xF000_F80E, true),
        case(BranchKind::Link { offset: 0x1C }, 4)
    );
    // bx r3, blx r12
    assert_eq!(
        describe(0x4718, false),
        case(BranchKind::Register { rm: 3, link: false }, 2)
    );
    assert_eq!(
        describe(0x47E0, false),
        case(BranchKind::Register { rm: 12, link: true }, 2)
    );
    // cbz r2, .+8 (an offset of 4) and cbnz r5, .+0x10 (an offset of 0xC)
    assert_eq!(
        describe(0xB112, false),
        case(
            BranchKind::CompareZero {
                rn: 2,
                offset: 4,
                if_zero: true
            },
            2
        )
    );
    assert_eq!(
        describe(0xB935, false),
        case(
            BranchKind::CompareZero {
                rn: 5,
                offset: 0xC,
                if_zero: false
            },
            2
        )
    );
}

#[test]
fn a_conditional_branch_that_is_an_always_branch_is_not_described() {
    // The decoder never makes this; a hand-built one is not a form the descriptor names.
    use zmu_cortex_m::core::condition::Condition;
    use zmu_cortex_m::core::instruction::CondBranchParams;
    let wrong = |cond| {
        GuestInstr(Instruction::B_t13 {
            params: CondBranchParams { cond, imm32: 8 },
            thumb32: false,
        })
        .branch_operands()
    };
    assert_eq!(wrong(Condition::AL), None);
    assert!(wrong(Condition::HI).is_some());
}

#[test]
fn the_forms_that_are_not_branches_say_none() {
    let mut cpu = machine();
    let mut seen = Seen::default();
    for opcode in [
        0x2001u32, 0x4801, 0xB500, 0xBF28, 0xDF00, 0xDE00, 0x4608, 0xBF00,
    ] {
        check(&mut cpu, opcode, false, 1, &mut seen);
    }
    for opcode in [
        0xF3EF_8100u32,
        0xFB02_F103,
        0xF241_2134,
        0xEB12_1103,
        0xF000_E802,
    ] {
        check(&mut cpu, opcode, true, 1, &mut seen);
    }
    assert_eq!(seen.described, 0);
}
