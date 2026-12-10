//! The controls and the safety checks: that the comparison sees a difference, that emitted
//! code touches only its context, and that the emitter and the runner refuse what they must.

use super::super::emit::emit_block;
use super::super::native::{BYTES_PER_INSTRUCTION, NativeContext};
use super::*;
use crate::writer::Writer;

#[test]
fn the_comparison_sees_a_planted_difference() {
    // Each plant is a change a wrong emitter could make; the comparison must name it.
    let _guard = pool::test_lock();
    let mut pair = pair();
    let pc = CODE;
    let block = one_instruction_block(&mut pair.native, pc); // movs r0, #1
    let native_block = compile(&mut pair.pool, &block).unwrap();
    let case = Case {
        set: vec![],
        flags: 0,
    };
    let before = state_for(&case, pc);
    type Plant = fn(&mut Cpu);
    let plants: [(&str, Plant); 6] = [
        ("a register", |cpu| {
            let mut c = cpu.block_enter();
            c.r[3] ^= 1;
            cpu.block_exit(c, 0, 0);
        }),
        ("a flag", |cpu| {
            let mut c = cpu.block_enter();
            c.v = !c.v;
            cpu.block_exit(c, 0, 0);
        }),
        ("lr", |cpu| {
            let mut c = cpu.block_enter();
            c.lr ^= 0x10;
            cpu.block_exit(c, 0, 0);
        }),
        ("the pc", |cpu| {
            let mut c = cpu.block_enter();
            c.pc += 2;
            cpu.block_exit(c, 0, 0);
        }),
        ("a cycle", |cpu| {
            let c = cpu.block_enter();
            cpu.block_exit(c, 0, 1);
        }),
        ("an instruction", |cpu| {
            let c = cpu.block_enter();
            cpu.block_exit(c, 1, 0);
        }),
    ];
    for (name, plant) in plants {
        set_state(&mut pair.interpreter, &before);
        set_state(&mut pair.native, &before);
        assert_eq!(pair.interpreter.step(), None);
        native_block.run(&mut pair.native).unwrap();
        assert_eq!(
            agree(&mut pair.interpreter, &mut pair.native),
            Ok(()),
            "before the plant"
        );
        plant(&mut pair.native);
        assert!(
            agree(&mut pair.interpreter, &mut pair.native).is_err(),
            "{name} was planted and not seen"
        );
        // Make the same change on the other machine, so the next plant starts level.
        plant(&mut pair.interpreter);
    }
}

/// Call generated code the way the host does, with the callee-saved registers `r12` to `r15`
/// loaded with words to check afterwards, and report them and the direction flag.
///
/// # Safety
///
/// `entry` is the first byte of sealed code of the block shape: one pointer in `rdi`, no
/// result, ABI-conformant.
unsafe fn call_checking_registers(entry: usize, ctx: *mut NativeContext) -> ([u64; 4], bool) {
    let (mut r12, mut r13, mut r14, mut r15) = (0x1212u64, 0x1313u64, 0x1414u64, 0x1515u64);
    let flags: u64;
    // SAFETY: the caller's contract; `clobber_abi` covers every register the System V
    // convention lets the callee change.
    unsafe {
        std::arch::asm!(
            "call rax",
            "pushfq",
            "pop rcx",
            out("rcx") flags,
            inout("rax") entry => _,
            inout("rdi") ctx => _,
            inout("r12") r12,
            inout("r13") r13,
            inout("r14") r14,
            inout("r15") r15,
            clobber_abi("sysv64"),
        );
    }
    ([r12, r13, r14, r15], flags & (1 << 10) != 0)
}

#[repr(C)]
struct Guarded {
    before: [u8; 64],
    context: NativeContext,
    after: [u8; 64],
}

#[test]
fn emitted_code_changes_only_its_context_and_the_registers_a_block_may_change() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let chains = chains();
    let mut blocks = Vec::new();
    for index in 0..ROWS.len() {
        blocks.push(one_instruction_block(
            &mut pair.native,
            CODE + SLOT * index as u32,
        ));
    }
    for (index, chain) in chains.iter().enumerate() {
        let mut at = state_of(&mut pair.native);
        at.regs[15] = CHAIN_START + CHAIN_SLOT * index as u32;
        set_state(&mut pair.native, &at);
        blocks.push(build_with(&pair.native.plan_block(chain.len()), 32).unwrap());
    }
    for index in 0..BRANCH_ROWS.len() {
        blocks.push(one_instruction_block(
            &mut pair.native,
            BRANCH_START + SLOT * index as u32,
        ));
    }
    for (index, chain) in branch_chains().iter().enumerate() {
        let mut at = state_of(&mut pair.native);
        at.regs[15] = BRANCH_CHAIN_START + CHAIN_SLOT * index as u32;
        set_state(&mut pair.native, &at);
        blocks.push(build_with(&pair.native.plan_block(chain.len()), 32).unwrap());
    }
    for block in &blocks {
        let code = compile(&mut pair.pool, block).expect("compiles");
        let mut guarded = Guarded {
            before: [0xA5; 64],
            context: NativeContext {
                regs: [0x0BAD_F00D; 16],
                n: 1,
                z: 0,
                c: 1,
                v: 0,
                exit: 0,
                done: 0,
            },
            after: [0x5A; 64],
        };
        // SAFETY: `code` is a sealed native block, the shape `call_checking_registers`
        // asks for, and the context is a live `NativeContext`.
        let (callee_saved, direction) =
            unsafe { call_checking_registers(code.entry_addr(), &mut guarded.context) };
        assert_eq!(callee_saved, [0x1212, 0x1313, 0x1414, 0x1515], "{block:?}");
        assert!(!direction, "the direction flag is left clear");
        assert_eq!(
            guarded.before, [0xA5; 64],
            "nothing below the context changed"
        );
        assert_eq!(
            guarded.after, [0x5A; 64],
            "nothing above the context changed"
        );
        // sp is as it was, and so is pc unless the block ends in a branch
        assert_eq!(guarded.context.regs[13], 0x0BAD_F00D);
        let ends_in_branch = block.end == BlockEnd::Branch;
        assert!(
            ends_in_branch || guarded.context.regs[15] == 0x0BAD_F00D,
            "{block:?}"
        );
        // a flag word holds 0 or 1, whatever wrote it, and the exit word one of the three
        let c = guarded.context;
        assert!([c.n, c.z, c.c, c.v].iter().all(|f| *f <= 1), "{c:?}");
        assert!(c.exit <= 2, "{c:?}");
        assert!(c.exit == 2 || c.done == 0, "{c:?}");
        assert!(ends_in_branch || c.exit == 0, "{c:?}");
    }
}

#[test]
fn the_emitter_refuses_what_it_does_not_translate() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut pool = CodePool::new(1 << 16).unwrap();
    let at = |pair: &mut Pair, pc: u32| {
        let mut state = state_of(&mut pair.native);
        state.regs[15] = pc;
        set_state(&mut pair.native, &state);
    };
    // The interpreter's own instruction, which the builder puts last in a block: it is not
    // native, and the code that compiles a block says so.
    let mut place = Vec::new();
    for chunk in [0x4801u16, 0xE7FE] {
        place.extend(chunk.to_le_bytes());
    }
    pair.native.memory().load(0x2400_0000, &place).unwrap();
    at(&mut pair, 0x2400_0000);
    let plan = pair.native.plan_block(1);
    let block = build_with(&plan, 32).unwrap(); // ldr r0, [pc, #4]
    assert_eq!(block.instructions[0].coverage, Coverage::EndsBlock);
    assert!(matches!(
        compile(&mut pool, &block),
        Err(NativeError::Emit(EmitError::NotNative { index: 0 }))
    ));
    // A branch that is not the last instruction of its block: the builder never makes one,
    // and the emitter will not take it. `movs r0, #1` after `b .`, put in a block by hand.
    let one = {
        let mut place = Vec::new();
        for chunk in [0xE7FEu16, 0x2001] {
            place.extend(chunk.to_le_bytes());
        }
        pair.native.memory().load(0x2400_0100, &place).unwrap();
        at(&mut pair, 0x2400_0100);
        build_with(&pair.native.plan_block(2), 32).unwrap()
    };
    assert_eq!(
        one.instructions.len(),
        1,
        "the branch ends the block it is in"
    );
    let mut both = one.instructions.clone();
    at(&mut pair, 0x2400_0102);
    both.extend(
        build_with(&pair.native.plan_block(1), 32)
            .unwrap()
            .instructions,
    );
    let hand_made = BuiltBlock {
        instructions: both,
        end: BlockEnd::Cap,
        static_cycles: 4,
        needs_thread_mode: false,
    };
    assert!(matches!(
        compile(&mut pool, &hand_made),
        Err(NativeError::Emit(EmitError::NotNative { index: 0 }))
    ));
    // Nothing at all.
    let empty = BuiltBlock {
        instructions: vec![],
        end: BlockEnd::Cap,
        static_cycles: 0,
        needs_thread_mode: false,
    };
    assert!(matches!(
        compile(&mut pool, &empty),
        Err(NativeError::Emit(EmitError::NotNative { index: 0 }))
    ));
    // A form that names SP, which the builder would hand back, put in a block by hand: the
    // context has no SP register to stand for it.
    let mut place = Vec::new();
    for chunk in [0x4668u16, 0xE7FE] {
        place.extend(chunk.to_le_bytes());
    }
    pair.native.memory().load(0x2400_0000, &place).unwrap();
    at(&mut pair, 0x2400_0000);
    let plan = pair.native.plan_block(1);
    let mut block = build_with(&plan, 32).unwrap(); // mov r0, sp
    assert_eq!(block.instructions[0].coverage, Coverage::EndsBlock);
    block.instructions[0].coverage = Coverage::Covered;
    assert!(matches!(
        compile(&mut pool, &block),
        Err(NativeError::Emit(EmitError::NamesSpOrPc { index: 0 }))
    ));
    // The same for a branch to SP or PC: the register context cannot say them either.
    for (item, name) in [(0x4768u16, "bx sp"), (0x47F8, "blx pc")] {
        let mut place = Vec::new();
        for chunk in [item, 0xE7FE] {
            place.extend(chunk.to_le_bytes());
        }
        pair.native.memory().load(0x2400_0200, &place).unwrap();
        at(&mut pair, 0x2400_0200);
        let mut block = build_with(&pair.native.plan_block(1), 32).unwrap();
        assert_eq!(
            block.instructions[0].coverage,
            Coverage::EndsBlock,
            "{name}"
        );
        block.instructions[0].coverage = Coverage::Covered;
        assert!(
            matches!(
                compile(&mut pool, &block),
                Err(NativeError::Emit(EmitError::NamesSpOrPc { index: 0 }))
            ),
            "{name}"
        );
    }
    // The pool took nothing it could not seal: it still compiles the next block.
    let ok = one_instruction_block(&mut pair.native, CODE);
    assert!(compile(&mut pool, &ok).is_ok());
}

#[test]
#[should_panic(expected = "built for another pc")]
fn a_block_run_at_another_pc_is_refused() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let block = one_instruction_block(&mut pair.native, CODE);
    let code = compile(&mut pair.pool, &block).unwrap();
    let mut at = state_of(&mut pair.native);
    at.regs[15] = CODE + SLOT;
    set_state(&mut pair.native, &at);
    code.run(&mut pair.native).unwrap();
}

#[test]
fn the_region_the_runner_reserves_holds_32_of_the_longest_form_any_row_emits() {
    // The longest emitted code of any row, measured, so the control stays right as forms are
    // added; the runner's allowance per instruction must be at least that, and 32 of that
    // form, the biggest block the builder makes, must compile and run.
    let _guard = pool::test_lock();
    let mut pair = pair();
    let (mut longest, mut longest_row) = (0, 0);
    for (index, row) in ROWS.iter().enumerate() {
        let block = one_instruction_block(&mut pair.native, CODE + SLOT * index as u32);
        let mut buf = [0u8; 4096];
        let mut w = Writer::new(&mut buf);
        emit_block(&mut w, &block).unwrap();
        let length = w.offset() - 1; // the block's closing `ret` is not the instruction's
        if length > longest {
            (longest, longest_row) = (length, *row);
        }
    }
    // A branch's code is longer than a data form's, but a block holds one of it only.
    let mut longest_branch = 0;
    for index in 0..BRANCH_ROWS.len() {
        let block = one_instruction_block(&mut pair.native, BRANCH_START + SLOT * index as u32);
        let mut buf = [0u8; 4096];
        let mut w = Writer::new(&mut buf);
        emit_block(&mut w, &block).unwrap();
        longest_branch = longest_branch.max(w.offset());
    }
    eprintln!("longest emitted branch: {longest_branch} bytes");
    assert!(
        BYTES_PER_INSTRUCTION >= longest_branch,
        "the runner allows {BYTES_PER_INSTRUCTION} bytes an instruction, a branch takes \
         {longest_branch}"
    );
    eprintln!("longest emitted instruction: {longest} bytes, row {longest_row:#x}");
    assert!(
        BYTES_PER_INSTRUCTION >= longest,
        "the runner allows {BYTES_PER_INSTRUCTION} bytes an instruction, a row takes {longest}"
    );
    let bytes: Vec<u8> = (0..32)
        .flat_map(|_| halfwords(longest_row))
        .flat_map(|h| h.to_le_bytes())
        .collect();
    pair.native.memory().load(0x2400_0000, &bytes).unwrap();
    let mut at = state_of(&mut pair.native);
    at.regs[15] = 0x2400_0000;
    set_state(&mut pair.native, &at);
    let plan = pair.native.plan_block(32);
    let block = build_with(&plan, 32).unwrap();
    assert_eq!(block.instructions.len(), 32);
    let code = compile(&mut pair.pool, &block).expect("32 of the longest form fit");
    code.run(&mut pair.native).unwrap();
    assert_eq!(pair.native.instruction_count(), 32);
}

#[test]
fn a_block_is_not_run_inside_an_it_block_and_the_machine_is_left_as_it_was() {
    // The descriptor reads the flags as an instruction outside an IT block sets them and the
    // emitter skips nothing for a condition, so inside an IT block the runner must do nothing.
    // `it ne; movs r0, #1` at RAM: the interpreter steps the `it`, leaving a nonzero IT state,
    // and a block of the `movs` is built and offered to the runner.
    let _guard = pool::test_lock();
    let mut pair = pair();
    let program = [0xBF18u16, 0x2001, 0xE7FE];
    let bytes: Vec<u8> = program.iter().flat_map(|h| h.to_le_bytes()).collect();
    let case = Case {
        set: vec![],
        flags: 0b0000,
    };
    let before = state_for(&case, 0x2400_0000);
    for cpu in [&mut pair.interpreter, &mut pair.native] {
        cpu.memory().load(0x2400_0000, &bytes).unwrap();
        set_state(cpu, &before);
        assert_eq!(cpu.step(), None, "it ne");
        assert_ne!(cpu.it_state(), 0, "the it left an IT block open");
    }
    let plan = pair.native.plan_block(1);
    let block = build_with(&plan, 1).unwrap();
    assert_eq!(block.instructions[0].coverage, Coverage::Covered);
    let code = compile(&mut pair.pool, &block).unwrap();
    // `block_enter` refuses an open IT block, so the machine is read through its other views.
    let quiet = |cpu: &mut Cpu| {
        let regs: Vec<u32> = (0..15).map(|n| cpu.reg(n)).collect();
        (regs, cpu.pc(), side_facts(cpu))
    };
    let (untouched, other) = (quiet(&mut pair.native), quiet(&mut pair.interpreter));
    assert_eq!(untouched, other);
    let refused = code.run(&mut pair.native);
    assert!(
        matches!(refused, Err(NativeError::ItState(state)) if state != 0),
        "{refused:?}"
    );
    assert_eq!(quiet(&mut pair.native), untouched, "nothing moved");
    // The flags cannot be read inside the IT block; finishing it on the interpreter on both
    // machines shows they are what they would have been (the `movs` sets N and Z).
    for cpu in [&mut pair.interpreter, &mut pair.native] {
        assert_eq!(cpu.step(), None, "movs r0, #1");
        assert_eq!(cpu.it_state(), 0);
    }
    assert_eq!(agree(&mut pair.interpreter, &mut pair.native), Ok(()));
}

#[test]
fn an_exit_word_the_generated_code_should_not_write_is_refused_and_the_machine_left_alone() {
    // Code of the test's own writes an exit word that is none of the three, then one that
    // says it bailed after more instructions than the block has. The runner refuses both as
    // values, and neither run puts anything back on the machine.
    use super::super::emit::{DONE, EXIT};
    use super::super::native::compile_with;
    use super::super::x86;
    let _guard = pool::test_lock();
    let mut pair = pair();
    let block = one_instruction_block(&mut pair.native, CODE);
    type Emit = fn(&mut Writer<'_>, &BuiltBlock) -> Result<(), EmitError>;
    // Each stub also leaves a distinctive word in r0 and in the pc slot, which a runner that
    // wrote the context back on an error would put on the machine.
    let bad_exit: Emit = |w, _| {
        x86::store_imm(w, 0, 0xDEAD)?;
        x86::store_imm(w, 60, 0xDEAD)?;
        x86::store_imm(w, EXIT, 7)?;
        Ok(x86::ret(w)?)
    };
    let bad_done: Emit = |w, _| {
        x86::store_imm(w, 0, 0xDEAD)?;
        x86::store_imm(w, 60, 0xDEAD)?;
        x86::store_imm(w, EXIT, 2)?;
        x86::store_imm(w, DONE, 99)?;
        Ok(x86::ret(w)?)
    };
    let before = untouched_machine(&mut pair.native);
    let code = compile_with(&mut pair.pool, &block, bad_exit).unwrap();
    assert!(matches!(
        code.run(&mut pair.native),
        Err(NativeError::BadExit(7))
    ));
    assert_eq!(untouched_machine(&mut pair.native), before);
    let code = compile_with(&mut pair.pool, &block, bad_done).unwrap();
    assert!(matches!(
        code.run(&mut pair.native),
        Err(NativeError::BadDone(99))
    ));
    assert_eq!(untouched_machine(&mut pair.native), before);
}

fn untouched_machine(cpu: &mut Cpu) -> (State, (u64, u64, u8, String)) {
    (state_of(cpu), side_facts(cpu))
}
