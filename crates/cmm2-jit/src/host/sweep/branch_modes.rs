//! The branch legs that depend on the mode and on what is not a branch: handler mode, which
//! the runner refuses for `BX` and `BLX` register, the BLX immediate encoding, which this chip
//! does not have, and what the branch rows reach.

use super::super::native::Exit;
use super::branches::{Met, branch_block, branch_cases, run_branch_row};
use super::*;
use crate::block::BlockEnd;
use branch_rows::BRANCH_ROWS;
use cmm2_core::{BranchCondition, BranchKind, BranchOperands};

/// Put the machine in handler mode the way a program does: run `svc #0`.
fn enter_handler(cpu: &mut Cpu) {
    step_at(cpu, SVC_AT);
    assert!(cpu.mask_state().handler_mode, "svc enters the handler");
}

/// What a refused run must leave alone.
fn untouched(cpu: &mut Cpu) -> (State, (u64, u64, u8, String)) {
    (state_of(cpu), side_facts(cpu))
}

#[test]
fn in_handler_mode_a_block_naming_bx_or_blx_register_is_refused_and_every_other_runs() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    enter_handler(&mut pair.interpreter);
    enter_handler(&mut pair.native);
    let mut met = Met::default();
    let (mut refused, mut ran) = (0, 0);
    for index in 0..BRANCH_ROWS.len() {
        let pc = BRANCH_START + SLOT * index as u32;
        let (block, d) = branch_block(&mut pair.native, pc);
        if !matches!(d.kind, BranchKind::Register { .. }) {
            assert!(!block.needs_thread_mode, "row {index}");
            run_branch_row(&mut pair, index, &mut met);
            ran += 1;
            continue;
        }
        assert!(block.needs_thread_mode, "row {index}");
        let code = compile(&mut pair.pool, &block).expect("compiles");
        for case in branch_cases(&d) {
            let before = state_for(&case, pc);
            set_state(&mut pair.native, &before);
            let snapshot = untouched(&mut pair.native);
            let result = code.run(&mut pair.native);
            assert!(
                matches!(result, Err(NativeError::HandlerMode)),
                "row {index} from {before:x?}: {result:?}"
            );
            assert_eq!(
                untouched(&mut pair.native),
                snapshot,
                "row {index}: nothing moved"
            );
            refused += 1;
        }
    }
    assert!(pair.native.mask_state().handler_mode);
    assert!(refused > 1000 && ran > 80, "refused {refused}, ran {ran}");
}

#[test]
fn a_bx_lr_in_handler_mode_is_the_exception_return_the_interpreter_makes() {
    // What the refusal keeps off the generated code: with LR as `svc` left it, `bx lr` in
    // handler mode pops the frame and returns to thread mode, which the interpreter does and a
    // native branch would not.
    let _guard = pool::test_lock();
    let mut pair = pair();
    enter_handler(&mut pair.interpreter);
    enter_handler(&mut pair.native);
    let mut cpu = machine(&image());
    let index = (0..BRANCH_ROWS.len())
        .find(|i| {
            let d = branch_block(&mut cpu, BRANCH_START + SLOT * *i as u32).1;
            d.kind
                == BranchKind::Register {
                    rm: 14,
                    link: false,
                }
        })
        .expect("a bx lr row");
    let pc = BRANCH_START + SLOT * index as u32;
    for machine in [&mut pair.interpreter, &mut pair.native] {
        let mut context = machine.block_enter();
        context.pc = pc;
        machine.block_exit(context, 0, 0);
    }
    let (block, _) = branch_block(&mut pair.native, pc);
    let code = compile(&mut pair.pool, &block).unwrap();
    assert!(matches!(
        code.run(&mut pair.native),
        Err(NativeError::HandlerMode)
    ));
    for machine in [&mut pair.interpreter, &mut pair.native] {
        assert_eq!(machine.step(), None);
        assert!(
            !machine.mask_state().handler_mode,
            "the return left handler mode"
        );
    }
    assert_eq!(agree(&mut pair.interpreter, &mut pair.native), Ok(()));
}

#[test]
fn a_block_that_does_not_name_bx_or_blx_register_needs_no_mode() {
    // A block of data forms runs in handler mode as it does in thread mode.
    let _guard = pool::test_lock();
    let mut pair = pair();
    enter_handler(&mut pair.interpreter);
    enter_handler(&mut pair.native);
    let mut at = state_of(&mut pair.interpreter);
    at.regs[15] = CODE;
    set_state(&mut pair.interpreter, &at);
    let block = one_instruction_block(&mut pair.native, CODE); // movs r0, #1
    assert!(!block.needs_thread_mode);
    let code = compile(&mut pair.pool, &block).unwrap();
    assert_eq!(pair.interpreter.step(), None);
    assert!(code.run(&mut pair.native).is_ok());
    assert_eq!(agree(&mut pair.interpreter, &mut pair.native), Ok(()));
}

#[test]
fn the_blx_immediate_encoding_is_not_covered_and_the_interpreter_raises_its_fault() {
    // 0xF000 0xE802 is the BLX immediate encoding. This chip has no such instruction (the
    // ARMv7-M manual allocates only B and BL in that space), so the core decodes it as UDF.
    let _guard = pool::test_lock();
    let mut pair = pair();
    const RAM: u32 = 0x2400_0000;
    let program: Vec<u8> = [0x2001u16, 0xF000, 0xE802, 0xE7FE]
        .iter()
        .flat_map(|h| h.to_le_bytes())
        .collect();
    for cpu in [&mut pair.interpreter, &mut pair.native] {
        cpu.memory().load(RAM, &program).unwrap();
        let mut at = state_of(cpu);
        at.regs[15] = RAM;
        set_state(cpu, &at);
    }
    let plan = pair.native.plan_block(32);
    let block = build_with(&plan, 32).expect("a block");
    // The movs is native, and the encoding ends the block as its last, uncovered entry.
    assert_eq!(block.instructions.len(), 2);
    assert_eq!(block.instructions[0].coverage, Coverage::Covered);
    assert_eq!(block.instructions[1].coverage, Coverage::EndsBlock);
    assert_eq!(block.instructions[1].address, RAM + 2);
    assert_eq!(block.end, BlockEnd::Fallback);
    assert_eq!(block.static_cycles, 1);
    let instr = block.instructions[1].instr;
    assert_eq!(instr.shape().op, cmm2_core::InstrOp::Other);
    assert_eq!(instr.operands(), None);
    assert_eq!(instr.branch_operands(), None);
    // The runner never makes native code of it, and runs the covered part alone.
    assert!(matches!(
        compile(&mut pair.pool, &block),
        Err(NativeError::Emit(EmitError::NotNative { index: 1 }))
    ));
    let prefix = BuiltBlock {
        instructions: block.instructions[..1].to_vec(),
        end: BlockEnd::Cap,
        static_cycles: 1,
        needs_thread_mode: false,
    };
    assert_eq!(
        run_native_block(&mut pair.native, &prefix, &mut pair.pool).unwrap(),
        Exit::Finished
    );
    assert_eq!(pair.interpreter.step(), None, "movs");
    assert_eq!(agree(&mut pair.interpreter, &mut pair.native), Ok(()));
    // The interpreter raises what the chip raises: an undefined instruction. Both machines
    // do the same.
    let (a, b) = (pair.interpreter.step(), pair.native.step());
    assert_eq!(a, b);
    let fault = a.expect("the encoding faults");
    assert_eq!(fault.pc, RAM + 2, "{fault:?}");
    // UsageFault is not enabled, so the undefined instruction escalates to a HardFault.
    assert!(fault.description.contains("fault=UndefInstr"), "{fault:?}");
    assert_eq!(agree(&mut pair.interpreter, &mut pair.native), Ok(()));
}

#[test]
fn the_branch_rows_reach_every_form_the_sweep_claims_to_cover() {
    let mut cpu = machine(&image());
    let rows: Vec<(u32, BranchOperands)> = (0..BRANCH_ROWS.len())
        .map(|i| {
            let pc = BRANCH_START + SLOT * i as u32;
            (pc, branch_block(&mut cpu, pc).1)
        })
        .collect();
    let has = |f: &dyn Fn(&BranchOperands) -> bool| rows.iter().any(|(_, d)| f(d));
    let jump = |size: u8, offset: i32| {
        has(&|d| d.size == size && matches!(d.kind, BranchKind::Jump { offset: o } if o == offset))
    };
    let link =
        |offset: i32| has(&|d| matches!(d.kind, BranchKind::Link { offset: o } if o == offset));
    let conditional = |size: u8, offset: i32| {
        has(&|d| {
            d.size == size
                && matches!(d.kind, BranchKind::Conditional { offset: o, .. } if o == offset)
        })
    };
    // The ends of each form's range, from the architecture's field widths.
    assert!(jump(2, 2046) && jump(2, -2048), "B T2 ends");
    assert!(jump(4, 0xFF_FFFE) && jump(4, -0x100_0000), "B T4 ends");
    assert!(link(0xFF_FFFE) && link(-0x100_0000), "BL ends");
    assert!(
        conditional(2, 254) && conditional(2, -256),
        "B<cond> T1 ends"
    );
    assert!(
        conditional(4, 0xF_FFFE) && conditional(4, -0x10_0000),
        "B<cond> T3 ends"
    );
    assert!(
        has(&|d| matches!(d.kind, BranchKind::CompareZero { offset: 126, .. }))
            && has(&|d| matches!(d.kind, BranchKind::CompareZero { offset: 0, .. })),
        "CBZ and CBNZ ends"
    );
    // Both lengths, every condition, both directions.
    for size in [2u8, 4] {
        for cond in [
            BranchCondition::Eq,
            BranchCondition::Ne,
            BranchCondition::Cs,
            BranchCondition::Cc,
            BranchCondition::Mi,
            BranchCondition::Pl,
            BranchCondition::Vs,
            BranchCondition::Vc,
            BranchCondition::Hi,
            BranchCondition::Ls,
            BranchCondition::Ge,
            BranchCondition::Lt,
            BranchCondition::Gt,
            BranchCondition::Le,
        ] {
            for forward in [true, false] {
                assert!(
                    has(&|d| d.size == size
                        && matches!(d.kind, BranchKind::Conditional { cond: c, offset }
                            if c == cond && (offset > 0) == forward)),
                    "{size}-byte b{cond:?}, forward {forward}"
                );
            }
        }
    }
    // Targets across a 4 KiB boundary and across a 1 MiB boundary, both directions, for the
    // 32-bit forms, at the addresses the rows really sit at.
    let crossings = |shift: u32, forward: bool| {
        rows.iter().any(|(pc, d)| {
            let offset = match d.kind {
                BranchKind::Jump { offset }
                | BranchKind::Link { offset }
                | BranchKind::Conditional { offset, .. } => offset,
                _ => return false,
            };
            let base = pc.wrapping_add(4);
            let target = base.wrapping_add_signed(offset);
            d.size == 4 && (offset > 0) == forward && base >> shift != target >> shift
        })
    };
    for shift in [12, 20] {
        for forward in [true, false] {
            assert!(
                crossings(shift, forward),
                "shift {shift}, forward {forward}"
            );
        }
    }
    // The registers a register branch names: low, high, and lr, for both forms.
    for (link, regs) in [
        (false, [0u8, 1, 5, 8, 12, 14]),
        (true, [0, 3, 7, 11, 12, 14]),
    ] {
        for rm in regs {
            assert!(
                has(
                    &|d| matches!(d.kind, BranchKind::Register { rm: r, link: l }
                    if r == rm && l == link)
                ),
                "no row for rm {rm}, link {link}"
            );
        }
    }
    // Every register a compare-and-branch can test, both forms.
    for rn in 0u8..8 {
        for if_zero in [true, false] {
            assert!(
                has(
                    &|d| matches!(d.kind, BranchKind::CompareZero { rn: r, if_zero: z, .. }
                    if r == rn && z == if_zero)
                ),
                "no row for rn {rn}, if_zero {if_zero}"
            );
        }
    }
}

/// The register branches of the rows, as the encodings the rows hold.
fn register_rows() -> Vec<u32> {
    let mut cpu = machine(&image());
    (0..BRANCH_ROWS.len())
        .filter(|i| {
            let d = branch_block(&mut cpu, BRANCH_START + SLOT * *i as u32).1;
            matches!(d.kind, BranchKind::Register { .. })
        })
        .map(|i| BRANCH_ROWS[i])
        .collect()
}

#[test]
fn the_refusal_in_handler_mode_does_not_depend_on_the_address_of_the_block() {
    // The rows sit at word-aligned addresses. Each register branch is put as well at a
    // halfword that is not word-aligned (bit 1 of the address set), in RAM, and refused there.
    const RAM: u32 = 0x2400_0300;
    let _guard = pool::test_lock();
    let mut pair = pair();
    enter_handler(&mut pair.interpreter);
    enter_handler(&mut pair.native);
    let rows = register_rows();
    assert_eq!(rows.len(), 12);
    let mut refused = 0;
    for (k, row) in rows.iter().enumerate() {
        let pc = RAM + 4 * k as u32 + 2;
        assert_eq!(pc & 3, 2);
        let bytes: Vec<u8> = (*row as u16)
            .to_le_bytes()
            .into_iter()
            .chain(0xE7FEu16.to_le_bytes())
            .collect();
        pair.native.memory().load(pc, &bytes).unwrap();
        let (block, d) = branch_block(&mut pair.native, pc);
        assert_eq!(d.size, 2);
        let code = compile(&mut pair.pool, &block).expect("compiles");
        for case in branch_cases(&d) {
            let before = state_for(&case, pc);
            set_state(&mut pair.native, &before);
            let snapshot = (state_of(&mut pair.native), side_facts(&pair.native));
            let result = code.run(&mut pair.native);
            assert!(
                matches!(result, Err(NativeError::HandlerMode)),
                "{pc:#x} from {before:x?}: {result:?}"
            );
            assert_eq!(
                (state_of(&mut pair.native), side_facts(&pair.native)),
                snapshot
            );
            refused += 1;
        }
    }
    assert!(refused > 150, "{refused}");
}

#[test]
fn a_block_made_by_hand_with_a_bx_and_no_mode_flag_is_still_refused_in_handler_mode() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    enter_handler(&mut pair.interpreter);
    enter_handler(&mut pair.native);
    let index = (0..BRANCH_ROWS.len())
        .find(|i| BRANCH_ROWS[*i] == 0x4770)
        .expect("a bx lr row");
    let pc = BRANCH_START + SLOT * index as u32;
    let (mut block, _) = branch_block(&mut pair.native, pc);
    assert!(block.needs_thread_mode);
    block.needs_thread_mode = false;
    let code = compile(&mut pair.pool, &block).unwrap();
    let mut at = state_of(&mut pair.native);
    at.regs[15] = pc;
    set_state(&mut pair.native, &at);
    assert!(matches!(
        code.run(&mut pair.native),
        Err(NativeError::HandlerMode)
    ));
}

#[test]
fn the_thread_mode_flag_compile_derives_is_the_one_the_builder_sets() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut blocks = Vec::new();
    for index in 0..ROWS.len() {
        blocks.push(one_instruction_block(
            &mut pair.native,
            CODE + SLOT * index as u32,
        ));
    }
    for index in 0..BRANCH_ROWS.len() {
        blocks.push(one_instruction_block(
            &mut pair.native,
            BRANCH_START + SLOT * index as u32,
        ));
    }
    let mut spots = Vec::new();
    for (index, chain) in chains().iter().enumerate() {
        spots.push((CHAIN_START + CHAIN_SLOT * index as u32, chain.len()));
    }
    for (index, chain) in branch_chains().iter().enumerate() {
        spots.push((BRANCH_CHAIN_START + CHAIN_SLOT * index as u32, chain.len()));
    }
    for (pc, length) in spots {
        let mut at = state_of(&mut pair.native);
        at.regs[15] = pc;
        set_state(&mut pair.native, &at);
        blocks.push(build_with(&pair.native.plan_block(length), 32).unwrap());
    }
    let mut register = 0;
    for block in &blocks {
        let code = compile(&mut pair.pool, block).expect("compiles");
        assert_eq!(
            code.needs_thread_mode(),
            block.needs_thread_mode,
            "{block:?}"
        );
        register += usize::from(block.needs_thread_mode);
    }
    assert!(
        register >= 12,
        "only {register} blocks name a register branch"
    );
    assert!(blocks.len() > 600);
}
