//! `GuestInstr::operands`, pinned by a second route. The descriptor is read off the core's
//! decoded instruction; these tests do not read it back from there. They run each instruction
//! on the interpreter and compare what it did with a reference calculation written here from the
//! architecture's rules and driven only by the descriptor, so a field that is wrong — a swapped
//! register, a lost carry, a shift amount of the wrong size — makes the reference and the
//! interpreter disagree.
//!
//! Every 16-bit encoding is run, and a spread of the 32-bit data-processing encodings: the
//! shifted-register, modified-immediate, plain-immediate and register-shift groups.

use super::*;
use crate::memory::MemoryMap;
use crate::{Firmware, Irqs};
use std::collections::BTreeSet;
use zmu_cortex_m::core::instruction::{Imm32Carry, Instruction, RegImmCarryParams, SetFlags};
use zmu_cortex_m::core::register::Reg;

pub(super) const RAM: u32 = 0x2400_0000;
const SP: u32 = 0x2000_8000;

pub(super) fn machine() -> Cpu {
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = (crate::FLASH_BASE + 0x100) | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend([0xFE, 0xE7]); // b .
    let firmware = Firmware::from_bytes(bytes).unwrap();
    Cpu::new(&firmware, MemoryMap::new(), Irqs::new()).unwrap()
}

/// The machine's state as the descriptor's reference sees it: r0-r12, sp, lr, pc, then N Z C V.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct State {
    pub(super) regs: [u32; 16],
    pub(super) flags: [bool; 4],
}

pub(super) fn state_of(cpu: &mut Cpu) -> State {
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

pub(super) fn set_state(cpu: &mut Cpu, state: &State) {
    let mut context = cpu.block_enter();
    context.r.copy_from_slice(&state.regs[..13]);
    context.sp = state.regs[13];
    context.lr = state.regs[14];
    context.pc = state.regs[15];
    [context.n, context.z, context.c, context.v] = state.flags;
    cpu.block_exit(context, 0, 0);
}

// --- the reference calculation ---------------------------------------------------------------

/// The shifter, from the architecture's definitions with wide arithmetic. `amount` 0 leaves
/// the value and the carry alone.
fn reference_shift(value: u32, kind: ShiftKind, amount: u32, carry_in: bool) -> (u32, bool) {
    if amount == 0 {
        return (value, carry_in);
    }
    let v = u64::from(value);
    match kind {
        ShiftKind::Lsl => {
            let wide = if amount > 32 { 0 } else { v << amount };
            (wide as u32, (wide >> 32) & 1 == 1)
        }
        ShiftKind::Lsr => {
            let carry = amount <= 32 && (v >> (amount - 1)) & 1 == 1;
            (if amount >= 32 { 0 } else { value >> amount }, carry)
        }
        ShiftKind::Asr => {
            let signed = i64::from(value as i32);
            let kept = amount.min(63);
            (
                (signed >> kept.min(31)) as u32,
                (signed >> (kept - 1)) & 1 == 1,
            )
        }
        ShiftKind::Ror => {
            let result = value.rotate_right(amount % 32);
            (result, result >> 31 == 1)
        }
        ShiftKind::Rrx => (u32::from(carry_in) << 31 | value >> 1, value & 1 == 1),
    }
}

/// The sum and the flags of `x + y + carry`, by the unsigned and signed overflow rules.
fn reference_sum(x: u32, y: u32, carry: bool) -> (u32, bool, bool) {
    let wide = u64::from(x) + u64::from(y) + u64::from(carry);
    let result = wide as u32;
    let overflow = ((x ^ result) & (y ^ result)) >> 31 == 1;
    (result, wide >> 32 == 1, overflow)
}

fn reference(d: &DataOperands, before: &State) -> State {
    let mut after = *before;
    let reg = |n: u8| before.regs[usize::from(n)];
    let carry_in = before.flags[2];
    let (b, shifter_carry) = match d.operand {
        Operand::None => (0, carry_in),
        Operand::Imm { value, carry } => (
            value,
            match carry {
                CarryOut::Unchanged => carry_in,
                CarryOut::Fixed(c) => c,
            },
        ),
        Operand::Reg { rm, shift } => {
            reference_shift(reg(rm), shift.kind, u32::from(shift.amount), carry_in)
        }
        Operand::ShiftedByReg {
            value,
            kind,
            amount,
        } => reference_shift(reg(value), kind, reg(amount) & 0xFF, carry_in),
    };
    let a = d.rn.map_or(0, reg);
    // (result, the flags it sets when the family sets them, whether the result is kept)
    let arithmetic = |x, y, c| {
        let (r, carry, overflow) = reference_sum(x, y, c);
        (r, Some((carry, overflow)))
    };
    let (result, sum_flags) = match d.op {
        DataOp::Nop => return after,
        DataOp::Movt => {
            let old = reg(d.rd.unwrap());
            after.regs[usize::from(d.rd.unwrap())] = (old & 0xFFFF) | (b << 16);
            return after;
        }
        DataOp::Mov => (b, None),
        DataOp::Mvn => (!b, None),
        DataOp::And | DataOp::Tst => (a & b, None),
        DataOp::Orr => (a | b, None),
        DataOp::Eor | DataOp::Teq => (a ^ b, None),
        DataOp::Bic => (a & !b, None),
        DataOp::Orn => (a | !b, None),
        DataOp::Add | DataOp::Cmn => arithmetic(a, b, false),
        DataOp::Adc => arithmetic(a, b, carry_in),
        DataOp::Sub | DataOp::Cmp => arithmetic(a, !b, true),
        DataOp::Sbc => arithmetic(a, !b, carry_in),
        DataOp::Rsb => arithmetic(b, !a, true),
    };
    if let Some(rd) = d.rd {
        after.regs[usize::from(rd)] = result;
    }
    if d.set_flags {
        after.flags[0] = result >> 31 == 1;
        after.flags[1] = result == 0;
        match sum_flags {
            Some((carry, overflow)) => {
                after.flags[2] = carry;
                after.flags[3] = overflow;
            }
            None => after.flags[2] = shifter_carry,
        }
    }
    after
}

// --- driving the interpreter -----------------------------------------------------------

/// Values that exercise the edges: zero, one, the shift boundaries as register bytes, the sign
/// boundary and the all-ones word.
const EDGES: [u32; 14] = [
    0,
    1,
    2,
    31,
    32,
    33,
    255,
    256,
    0x7FFF_FFFF,
    0x8000_0000,
    0x8000_0001,
    0xFFFF_FFFE,
    0xFFFF_FFFF,
    0x1234_5678,
];

pub(super) struct Lcg(pub(super) u64);

impl Lcg {
    pub(super) fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    pub(super) fn value(&mut self) -> u32 {
        if self.next().is_multiple_of(3) {
            (self.next() as u32) ^ ((self.next() as u32) << 17)
        } else {
            EDGES[self.next() as usize % EDGES.len()]
        }
    }
}

pub(super) fn random_state(rng: &mut Lcg, flags: usize, pc: u32) -> State {
    let mut regs = [0; 16];
    for r in regs.iter_mut() {
        *r = rng.value();
    }
    regs[13] &= !3; // the stack pointer's two low bits always read as zero
    regs[15] = pc;
    State {
        regs,
        flags: [
            flags & 8 != 0,
            flags & 4 != 0,
            flags & 2 != 0,
            flags & 1 != 0,
        ],
    }
}

/// The registers a described instruction names.
fn named(d: &DataOperands) -> Vec<u8> {
    let mut regs: Vec<u8> = d.rd.into_iter().chain(d.rn).collect();
    match d.operand {
        Operand::Reg { rm, .. } => regs.push(rm),
        Operand::ShiftedByReg { value, amount, .. } => regs.extend([value, amount]),
        Operand::None | Operand::Imm { .. } => {}
    }
    regs
}

fn data_op_of(op: InstrOp) -> bool {
    !matches!(
        op,
        InstrOp::Branch
            | InstrOp::BranchCond
            | InstrOp::BranchLink
            | InstrOp::BranchExchange
            | InstrOp::BranchLinkRegister
            | InstrOp::CompareZero
            | InstrOp::CompareNonZero
            | InstrOp::Other
    )
}

/// What a run saw, so the tests can say they were not empty.
#[derive(Default)]
struct Seen {
    described: usize,
    ops: BTreeSet<String>,
    operands: BTreeSet<&'static str>,
    sizes: BTreeSet<u8>,
}

/// Run one encoding: plan it from RAM, hold the descriptor to the shape, and when it is a
/// described form that names neither SP nor PC, run the interpreter over `states` machines
/// and hold it to the reference.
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
    let shape = instr.shape();
    let described = instr.operands();
    let label = format!("{opcode:#x} ({instr})");
    if !data_op_of(shape.op) {
        assert_eq!(described, None, "{label}: not a data-processing form");
        return;
    }
    let Some(d) = described else {
        // The one covered-vocabulary form with no description: the SP-named ADD (register).
        assert!(
            shape.names_sp_or_pc && matches!(shape.op, InstrOp::Add),
            "{label}: a data-processing form must be described"
        );
        return;
    };
    // The SP/PC fact and the descriptor name the same registers.
    let names = named(&d).iter().any(|r| *r == 13 || *r == 15);
    assert_eq!(names, shape.names_sp_or_pc, "{label}: {d:?}");
    assert_eq!(usize::from(d.size), if wide { 4 } else { 2 }, "{label}");
    if names {
        return;
    }
    seen.described += 1;
    seen.ops.insert(format!("{:?}", d.op));
    seen.sizes.insert(d.size);
    seen.operands.insert(match d.operand {
        Operand::None => "none",
        Operand::Imm { .. } => "imm",
        Operand::Reg { .. } => "reg",
        Operand::ShiftedByReg { .. } => "shifted-by-reg",
    });
    let mut rng = Lcg(u64::from(opcode) ^ 0x9E37_79B9_7F4A_7C15);
    for n in 0..states {
        let before = random_state(&mut rng, n * 5 + n / 3, RAM);
        set_state(cpu, &before);
        let cycles = cpu.cycle_count();
        let counted = cpu.instruction_count();
        assert_eq!(cpu.step(), None, "{label}");
        let mut expected = reference(&d, &before);
        expected.regs[15] = RAM + u32::from(d.size);
        let after = state_of(cpu);
        assert_eq!(after, expected, "{label}: {d:?} from {before:?}");
        assert_eq!(cpu.cycle_count() - cycles, 1, "{label}: cycles");
        assert_eq!(cpu.instruction_count() - counted, 1, "{label}: count");
    }
}

#[test]
fn every_16_bit_encoding_runs_as_its_descriptor_says() {
    let mut cpu = machine();
    let mut seen = Seen::default();
    for opcode in 0..=0xFFFFu32 {
        if matches!(opcode >> 11, 0b11101..=0b11111) {
            continue; // the first halfword of a 32-bit encoding
        }
        check(&mut cpu, opcode, false, 5, &mut seen);
    }
    assert!(seen.described > 10_000, "only {} described", seen.described);
    assert_eq!(seen.sizes, BTreeSet::from([2]));
    assert!(seen.operands.contains("imm") && seen.operands.contains("reg"));
    assert!(seen.operands.contains("shifted-by-reg") && seen.operands.contains("none"));
    for op in [
        "Mov", "Mvn", "Add", "Sub", "Rsb", "Adc", "Sbc", "And", "Orr", "Eor", "Bic", "Tst", "Cmp",
        "Cmn", "Nop",
    ] {
        assert!(seen.ops.contains(op), "no 16-bit {op} was described");
    }
}

#[test]
fn a_spread_of_32_bit_encodings_runs_as_its_descriptor_says() {
    let mut cpu = machine();
    let mut seen = Seen::default();
    let mut rng = Lcg(0x00DD_BA11);
    let reg = |rng: &mut Lcg| (rng.next() % 15) as u32; // r0-r14
    // data processing, shifted register
    for _ in 0..4000 {
        let (rd, rn, rm) = (reg(&mut rng), reg(&mut rng), reg(&mut rng));
        // Rn = 15 is what makes ORR a move and ORN a move-not.
        let rn = if rng.next().is_multiple_of(4) { 15 } else { rn };
        // Rd = 15 with S set is what makes AND, EOR, ADD and SUB the TST, TEQ, CMN and CMP.
        let rd = if rng.next().is_multiple_of(4) { 15 } else { rd };
        let (op, s) = (rng.next() as u32 & 15, rng.next() as u32 & 1);
        let (imm3, imm2, ty) = (
            rng.next() as u32 & 7,
            rng.next() as u32 & 3,
            rng.next() as u32 & 3,
        );
        let opcode = 0xEA00_0000
            | op << 21
            | s << 20
            | rn << 16
            | imm3 << 12
            | rd << 8
            | imm2 << 6
            | ty << 4
            | rm;
        check(&mut cpu, opcode, true, 4, &mut seen);
    }
    // data processing, modified immediate
    for _ in 0..4000 {
        let (rd, rn) = (reg(&mut rng), reg(&mut rng));
        let rn = if rng.next().is_multiple_of(4) { 15 } else { rn };
        let rd = if rng.next().is_multiple_of(4) { 15 } else { rd };
        let (op, s, i) = (
            rng.next() as u32 & 15,
            rng.next() as u32 & 1,
            rng.next() as u32 & 1,
        );
        let (imm3, imm8) = (rng.next() as u32 & 7, rng.next() as u32 & 255);
        let opcode =
            0xF000_0000 | i << 26 | op << 21 | s << 20 | rn << 16 | imm3 << 12 | rd << 8 | imm8;
        check(&mut cpu, opcode, true, 4, &mut seen);
    }
    // data processing, plain immediate: ADDW, MOVW, SUBW, MOVT
    for _ in 0..1500 {
        let (rd, rn) = (reg(&mut rng), reg(&mut rng));
        let sel = [0x0u32, 0x4, 0xA, 0xC][rng.next() as usize % 4];
        let i = rng.next() as u32 & 1;
        let (imm3, imm8) = (rng.next() as u32 & 7, rng.next() as u32 & 255);
        let opcode = 0xF200_0000 | i << 26 | sel << 20 | rn << 16 | imm3 << 12 | rd << 8 | imm8;
        check(&mut cpu, opcode, true, 4, &mut seen);
    }
    // shifts by register
    for _ in 0..1500 {
        let (rd, rn, rm) = (reg(&mut rng), reg(&mut rng), reg(&mut rng));
        let (ty, s) = (rng.next() as u32 & 3, rng.next() as u32 & 1);
        let opcode = 0xFA00_F000 | ty << 21 | s << 20 | rn << 16 | rd << 8 | rm;
        check(&mut cpu, opcode, true, 6, &mut seen);
    }
    check(&mut cpu, 0xF3AF_8000, true, 1, &mut seen); // nop.w
    assert!(seen.described > 3000, "only {} described", seen.described);
    assert_eq!(seen.sizes, BTreeSet::from([4]));
    for op in [
        "Mov", "Mvn", "Add", "Sub", "Rsb", "Adc", "Sbc", "And", "Orr", "Eor", "Bic", "Orn", "Tst",
        "Teq", "Cmp", "Cmn", "Movt", "Nop",
    ] {
        assert!(seen.ops.contains(op), "no 32-bit {op} was described");
    }
}

#[test]
fn every_rotation_of_a_modified_immediate_reports_the_carry_the_interpreter_uses() {
    // The carry a modified immediate hands on is the immediate's own when it was rotated and
    // the flag as it was when it was a byte or a byte pattern. All 4096 immediates, with each
    // carry flag, for ANDS.W r2, r1, #imm and for MOVS.W r2, #imm.
    let mut cpu = machine();
    let mut seen = Seen::default();
    for imm12 in 0..4096u32 {
        let (i, imm3, imm8) = (imm12 >> 11, (imm12 >> 8) & 7, imm12 & 255);
        let ands = 0xF011_0200 | i << 26 | imm3 << 12 | imm8; // ands.w r2, r1, #imm
        let movs = 0xF05F_0200 | i << 26 | imm3 << 12 | imm8; // movs.w r2, #imm
        check(&mut cpu, ands, true, 4, &mut seen);
        check(&mut cpu, movs, true, 4, &mut seen);
    }
    assert!(seen.described >= 8192);
}

#[test]
fn the_descriptor_of_a_few_forms_is_what_the_text_says() {
    // A direct read of fields, for the forms the reference test cannot show are not swapped on
    // both sides: each row's text was resolved with an assembler.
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
        cpu.plan_block(1).code[0].1.operands().unwrap()
    };
    // adds r1, r2, r3, lsl #4 -- add.w with S: 0xEB12 0x1103
    assert_eq!(
        describe(0xEB12_1103, true),
        DataOperands {
            op: DataOp::Add,
            rd: Some(1),
            rn: Some(2),
            operand: Operand::Reg {
                rm: 3,
                shift: ImmShift {
                    kind: ShiftKind::Lsl,
                    amount: 4
                }
            },
            set_flags: true,
            size: 4,
        }
    );
    // rsbs r0, r1, #0 -- the 16-bit negate: 0x4248
    assert_eq!(
        describe(0x4248, false),
        DataOperands {
            op: DataOp::Rsb,
            rd: Some(0),
            rn: Some(1),
            operand: Operand::Imm {
                value: 0,
                carry: CarryOut::Unchanged
            },
            set_flags: true,
            size: 2,
        }
    );
    // cmp r3, #200 -- 0x2BC8
    assert_eq!(
        describe(0x2BC8, false),
        DataOperands {
            op: DataOp::Cmp,
            rd: None,
            rn: Some(3),
            operand: Operand::Imm {
                value: 200,
                carry: CarryOut::Unchanged
            },
            set_flags: true,
            size: 2,
        }
    );
    // lsl.w r4, r5, r6 -- 0xFA05 0xF406
    assert_eq!(
        describe(0xFA05_F406, true),
        DataOperands {
            op: DataOp::Mov,
            rd: Some(4),
            rn: None,
            operand: Operand::ShiftedByReg {
                value: 5,
                kind: ShiftKind::Lsl,
                amount: 6
            },
            set_flags: false,
            size: 4,
        }
    );
    // movt r1, #0x1234 -- 0xF2C1 0x2134: the reference test checks its effect; here the immediate
    let movt = describe(0xF2C1_2134, true);
    assert_eq!(movt.op, DataOp::Movt);
    assert_eq!(movt.rd, Some(1));
    assert_eq!(
        movt.operand,
        Operand::Imm {
            value: 0x1234,
            carry: CarryOut::Unchanged
        }
    );
}

#[test]
fn an_immediate_carrying_a_pair_of_answers_no_decoder_makes_is_not_described() {
    let wrong = |imm32| {
        GuestInstr(Instruction::MOV_imm {
            params: RegImmCarryParams {
                rd: Reg::R0,
                imm32,
                setflags: SetFlags::True,
            },
            thumb32: true,
        })
        .operands()
    };
    // Different values for the two carries: no rotation does that.
    assert_eq!(
        wrong(Imm32Carry::Carry {
            imm32_c0: (1, false),
            imm32_c1: (2, false)
        }),
        None
    );
    // The carry follows the flag, inverted.
    assert_eq!(
        wrong(Imm32Carry::Carry {
            imm32_c0: (1, true),
            imm32_c1: (1, false)
        }),
        None
    );
    // The two shapes the decoder does make.
    assert!(
        wrong(Imm32Carry::Carry {
            imm32_c0: (1, true),
            imm32_c1: (1, true)
        })
        .is_some()
    );
    assert!(
        wrong(Imm32Carry::Carry {
            imm32_c0: (1, false),
            imm32_c1: (1, true)
        })
        .is_some()
    );
}

#[test]
fn the_forms_the_descriptor_does_not_describe_say_none() {
    // Branches, loads, and everything the vocabulary does not name.
    let mut cpu = machine();
    let mut seen = Seen::default();
    for opcode in [
        0xE7FEu32, 0xD1FE, 0x4770, 0x4780, 0xB100, 0x4801, 0xB500, 0xBF28, 0xDF00, 0xDE00,
    ] {
        check(&mut cpu, opcode, false, 1, &mut seen);
    }
    for opcode in [
        0xF000_F800u32,
        0xF3EF_8100,
        0xFB02_F103,
        0xEA4F_0132,
        0xFBB1_F2F3,
    ] {
        check(&mut cpu, opcode, true, 1, &mut seen);
    }
    assert_eq!(seen.described, 0);
}
