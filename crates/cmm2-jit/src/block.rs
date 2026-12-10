//! The block builder (plan section 13.C): it takes the core's plan from `Cpu::plan_block`,
//! classifies the fetched instructions against the covered list of plan section 5, ends the
//! block by plan section 4 — at a covered branch (an uncovered branch ends it under the
//! first-uncovered rule), at the first uncovered instruction, at the 32-instruction cap,
//! or at a refused fetch ([`BlockEnd::Refused`] implements rule 4) — and sums the native
//! part's static cycles from the single cost
//! table below, the table plan section 6 puts in the JIT. It emits nothing and executes
//! nothing: the description it returns is what slice D's emitter will later translate into.
//!
//! The handler-mode condition of plan section 4 rides along as [`BuiltBlock`]'s
//! `needs_thread_mode`: a block naming BX or BLX register may only run natively with the
//! machine in thread mode at entry. Mode is runtime state and blocks are cached, so the
//! builder records the requirement and the entry guard (slice E) checks it at every entry,
//! exactly as plan section 4 demands.

use cmm2_core::{BlockPlan, GuestInstr, InstrOp, InstrShape, PlanStop, PlanWindow};
/// Plan section 4 rule 3: a native block holds at most this many instructions. This is the
/// default of the cap `build_with` takes as a setting.
pub(crate) const BLOCK_CAP: usize = 32;

/// What the block does with one classified instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Coverage {
    /// Native: the emitter owns this instruction.
    Covered,
    /// The interpreter's: it is the last thing in the block, and stepping it is the
    /// per-instruction handback — plan section 5's fallback rule (one instruction at a
    /// time on the interpreter), delivered as slice 13.E's handback.
    EndsBlock,
}

/// Why the built block ends, per the order of discovery in plan section 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockEnd {
    /// A covered branch: both outcomes leave the block.
    Branch,
    /// One uncovered instruction, included as the block's last entry, runs on the
    /// interpreter.
    Fallback,
    /// The block ran out of room, not of instructions: the 32-instruction cap, or — when
    /// the plan was walked with a smaller allowance than [`BLOCK_CAP`] — that allowance.
    Cap,
    /// The plan's fetch walk was refused at this address and the block's native part ends
    /// in front of it. The next fetch belongs to the interpreter, which owns faulting.
    Refused { addr: u32, window: PlanWindow },
}

/// One classified instruction of a built block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Planned {
    /// The address the core's walk fetched it at.
    pub(crate) address: u32,
    /// The decoded instruction itself, for the emitter and for reporting.
    pub(crate) instr: GuestInstr,
    /// Native or handback.
    pub(crate) coverage: Coverage,
}

/// A block description ready for slice D's emitter: the instructions, why the block ends,
/// the native part's static cycle sum, and the guard fact of plan section 4's handler-mode
/// rule. (`PartialEq`, not `Eq`: the carried [`GuestInstr`] wraps the core's decoded enum,
/// which is `PartialEq` only because its floating-point forms carry floats.)
#[derive(Debug, PartialEq)]
pub(crate) struct BuiltBlock {
    /// The block's instructions in fetch order. The last entry is `EndsBlock` exactly when
    /// `end` is `Fallback`.
    pub(crate) instructions: Vec<Planned>,
    /// Why the block ends.
    pub(crate) end: BlockEnd,
    /// The sum of [`op_cycles`] over the `Covered` instructions, a branch terminator
    /// charged its taken cost: an upper bound on what the block can bill on no-fault
    /// paths — a faulting step bills exception entry outside this sum. The fallback
    /// instruction charges nothing here; the interpreter step bills it.
    pub(crate) static_cycles: u32,
    /// The block names BX or BLX register: it may run natively only with the machine in
    /// thread mode at entry (plan section 4).
    pub(crate) needs_thread_mode: bool,
}

/// Whether the operation is one of the branch forms of plan section 5's covered list. Every
/// branch ends its block: both outcomes leave it.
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

/// The covered list of plan section 5, slice 1, as an exhaustive positive match: every
/// operation the plan names is listed, and anything else — every operation the vocabulary
/// does not name — is the interpreter's. There is no catch-all on purpose: a variant added
/// to [`InstrOp`] (slice 2's multiplies and divides, when the sweep admits them) fails to
/// compile here and in [`op_cycles`] until someone decides its coverage and its cost.
fn is_covered(shape: &InstrShape) -> bool {
    match shape.op {
        // Section 5's data-processing list (MOVW decodes as Mov): covered as named, minus
        // every form that names SP or PC as an operand.
        InstrOp::Mov
        | InstrOp::Mvn
        | InstrOp::Add
        | InstrOp::Sub
        | InstrOp::Rsb
        | InstrOp::Adc
        | InstrOp::Sbc
        | InstrOp::And
        | InstrOp::Orr
        | InstrOp::Eor
        | InstrOp::Bic
        | InstrOp::Orn
        | InstrOp::Tst
        | InstrOp::Teq
        | InstrOp::Cmp
        | InstrOp::Cmn
        | InstrOp::Shift
        | InstrOp::Movt
        | InstrOp::Nop => !shape.names_sp_or_pc,
        // Section 5's branch forms, all block-enders. `bx` and `blx` report their target
        // register (see [`cmm2_core::InstrShape`]), so this one exclusion covers them.
        // Naming PC as the target is refused on the operand read: `get_r(PC)` returns the
        // stored pc plus 4 (register.rs:184) and a block's register file carries no pc to
        // read that way — the emitter would have to bake the constant per instruction —
        // so the builder declines the form.
        // Naming SP is a builder narrowing of the BX/BLX register forms section 5 names:
        // the cost is coverage, never correctness. Separate from both: every `bx`/`blx`
        // register leg, `bx lr` included, writes EPSR.T through the interworking path
        // (ARMv7-M BXWritePC) — reproducing that is a slice-D obligation on all register
        // branches, not a reason to refuse one form here.
        InstrOp::Branch
        | InstrOp::BranchCond
        | InstrOp::BranchLink
        | InstrOp::BranchExchange
        | InstrOp::BranchLinkRegister
        | InstrOp::CompareZero
        | InstrOp::CompareNonZero => !shape.names_sp_or_pc,
        InstrOp::Other => false,
    }
}

/// The static per-instruction cycles of plan section 6's table, mirroring the zmu handlers'
/// returns: data-processing forms charge 1; the branch forms charge their taken cost — 3 for
/// B, B<cond>, BX and BLX register, 4 for BL, 1 for CBZ and CBNZ, whose two outcomes both
/// charge 1. Charging a branch its taken cost makes [`BuiltBlock`]'s sum an upper bound on
/// no-fault paths: a declined conditional (the `NotTaken` path, 1 cycle) can bill less, never
/// more, and a faulting step bills exception entry outside any block sum. `Other` charges
/// nothing because a block never bills one: an uncovered instruction is the interpreter's and
/// its `step` does its own charging. Every [`InstrOp`] arm is listed, with no catch-all, so a
/// future variant must state its cost here to compile.
fn op_cycles(op: InstrOp) -> u32 {
    match op {
        InstrOp::Branch | InstrOp::BranchCond => 3,
        InstrOp::BranchLink => 4,
        InstrOp::BranchExchange | InstrOp::BranchLinkRegister => 3,
        InstrOp::CompareZero | InstrOp::CompareNonZero => 1,
        InstrOp::Mov
        | InstrOp::Mvn
        | InstrOp::Add
        | InstrOp::Sub
        | InstrOp::Rsb
        | InstrOp::Adc
        | InstrOp::Sbc
        | InstrOp::And
        | InstrOp::Orr
        | InstrOp::Eor
        | InstrOp::Bic
        | InstrOp::Orn
        | InstrOp::Tst
        | InstrOp::Teq
        | InstrOp::Cmp
        | InstrOp::Cmn
        | InstrOp::Shift
        | InstrOp::Movt
        | InstrOp::Nop => 1,
        InstrOp::Other => 0,
    }
}

/// What a branch terminator costs for the outcome that happened, from what the interpreter
/// bills: a taken branch costs what [`op_cycles`] says, and the outcomes a form can have
/// outside an IT block are these. `B`, `BL`, `BX` and `BLX` always branch there. `B<cond>`
/// that does not branch costs 1 and the next instruction follows it. `CBZ` and `CBNZ` cost 1
/// either way. An outcome a form cannot have is charged the taken cost.
pub(crate) fn terminator_cycles(op: InstrOp, taken: bool) -> u32 {
    match (op, taken) {
        (InstrOp::BranchCond, false) => 1,
        _ => op_cycles(op),
    }
}

impl BuiltBlock {
    /// The cycles of the first `count` instructions, which is what a block that leaves in
    /// front of its `count`th has used. An instruction the interpreter owns charges nothing
    /// here, and a branch terminator is charged its taken cost.
    pub(crate) fn cycles_before(&self, count: usize) -> u32 {
        self.instructions
            .iter()
            .take(count)
            .filter(|p| p.coverage == Coverage::Covered)
            .map(|p| op_cycles(p.instr.shape().op))
            .sum()
    }
}

/// Build the block description from the core's plan: classify in fetch order and stop at
/// the first end plan section 4 finds — a covered branch, an uncovered instruction (kept as
/// the block's last entry) or the cap — and fall through to why the plan's own walk
/// stopped. `None` means there is nothing to build: the plan holds no instruction.
pub(crate) fn build(plan: &BlockPlan) -> Option<BuiltBlock> {
    build_with(plan, BLOCK_CAP)
}

/// [`build`] with the block's instruction cap as a setting. A block runs at least one
/// instruction, so a cap of 0 is read as 1.
pub(crate) fn build_with(plan: &BlockPlan, max_block_instructions: usize) -> Option<BuiltBlock> {
    let cap = max_block_instructions.max(1);
    if plan.code.is_empty() {
        return None;
    }
    let mut instructions = Vec::new();
    let mut static_cycles = 0u32;
    let mut needs_thread_mode = false;
    let mut end = None;
    for (address, instr) in &plan.code {
        let shape = instr.shape();
        if is_covered(&shape) {
            static_cycles += op_cycles(shape.op);
            if matches!(
                shape.op,
                InstrOp::BranchExchange | InstrOp::BranchLinkRegister
            ) {
                needs_thread_mode = true;
            }
            instructions.push(Planned {
                address: *address,
                instr: *instr,
                coverage: Coverage::Covered,
            });
            if is_branch(shape.op) {
                end = Some(BlockEnd::Branch);
                break;
            }
            if instructions.len() == cap {
                end = Some(BlockEnd::Cap);
                break;
            }
        } else {
            instructions.push(Planned {
                address: *address,
                instr: *instr,
                coverage: Coverage::EndsBlock,
            });
            end = Some(BlockEnd::Fallback);
            break;
        }
    }
    let end = end.unwrap_or(match plan.stop {
        // The walk came to its allowance without the builder finding an end: the builder's
        // own cap when the allowance was that cap's size or larger, otherwise the plan's
        // smaller allowance. Slice E asks for [`BLOCK_CAP`] exactly.
        PlanStop::Cap => BlockEnd::Cap,
        PlanStop::Refused { addr, window } => BlockEnd::Refused { addr, window },
    });
    Some(BuiltBlock {
        instructions,
        end,
        static_cycles,
        needs_thread_mode,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cmm2_core::{B5, Cpu, FLASH_BASE, Firmware, Irqs, MemoryMap};

    #[test]
    fn the_block_cap_is_a_setting_that_defaults_to_32() {
        // 40 plain movs, planned in full so the cap is the builder's, not the plan's.
        let items: Vec<u32> = (0..40).map(|_| 0x2001).collect();
        let mut cpu = cpu(&code(&items));
        let plan = cpu.plan_block(40);
        assert_eq!(BLOCK_CAP, 32, "the default is the plan's 32");
        let default = build(&plan).expect("movs build");
        assert_eq!(default.instructions.len(), 32);
        assert_eq!(default, build_with(&plan, 32).expect("movs build"));
        for cap in [1usize, 2, 5, 31, 33, 40] {
            let block = build_with(&plan, cap).expect("movs build");
            assert_eq!(block.instructions.len(), cap, "a cap of {cap}");
            assert_eq!(block.end, BlockEnd::Cap, "a cap of {cap}");
            assert_eq!(block.static_cycles, cap as u32, "a cap of {cap}");
            assert_eq!(
                block.instructions[cap - 1].address,
                CODE + 2 * (cap as u32 - 1),
                "the last instruction of a cap of {cap}"
            );
        }
        // A block runs at least one instruction, so a cap of nothing is a cap of one.
        let zero = build_with(&plan, 0).expect("movs build");
        assert_eq!(zero.instructions.len(), 1);
        assert_eq!(zero.end, BlockEnd::Cap);
    }

    #[test]
    fn a_smaller_cap_still_ends_at_a_branch_or_a_fallback_that_comes_first() {
        // [mov, mov, branch, mov] with a cap of 2: the branch is never reached, so the
        // block ends at the cap and the branch is not in it.
        let (_cpu, built) = {
            let mut cpu = cpu(&code(&[0x2001, 0x2001, 0xE7FE, 0x2001]));
            let plan = cpu.plan_block(32);
            let built = build_with(&plan, 2);
            (cpu, built)
        };
        let block = built.expect("builds");
        assert_eq!(block.instructions.len(), 2);
        assert_eq!(block.end, BlockEnd::Cap);
        // With room for the branch, the branch ends the block as before.
        let mut cpu = cpu(&code(&[0x2001, 0x2001, 0xE7FE, 0x2001]));
        let plan = cpu.plan_block(32);
        let block = build_with(&plan, 3).expect("builds");
        assert_eq!(block.instructions.len(), 3);
        assert_eq!(block.end, BlockEnd::Branch);
    }

    const CODE: u32 = FLASH_BASE + 0x100;
    const SP: u32 = 0x2000_1000;

    /// A vector table (SP, reset into `reset`) followed by `code` at `CODE` in flash.
    fn image(code: &[u16], reset: u32) -> Firmware {
        let mut words = vec![0u32; 64];
        words[0] = SP;
        words[1] = reset | 1;
        let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        bytes.extend(code.iter().flat_map(|h| h.to_le_bytes()));
        Firmware::from_bytes(bytes).unwrap().with_profile(&B5)
    }

    fn cpu(code: &[u16]) -> Cpu {
        Cpu::new(&image(code, CODE), MemoryMap::new(), Irqs::new()).unwrap()
    }

    /// One item is a 16-bit halfword; two adjacent items are the halves of a 32-bit
    /// instruction written as `0xHHHHLLLL`.
    fn code(items: &[u32]) -> Vec<u16> {
        let mut out = Vec::new();
        for item in items {
            if *item <= 0xFFFF {
                out.push(*item as u16);
            } else {
                out.push((item >> 16) as u16);
                out.push(*item as u16);
            }
        }
        out
    }

    fn build_of(items: &[u32], max: usize) -> (Cpu, Option<BuiltBlock>) {
        let mut cpu = cpu(&code(items));
        let plan = cpu.plan_block(max);
        let built = build(&plan);
        (cpu, built)
    }

    /// Assert a single-instruction plan built as one entry with this coverage.
    fn coverage_of_single(item: u32) -> (Coverage, InstrOp) {
        let (_cpu, built) = build_of(&[item], 1);
        let block = built.expect("one fetched instruction builds a block");
        assert_eq!(block.instructions.len(), 1);
        (
            block.instructions[0].coverage,
            block.instructions[0].instr.shape().op,
        )
    }

    #[test]
    fn the_arithmetic_and_logic_forms_of_plan_five_are_covered() {
        // One case per family of the plan's data-processing list, plus one row per
        // decoder arm that had no row of its own (the seven after `nop`); every
        // row asserts its own operation, so a family mapped to the wrong op fails by
        // name, not by count.
        let cases: [(u32, InstrOp); 34] = [
            (0x2001, InstrOp::Mov),        // movs r0, #1
            (0x4608, InstrOp::Mov),        // mov r0, r1
            (0xF241_2134, InstrOp::Mov),   // movw r1, #0x1234
            (0x43C0, InstrOp::Mvn),        // mvn r0, r0
            (0x1C41, InstrOp::Add),        // add r1, r0, #1
            (0x1808, InstrOp::Add),        // add r0, r1, r0
            (0x1E28, InstrOp::Sub),        // sub r0, r5, #0
            (0x1A08, InstrOp::Sub),        // sub r0, r1, r0
            (0x4240, InstrOp::Rsb),        // negs r0, r0 (decodes as rsb #0)
            (0x4140, InstrOp::Adc),        // adcs r0, r0
            (0xEB6A_0A4A, InstrOp::Sbc),   // sbc.w r10, r10, r10, lsl #1
            (0x4008, InstrOp::And),        // ands r0, r1
            (0x4308, InstrOp::Orr),        // orrs r0, r1
            (0x4048, InstrOp::Eor),        // eors r0, r1
            (0x4388, InstrOp::Bic),        // bics r0, r1
            (0xEA62_0103, InstrOp::Orn),   // orn r1, r2, r3
            (0x4208, InstrOp::Tst),        // tst r0, r1
            (0xEA91_0F03, InstrOp::Teq),   // teq r1, r3
            (0x2B03, InstrOp::Cmp),        // cmp r3, #3
            (0xF111_0F01, InstrOp::Cmn),   // cmn r1, #1
            (0x0060, InstrOp::Shift),      // lsl immediate form
            (0x0860, InstrOp::Shift),      // lsr immediate form
            (0x1060, InstrOp::Shift),      // asr immediate form
            (0xEA4F_74F4, InstrOp::Shift), // mov.w r4, r4, ror #31
            (0xFA02_F103, InstrOp::Shift), // lsl.w r1, r2, r3
            (0xF2C0_41D2, InstrOp::Movt),  // movt r1, #1234
            (0xBF00, InstrOp::Nop),        // nop
            // The seven zmu decode arms that had no row of their own, one row
            // each, labelled from arm-linux-gnueabihf-as + objdump receipts (2026-12-01).
            // Each row's registers differ so a params list bound to the wrong field is
            // visible in the decode probe, never all-r0.
            (0xF042_0234, InstrOp::Orr),   // orr.w r2, r2, #52
            (0xF023_0312, InstrOp::Bic),   // bic.w r3, r3, #18
            (0xF095_0F7A, InstrOp::Teq),   // teq r5, #122
            (0xF164_043C, InstrOp::Sbc),   // sbc.w r4, r4, #60
            (0xFA21_F104, InstrOp::Shift), // lsr.w r1, r1, r4
            (0xFA43_F306, InstrOp::Shift), // asr.w r3, r3, r6
            (0xEBC2_0103, InstrOp::Rsb),   // rsb r1, r2, r3
        ];
        for (item, want_op) in cases {
            let (coverage, op) = coverage_of_single(item);
            assert_eq!(op, want_op, "{item:#06x} decoded to the wrong operation");
            assert_eq!(
                coverage,
                Coverage::Covered,
                "{item:#06x} ({want_op:?}) is on the covered list"
            );
        }
    }

    #[test]
    fn a_smaller_plan_allowance_ends_the_block_at_the_plan_cap() {
        // Cap is the plan's allowance, not only the builder's 32: `Cpu::plan_block(max)`
        // stops its walk at `max` with `PlanStop::Cap`. Over plain movs the builder finds
        // no branch and no fallback, so the block ends `Cap` holding exactly the
        // allowance, and the fetch address after the last built instruction is the next
        // halfword — the block is cut, not half-fetched.
        let items: Vec<u32> = (0..20)
            .map(|i| if i % 2 == 0 { 0x2001 } else { 0x2102 })
            .collect();
        let mut cpu = cpu(&code(&items));
        let plan = cpu.plan_block(8);
        assert!(
            matches!(plan.stop, PlanStop::Cap),
            "the walk itself stopped at the smaller allowance"
        );
        let block = build(&plan).expect("plain movs build");
        assert_eq!(
            block.instructions.len(),
            8,
            "the block holds exactly the allowance"
        );
        assert_eq!(
            block.end,
            BlockEnd::Cap,
            "the plan's cap is the block's end"
        );
        assert_eq!(block.instructions[7].address, CODE + 14);
        assert_eq!(block.instructions[7].address + 2, CODE + 16, "next fetch");
    }

    #[test]
    fn a_data_form_naming_sp_or_pc_falls_back() {
        // Every row is a covered family naming SP or PC, so §5 refuses the form.
        // The SP-immediate rows are the three distinct encodings (each label verified
        // with arm-linux-gnueabihf-objdump): `add sp, #8` (0xB002), `add r0, sp, #8`
        // (0xA802) and `sub sp, #8` (0xB082) — bit 7 selects add from sub inside 0xB0xx.
        let cases: [(u32, &str); 7] = [
            (0x4668, "mov r0, sp"),
            (0x468D, "mov sp, r1"),
            (0x45EB, "cmp r11, sp"),
            (0xB002, "add sp, #8"),
            (0xA802, "add r0, sp, #8"),
            (0xB082, "sub sp, #8"),
            (0xF04F_0D00, "mov sp, #0"),
        ];
        for (item, name) in cases {
            let (coverage, op) = coverage_of_single(item);
            assert_eq!(
                (coverage, op),
                (Coverage::EndsBlock, data_op_of(item)),
                "{name}: a {op:?} form naming SP or PC must hand back to the interpreter"
            );
        }
    }

    /// The operation the data-form rows above decode to, asserted to sit on the covered
    /// list by operation alone: the rows then refuse only because their encoding names
    /// SP or PC, so a decoder change cannot quietly turn the refusal into a no-op.
    fn data_op_of(item: u32) -> InstrOp {
        let op = match item {
            0x4668 | 0x468D | 0xF04F_0D00 => InstrOp::Mov,
            0x45EB => InstrOp::Cmp,
            0xB002 | 0xA802 => InstrOp::Add,
            0xB082 => InstrOp::Sub,
            _ => unreachable!("row {item:#x} is not in the table"),
        };
        assert!(
            is_covered(&InstrShape {
                op,
                names_sp_or_pc: false
            }),
            "row {item:#x} must stay on the covered list by operation alone"
        );
        op
    }

    #[test]
    fn a_form_outside_the_covered_list_ends_the_block() {
        let cases: [(u32, &str); 10] = [
            (0x4801, "ldr r0, [pc, #4]"),
            (0xB500, "push {lr}"),
            (0xF3EF_8100, "mrs r1, apsr"),
            (0xBF28, "it cs"),
            (0xDF00, "svc #0"),
            (0xB662, "cpsie i"),
            (0xFB02_F103, "mul r1, r2, r3"),
            (0xEA4F_0132, "mov.w r1, r2, rrx"),
            (0xA001, "adr r0, #4"),
            (0xDE00, "udf #0"),
        ];
        for (item, name) in cases {
            let (coverage, op) = coverage_of_single(item);
            assert_eq!(
                (coverage, op),
                (Coverage::EndsBlock, InstrOp::Other),
                "{name} is not on the covered list"
            );
        }
    }

    #[test]
    fn every_covered_branch_form_ends_its_block_as_a_terminator() {
        // [mov, branch, mov]: the block is the mov and the branch, and the trailing mov
        // (which would decode and stay if the walk ignored ends) never appears.
        let cases: [(u32, InstrOp, u32); 8] = [
            (0xE7FE, InstrOp::Branch, 3),
            (0xF000_B800, InstrOp::Branch, 3), // b.w
            (0xD000, InstrOp::BranchCond, 3),  // beq
            (0xF000_F800, InstrOp::BranchLink, 4),
            (0x4770, InstrOp::BranchExchange, 3),     // bx lr
            (0x4780, InstrOp::BranchLinkRegister, 3), // blx r0
            (0xB100, InstrOp::CompareZero, 1),        // cbz
            (0xB900, InstrOp::CompareNonZero, 1),     // cbnz
        ];
        for (item, want_op, taken_cycles) in cases {
            let (_cpu, built) = build_of(&[0x2001, item, 0x2002], 32);
            let block = built.expect("the mov and the branch build a block");
            assert_eq!(
                block.end,
                BlockEnd::Branch,
                "{item:#06x} is a branch: it ends the block"
            );
            assert_eq!(
                block.instructions.len(),
                2,
                "{item:#06x}: the trailing mov must not join the block"
            );
            assert_eq!(
                block.instructions[1].coverage,
                Coverage::Covered,
                "{item:#06x} is a covered terminator"
            );
            assert_eq!(block.instructions[0].address, CODE);
            assert_eq!(block.instructions[1].address, CODE + 2);
            assert_eq!(
                block.instructions[1].instr.shape().op,
                want_op,
                "{item:#06x} decoded to the wrong operation"
            );
            assert_eq!(
                block.static_cycles,
                1 + taken_cycles,
                "{item:#06x}: the sum carries the mov plus the terminator's taken cost"
            );
        }
    }

    #[test]
    fn the_block_stops_at_the_cap_and_the_thirty_third_instruction_is_never_built() {
        // Alternating movs r0 (#1) and movs r1 (#2) so even and odd slots are different
        // encodings, then a bne that would end the block if the builder ran past the cap;
        // 40 are asked for so the truncation is the builder's, not the plan's.
        let mut items: Vec<u32> = (0..34)
            .map(|i| if i % 2 == 0 { 0x2001 } else { 0x2102 })
            .collect();
        items.push(0xD1FE); // bne .
        let (_cpu, built) = build_of(&items, 40);
        let block = built.expect("34 movs build");
        assert_eq!(block.instructions.len(), BLOCK_CAP);
        assert_eq!(block.end, BlockEnd::Cap);
        assert_eq!(block.instructions[31].address, CODE + 62);
        assert_eq!(
            block.instructions[31].address % 4,
            2,
            "slot 31 is an odd slot"
        );
        assert_eq!(
            block.instructions[30].address % 4,
            0,
            "slot 30 is an even slot"
        );
        assert!(
            block
                .instructions
                .iter()
                .all(|p| p.coverage == Coverage::Covered),
            "the capped block holds only native instructions"
        );
        assert_eq!(block.static_cycles, 32);
        assert!(!block.needs_thread_mode);
    }

    #[test]
    fn the_first_uncovered_instruction_is_the_last_thing_in_the_block() {
        // add, mov, ldr, bx: the ldr ends the block and is included; the bx behind it is
        // never reached, so it neither joins the block nor raises the mode flag.
        let (_cpu, built) = build_of(&[0x1C41, 0x2001, 0x4801, 0x4770], 32);
        let block = built.expect("the two covered instructions build");
        assert_eq!(
            block
                .instructions
                .iter()
                .map(|p| p.coverage)
                .collect::<Vec<_>>(),
            vec![Coverage::Covered, Coverage::Covered, Coverage::EndsBlock]
        );
        assert_eq!(block.instructions[2].address, CODE + 4);
        assert_eq!(block.end, BlockEnd::Fallback);
        assert_eq!(
            block.static_cycles, 2,
            "the fallback instruction charges nothing"
        );
        assert!(
            !block.needs_thread_mode,
            "a bx behind the handback point is not in the block"
        );
    }

    #[test]
    fn the_static_sum_is_the_table_sum_and_a_taken_branch_leg_matches_the_interpreter() {
        // Hand-computed: movs, movs, add, cmp charge 4, the taken beq charges 3 — 7. The
        // same program on per-instruction steps must bill exactly the same 7.
        let (mut cpu, built) = build_of(
            &[
                0x2001, // movs r0, #1
                0x2102, // movs r1, #2
                0x1808, // add r0, r1, r0  -> 3
                0x2803, // cmp r0, #3      -> Z set
                0xD002, // beq forward     -> taken
            ],
            32,
        );
        let block = built.expect("four data forms and a beq build");
        // Hand-computed: four data forms at 1 each, plus the taken beq at 3.
        assert_eq!(block.static_cycles, 7);
        assert_eq!(block.end, BlockEnd::Branch);
        for _ in 0..5 {
            assert!(cpu.step().is_none(), "no fault stepping the program");
        }
        assert_eq!(
            cpu.cycle_count(),
            u64::from(block.static_cycles),
            "the interpreter's own charge for the taken leg equals the static sum"
        );
        assert_eq!(cpu.instruction_count(), 5);
    }

    #[test]
    fn the_static_sum_bounds_the_interpreter_charge_when_the_branch_is_not_taken() {
        // Same program, `bne` where the flags say taken-not: the interpreter bills 1 for
        // the declined branch, so it charges 5 while the block's sum stays 7. The sum is
        // the guard's upper bound, and this is the leg that shows it is not the bill.
        let (mut cpu, built) = build_of(
            &[0x2001, 0x2102, 0x1808, 0x2803, 0xD102], // bne forward: not taken
            32,
        );
        let block = built.expect("four data forms and a bne build");
        assert_eq!(block.static_cycles, 7);
        for _ in 0..5 {
            assert!(cpu.step().is_none(), "no fault stepping the program");
        }
        assert_eq!(cpu.cycle_count(), 5, "the declined leg bills 1, not 3");
    }

    #[test]
    fn a_call_block_charges_the_link_form_taken_cost() {
        let (mut cpu, built) = build_of(&[0x2001, 0xF000_F800], 32);
        let block = built.expect("movs and bl build");
        assert_eq!(block.static_cycles, 1 + 4);
        assert!(!block.needs_thread_mode, "BL is not a BX/BLX register form");
        assert!(cpu.step().is_none(), "movs executes without fault");
        assert!(cpu.step().is_none(), "bl executes without fault");
        assert_eq!(cpu.cycle_count(), 5);
    }

    #[test]
    fn a_branch_exchange_leg_bills_its_taken_cost_on_the_interpreter() {
        // movs (1) + `bx lr` taken (3) = 4, billed the same by the interpreter's own
        // steps as by the table, so a fork cost change breaks this test, not a comment.
        // Two steps only: pc lands on the branch target and stays there.
        let (mut cpu, built) = build_of(&[0x2001, 0x4770], 32);
        let block = built.expect("movs and bx lr build");
        assert_eq!(block.static_cycles, 4);
        assert!(cpu.step().is_none(), "movs executes without fault");
        assert!(cpu.step().is_none(), "bx lr executes without fault");
        assert_eq!(cpu.cycle_count(), u64::from(block.static_cycles));
    }

    #[test]
    fn a_compare_zero_leg_bills_one_cycle_whether_taken_or_declined() {
        // 0xB108 is `cbz r0, +2` (arm-linux-gnueabihf-objdump target 0x6 from 0). With
        // r0 = 0 the branch is taken: `exec_cbz` (branch.rs:113-118) targets
        // `get_r(PC)` + imm32, and `get_r(PC)` returns the stored pc plus 4
        // (register.rs:184), so from the cbz at CODE + 2 the landing is
        // (CODE + 2) + 4 + 2 = CODE + 8. With r0 = 1 it declines (pc falls to CODE + 4,
        // the next instruction). Both legs step movs (1) plus the branch (1) = 2,
        // matching the table.
        let (mut cpu, built) = build_of(&[0x2000, 0xB108], 32);
        let block = built.expect("movs and taken cbz build");
        assert_eq!(block.static_cycles, 2);
        assert!(cpu.step().is_none(), "movs executes without fault");
        assert!(cpu.step().is_none(), "cbz executes without fault");
        assert_eq!(cpu.pc(), CODE + 8, "the taken leg jumped");
        assert_eq!(cpu.cycle_count(), u64::from(block.static_cycles));

        let (mut cpu, built) = build_of(&[0x2001, 0xB108], 32);
        let block = built.expect("movs and declined cbz build");
        assert_eq!(block.static_cycles, 2);
        assert!(cpu.step().is_none(), "movs executes without fault");
        assert!(cpu.step().is_none(), "cbz executes without fault");
        assert_eq!(cpu.pc(), CODE + 4, "the declined leg fell through");
        assert_eq!(cpu.cycle_count(), u64::from(block.static_cycles));
    }

    /// Set the flags of a machine that has not run yet, and one register.
    fn set_flags_and_r0(cpu: &mut Cpu, flags: u8, r0: u32) {
        let mut context = cpu.block_enter();
        context.n = flags & 8 != 0;
        context.z = flags & 4 != 0;
        context.c = flags & 2 != 0;
        context.v = flags & 1 != 0;
        context.r[0] = r0;
        cpu.block_exit(context, 0, 0);
    }

    #[test]
    fn a_terminator_costs_what_the_interpreter_bills_for_the_outcome_that_happened() {
        // (encoding, flags NZCV, r0, taken, what the form is). Every branch form, every
        // outcome it can have outside an IT block: the table is read against the
        // interpreter's own charge for one step of the branch.
        let cases: [(u32, u8, u32, bool, &str); 16] = [
            (0xE002, 0b0000, 0, true, "b.n"),
            (0xE002, 0b1111, 7, true, "b.n with every flag set"),
            (0xF000_B800, 0b0101, 0, true, "b.w"),
            (0xD000, 0b0100, 0, true, "beq.n, Z set"),
            (0xD000, 0b0000, 0, false, "beq.n, Z clear"),
            (0xD100, 0b0100, 0, false, "bne.n, Z set"),
            (0xD100, 0b0000, 0, true, "bne.n, Z clear"),
            (0xF000_8000, 0b0100, 0, true, "beq.w, Z set"),
            (0xF000_8000, 0b0000, 0, false, "beq.w, Z clear"),
            (0xF000_F800, 0b0000, 0, true, "bl"),
            (0x4770, 0b0000, 0, true, "bx lr"),
            (0x4780, 0b1010, 0x0800_1001, true, "blx r0"),
            (0xB100, 0b0000, 0, true, "cbz r0, r0 zero"),
            (0xB100, 0b0000, 5, false, "cbz r0, r0 not zero"),
            (0xB900, 0b0000, 0, false, "cbnz r0, r0 zero"),
            (0xB900, 0b0000, 5, true, "cbnz r0, r0 not zero"),
        ];
        for (item, flags, r0, taken, name) in cases {
            let (mut cpu, built) = build_of(&[item], 1);
            let block = built.expect("one branch builds a block");
            let op = block.instructions[0].instr.shape().op;
            set_flags_and_r0(&mut cpu, flags, r0);
            let before = cpu.cycle_count();
            let fall_through = cpu.pc() + if item > 0xFFFF { 4 } else { 2 };
            assert!(cpu.step().is_none(), "{name}");
            let billed = (cpu.cycle_count() - before) as u32;
            assert_eq!(billed, terminator_cycles(op, taken), "{name}: the bill");
            let went = cpu.pc() != fall_through;
            // The 32-bit forms here have offset 0, which lands on the next instruction.
            let cbz = matches!(op, InstrOp::CompareZero | InstrOp::CompareNonZero);
            if item <= 0xFFFF && !cbz {
                assert_eq!(went, taken, "{name}: taken as the case says");
            }
        }
        // The taken cost is the one the block's sum charges.
        for op in [
            InstrOp::Branch,
            InstrOp::BranchCond,
            InstrOp::BranchLink,
            InstrOp::BranchExchange,
            InstrOp::BranchLinkRegister,
            InstrOp::CompareZero,
            InstrOp::CompareNonZero,
        ] {
            assert_eq!(terminator_cycles(op, true), op_cycles(op), "{op:?}");
        }
    }

    #[test]
    fn every_prefix_of_a_block_has_a_cycle_sum() {
        let (_cpu, built) = build_of(&[0x2001, 0x2102, 0x1808, 0x2803, 0xD002], 32);
        let block = built.expect("four data forms and a beq build");
        assert_eq!(block.static_cycles, 7);
        for count in 0..=4 {
            assert_eq!(block.cycles_before(count), count as u32, "{count}");
        }
        assert_eq!(
            block.cycles_before(5),
            7,
            "the whole block, the terminator at its taken cost"
        );
        // A bl is 4 cycles, so the body of a block ending in one is the rest.
        let (_cpu, built) = build_of(&[0x2001, 0xF000_F800], 32);
        let block = built.expect("movs and bl build");
        assert_eq!(block.cycles_before(1), 1);
        assert_eq!(block.cycles_before(2), 5);
        // A fallback instruction at the end charges nothing and is not part of any prefix sum.
        let (_cpu, built) = build_of(&[0x2001, 0x4801], 32);
        let block = built.expect("movs and ldr build");
        assert_eq!(block.cycles_before(1), 1);
        assert_eq!(block.cycles_before(2), 1);
    }

    #[test]
    fn an_empty_plan_builds_no_block() {
        let mut cpu = cpu(&code(&[0x2001]));
        let plan = cpu.plan_block(0);
        assert!(plan.code.is_empty());
        assert_eq!(build(&plan), None, "nothing to build from no instructions");
    }

    #[test]
    fn a_plan_whose_first_instruction_is_uncovered_builds_only_the_fallback() {
        let (_cpu, built) = build_of(&[0x4801], 32);
        let block = built.expect("the fallback alone is still a block");
        assert_eq!(block.instructions.len(), 1);
        assert_eq!(block.instructions[0].coverage, Coverage::EndsBlock);
        assert_eq!(block.instructions[0].address, CODE);
        assert_eq!(block.end, BlockEnd::Fallback);
        assert_eq!(block.static_cycles, 0);
        assert!(!block.needs_thread_mode);
    }

    #[test]
    fn a_refused_plan_ends_the_block_at_the_refusal_without_cost() {
        // The reset vector must point inside the image, so the program reaches its code
        // by branching: `ldr r0, [pc, #4]` reads the literal word at CODE + 8, the same
        // position the core's `describe_next_survives_a_fetch_fault` test uses, `bx r0`
        // lands at the AXI SRAM's last whole halfword, and the two nops loaded there are
        // followed by the first halfword of a 32-bit instruction whose second halfword
        // would sit just past 0x2408_0000 — the ground a plain map leaves unmapped.
        const RAM: u32 = 0x2407_FFFA;
        let mut cpu = cpu(&code(&[
            0x4801, // ldr r0, [pc, #4] -> the literal word at CODE + 8
            0x4700, // bx r0
            0xE7FE, // filler (never stepped: bx leaves at the second instruction)
            0x0000, // filler, keeping the literal 4-aligned
            0xFFFA, // literal low half of 0x2407_FFFA
            0x2407, // literal high half
        ]));
        cpu.memory()
            .load(RAM, &[0x00, 0xBF, 0x00, 0xBF, 0x4F, 0xF0])
            .expect("load into the RAM region");
        assert!(cpu.step().is_none(), "ldr executes without fault");
        assert!(cpu.step().is_none(), "bx executes without fault");
        assert_eq!(cpu.pc(), RAM);
        let plan = cpu.plan_block(32);
        assert_eq!(plan.code.len(), 2);
        let block = build(&plan).expect("the two nops build");
        assert_eq!(
            block
                .instructions
                .iter()
                .map(|p| p.coverage)
                .collect::<Vec<_>>(),
            vec![Coverage::Covered, Coverage::Covered]
        );
        assert_eq!(
            block.end,
            BlockEnd::Refused {
                addr: 0x2408_0000,
                window: PlanWindow::Unmapped
            }
        );
        assert_eq!(block.static_cycles, 2);
    }

    #[test]
    fn a_block_naming_bx_or_blx_register_requires_thread_mode() {
        for item in [0x4770u32, 0x4780] {
            let (_cpu, built) = build_of(&[0x2001, item], 32);
            let block = built.expect("mov and branch build");
            assert!(
                block.needs_thread_mode,
                "{item:#06x} writes PC from a register: the block needs thread mode"
            );
            assert_eq!(block.end, BlockEnd::Branch);
        }
    }

    #[test]
    fn a_bx_or_blx_naming_sp_or_pc_is_refused() {
        // Each row names PC or SP as the branch target (each encoding labelled with
        // arm-linux-gnueabihf-objdump). The builder hands these to the interpreter: a
        // naming-PC branch reads its target as the stored pc plus 4, which a block's
        // register file does not carry, and naming SP is the builder's narrowing of the
        // BX/BLX register forms — refusal costs coverage, never correctness. The block
        // ends at the row and the mode flag stays down: the interpreter owns the step.
        let cases: [(u32, &str); 4] = [
            (0x4768, "bx sp"),
            (0x4778, "bx pc"),
            (0x47E8, "blx sp"),
            (0x47F8, "blx pc"),
        ];
        for (item, name) in cases {
            let (_cpu, built) = build_of(&[0x2001, item, 0x2002], 32);
            let block = built.expect("the mov and the branch build");
            assert_eq!(
                block
                    .instructions
                    .iter()
                    .map(|p| p.coverage)
                    .collect::<Vec<_>>(),
                vec![Coverage::Covered, Coverage::EndsBlock],
                "{name}: the naming branch is the last thing in the block"
            );
            assert_eq!(
                block.end,
                BlockEnd::Fallback,
                "{name}: the block ends in the handback, not in a native branch"
            );
            assert!(
                !block.needs_thread_mode,
                "{name}: a refused branch raises no mode requirement"
            );
            assert_eq!(block.static_cycles, 1, "{name}: only the movs is native");
        }
    }

    #[test]
    fn a_block_without_a_register_pc_write_needs_no_mode() {
        // bl: PC from an immediate.
        let (_cpu, built) = build_of(&[0x2001, 0xF000_F800], 32);
        assert!(!built.expect("bl block").needs_thread_mode);
        // cbz: PC from an immediate too.
        let (_cpu, built) = build_of(&[0xB100], 32);
        assert!(!built.expect("cbz block").needs_thread_mode);
        // A fallback-only block: no native branch at all.
        let (_cpu, built) = build_of(&[0x4801], 32);
        assert!(!built.expect("fallback block").needs_thread_mode);
    }
}
