//! The emitter self-tests (plan 9.1): hand-written x86-64 snippets assembled through the
//! writer, sealed in the pool, and executed on this host, checked against the memory side
//! effects they leave in the context struct — flag and register values reach the assertions
//! only through the bytes the snippet stores. Every snippet's bytes were checked
//! byte-for-byte against GNU `as` before use. They pin the assembler discipline, the
//! writer, the labels and the pool before any ARM translation exists; none of them
//! translates anything.
//!
//! A snippet is entered the way a block will be: `extern "sysv64" fn(*mut Ctx)` — one pointer
//! to the context struct in `rdi`, no result. A block may clobber only the caller-saved
//! registers — `rax`, `rcx`, `rdx`, `rsi`, `rdi`, `r8`-`r11` and the flags — and must leave
//! `rbx`, `rbp`, `r12`-`r15`, `rsp` and the direction flag as it found them; every snippet
//! here honours that, because the tests are the pattern slice D's emitter copies. The last
//! test shows a snippet touching nothing within reach of the byte guards packed around its
//! struct.

use super::pool::{self, CodePool};
use super::x86::{self, Alu, Cc, EAX, ECX, EDX, Shift};

/// The pool size every snippet gets; each snippet's region is sealed before any other.
const POOL_BYTES: usize = 64 * 1024;

/// Emit one region from already-encoded pieces, seal it, run it against `ctx`.
/// The pool is dropped at the end of every call: nothing here outlives its mapping.
fn run_in_pool<C>(code: &[&[u8]], ctx: &mut C) {
    let mut pool = CodePool::new(POOL_BYTES).expect("pool");
    let mut emitter = pool.begin(4096).expect("region");
    for piece in code {
        emitter.writer().emit(piece).unwrap();
    }
    emitter.seal().expect("seal").invoke(ctx);
}

/// Assemble through a caller-supplied closure that may bind labels and emit branches, seal,
/// and run the result against `ctx`.
fn run_assembled_in_pool<C>(assemble: impl FnOnce(&mut crate::writer::Writer<'_>), ctx: &mut C) {
    let mut pool = CodePool::new(POOL_BYTES).expect("pool");
    let mut emitter = pool.begin(4096).expect("region");
    assemble(emitter.writer());
    emitter.seal().expect("seal").invoke(ctx);
}

#[test]
fn a_mov_chain_moves_a_value_through_three_registers_into_the_context() {
    let _guard = pool::test_lock();
    #[repr(C)]
    struct MovCtx {
        input: u64,
        output: u64,
    }
    // mov rax,[rdi]; mov rcx,rax; mov rdx,rcx; add rdx,1; mov [rdi+8],rdx; ret —
    // caller-saved registers only: a block must not clobber callee-saved ones.
    let mut ctx = MovCtx {
        input: 0x00ff_00ff_00ff_00ff,
        output: 0,
    };
    run_in_pool(
        &[
            &[0x48, 0x8b, 0x07],
            &[0x48, 0x89, 0xc1],
            &[0x48, 0x89, 0xca],
            &[0x48, 0x83, 0xc2, 0x01],
            &[0x48, 0x89, 0x57, 0x08],
            &[0xc3],
        ],
        &mut ctx,
    );
    assert_eq!(ctx.output, 0x00ff_00ff_00ff_0100);
    assert_eq!(ctx.input, 0x00ff_00ff_00ff_00ff, "the input is untouched");
}

#[test]
fn an_add_leaves_carry_and_zero_as_setcc_reports_them() {
    let _guard = pool::test_lock();
    #[repr(C)]
    struct FlagCtx {
        x: u32,
        y: u32,
        carry: u8,
        zero: u8,
    }
    // mov eax,[rdi]; add eax,[rdi+4]; setc cl; setz dl; mov [rdi+8],cl; mov [rdi+9],dl; ret
    const CODE: [&[u8]; 7] = [
        &[0x8b, 0x07],
        &[0x03, 0x47, 0x04],
        &[0x0f, 0x92, 0xc1],
        &[0x0f, 0x94, 0xc2],
        &[0x88, 0x4f, 0x08],
        &[0x88, 0x57, 0x09],
        &[0xc3],
    ];
    let cases: [(u32, u32, u8, u8); 3] = [
        (0xffff_ffff, 1, 1, 1), // wraps the 32-bit field and reaches zero: carry and zero
        (1, 2, 0, 0),           // an ordinary sum: neither flag
        (0, 0, 0, 1),           // zero result without a carry
    ];
    for (x, y, want_carry, want_zero) in cases {
        let mut ctx = FlagCtx {
            x,
            y,
            carry: 0xff,
            zero: 0xff,
        };
        run_in_pool(&CODE, &mut ctx);
        assert_eq!(
            (ctx.carry, ctx.zero),
            (want_carry, want_zero),
            "add {x:#x} + {y:#x}"
        );
    }
}

#[test]
fn a_conditional_branch_takes_the_target_when_the_zero_flag_is_set() {
    let _guard = pool::test_lock();
    let mut outcome: u8 = 0;
    // xor eax,eax; jz taken; mov byte [rdi],1; jmp end; taken: mov byte [rdi],2; end: ret
    run_assembled_in_pool(
        |w| {
            let taken = w.new_label();
            let end = w.new_label();
            w.emit(&[0x31, 0xc0]).unwrap();
            w.emit(&[0x74]).unwrap();
            w.rel8(taken).unwrap();
            w.emit(&[0xc6, 0x07, 0x01]).unwrap();
            w.emit(&[0xeb]).unwrap();
            w.rel8(end).unwrap();
            w.bind(taken).unwrap();
            w.emit(&[0xc6, 0x07, 0x02]).unwrap();
            w.bind(end).unwrap();
            w.emit(&[0xc3]).unwrap();
        },
        &mut outcome,
    );
    assert_eq!(outcome, 2, "the taken path must have run");
}

#[test]
fn a_conditional_branch_falls_through_when_the_zero_flag_is_clear() {
    let _guard = pool::test_lock();
    let mut outcome: u8 = 0;
    // mov eax,1; or eax,eax; jz taken; mov byte [rdi],1; jmp end; taken: mov byte
    // [rdi],2; end: ret
    run_assembled_in_pool(
        |w| {
            let taken = w.new_label();
            let end = w.new_label();
            w.emit(&[0xb8, 0x01, 0x00, 0x00, 0x00]).unwrap();
            // `mov` r32,imm32 does not write EFLAGS, so without this the `jz` below
            // would read whatever ZF the Rust caller happened to leave across the ABI
            // boundary. `or eax,eax` result 1 leaves ZF deterministically clear.
            w.emit(&[0x09, 0xc0]).unwrap();
            w.emit(&[0x74]).unwrap();
            w.rel8(taken).unwrap();
            w.emit(&[0xc6, 0x07, 0x01]).unwrap();
            w.emit(&[0xeb]).unwrap();
            w.rel8(end).unwrap();
            w.bind(taken).unwrap();
            w.emit(&[0xc6, 0x07, 0x02]).unwrap();
            w.bind(end).unwrap();
            w.emit(&[0xc3]).unwrap();
        },
        &mut outcome,
    );
    assert_eq!(outcome, 1, "the fall-through path must have run");
}

#[test]
fn a_call_and_ret_round_trip_through_the_pool_returns_to_the_caller() {
    let _guard = pool::test_lock();
    #[repr(C)]
    struct RoundTrip {
        value: u32,
        returned: u32,
    }
    let mut ctx = RoundTrip {
        value: 41,
        returned: 0,
    };
    // entry: call callee; mov dword [rdi+4],99; ret
    // callee: mov eax,[rdi]; add eax,1; mov [rdi],eax; ret
    run_assembled_in_pool(
        |w| {
            let callee = w.new_label();
            w.emit(&[0xe8]).unwrap();
            w.rel32(callee).unwrap();
            w.emit(&[0xc7, 0x47, 0x04, 99, 0x00, 0x00, 0x00]).unwrap();
            w.emit(&[0xc3]).unwrap();
            w.bind(callee).unwrap();
            w.emit(&[0x8b, 0x07, 0x83, 0xc0, 0x01, 0x89, 0x07, 0xc3])
                .unwrap();
        },
        &mut ctx,
    );
    assert_eq!(ctx.value, 42, "the callee ran and mutated the context");
    assert_eq!(ctx.returned, 99, "the caller resumed after the call");
}

#[test]
fn a_generated_snippet_reads_and_writes_only_the_context_struct_it_is_handed() {
    let _guard = pool::test_lock();
    #[repr(C)]
    struct Pair {
        a: u64,
        b: u64,
        out: u64,
        keep: u64,
    }
    #[repr(C)]
    struct Guarded {
        pre: [u8; 32],
        pair: Pair,
        post: [u8; 32],
    }
    let mut guarded = Guarded {
        pre: [0xa5; 32],
        pair: Pair {
            a: 0x1234_5678_9abc_def0,
            b: 0x0000_0000_0000_0010,
            out: 0,
            keep: 0xdead_beef,
        },
        post: [0x5a; 32],
    };
    // mov rax,[rdi]; add rax,[rdi+8]; mov [rdi+16],rax; ret
    run_in_pool(
        &[
            &[0x48, 0x8b, 0x07],
            &[0x48, 0x03, 0x47, 0x08],
            &[0x48, 0x89, 0x47, 0x10],
            &[0xc3],
        ],
        &mut guarded.pair,
    );
    assert_eq!(
        guarded.pair.out,
        0x1234_5678_9abc_def0 + 0x0000_0000_0000_0010
    );
    assert_eq!(guarded.pair.keep, 0xdead_beef);
    assert_eq!(guarded.pre, [0xa5; 32], "nothing below the struct changed");
    assert_eq!(guarded.post, [0x5a; 32], "nothing above the struct changed");
}

// The next tests pin what the host's instructions do that the translator relies on, through
// the helpers it will use. A context here is eight words: operands at 0 and 4, a flag word at
// 8, results from 12.

#[test]
fn bt_then_adc_carries_the_flag_word_in_and_cmp_then_sbb_borrows_its_complement() {
    let _guard = pool::test_lock();
    // adc: eax = a + b + flag; the host's carry out is ARM's carry.
    // sbc: eax = a - b - (1 - flag); the host's carry out is the complement of ARM's.
    let adc = |ctx: &mut [u32; 8]| {
        run_assembled_in_pool(
            |w| {
                x86::load(w, EAX, 0).unwrap();
                x86::load(w, EDX, 4).unwrap();
                x86::bt_mem(w, 8, 0).unwrap();
                x86::alu_rr(w, Alu::Adc, EAX, EDX).unwrap();
                x86::store(w, 12, EAX).unwrap();
                x86::setcc_mem(w, Cc::B, 16).unwrap();
                x86::setcc_mem(w, Cc::O, 20).unwrap();
                x86::ret(w).unwrap();
            },
            ctx,
        )
    };
    let sbc = |ctx: &mut [u32; 8]| {
        run_assembled_in_pool(
            |w| {
                x86::load(w, EAX, 0).unwrap();
                x86::load(w, EDX, 4).unwrap();
                x86::cmp_mem_imm8(w, 8, 1).unwrap();
                x86::alu_rr(w, Alu::Sbb, EAX, EDX).unwrap();
                x86::store(w, 12, EAX).unwrap();
                x86::setcc_mem(w, Cc::Ae, 16).unwrap();
                x86::setcc_mem(w, Cc::O, 20).unwrap();
                x86::ret(w).unwrap();
            },
            ctx,
        )
    };
    // 0xFFFFFFFF + 0 + 1 wraps to 0 and carries; with the flag clear it does not.
    let mut ctx = [0xFFFF_FFFF, 0, 1, 0, 0, 0, 0, 0];
    adc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (0, 1, 0));
    ctx = [0xFFFF_FFFF, 0, 0, 0, 0, 0, 0, 0];
    adc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (0xFFFF_FFFF, 0, 0));
    // 0x7FFFFFFF + 0 + 1 overflows the signed range.
    ctx = [0x7FFF_FFFF, 0, 1, 0, 0, 0, 0, 0];
    adc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (0x8000_0000, 0, 1));
    // 5 - 3 with the flag set is 2 and no borrow, so ARM's carry is 1; with it clear the
    // extra 1 makes 1, still no borrow.
    ctx = [5, 3, 1, 0, 0, 0, 0, 0];
    sbc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (2, 1, 0));
    ctx = [5, 3, 0, 0, 0, 0, 0, 0];
    sbc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (1, 1, 0));
    // 0 - 0 with the flag clear is -1 and borrows, so ARM's carry is 0.
    ctx = [0, 0, 0, 0, 0, 0, 0, 0];
    sbc(&mut ctx);
    assert_eq!((ctx[3], ctx[4], ctx[5]), (0xFFFF_FFFF, 0, 0));
}

#[test]
fn a_host_shift_by_cl_masks_the_count_and_a_count_of_zero_leaves_the_flags() {
    let _guard = pool::test_lock();
    // The translator tests for a zero count and for 32 and over before it shifts, because
    // the host shifts by the count modulo 32 and leaves the carry alone at a masked zero.
    let shift = |how: Shift, value: u32, count: u32, carry: u32| {
        let mut ctx = [value, count, carry, 0, 0, 0, 0, 0];
        run_assembled_in_pool(
            |w| {
                x86::load(w, EDX, 0).unwrap();
                x86::load(w, ECX, 4).unwrap();
                x86::bt_mem(w, 8, 0).unwrap(); // the carry flag takes the word
                x86::shift_cl(w, how, EDX).unwrap();
                x86::store(w, 12, EDX).unwrap();
                x86::setcc_mem(w, Cc::B, 16).unwrap();
                x86::ret(w).unwrap();
            },
            &mut ctx,
        );
        (ctx[3], ctx[4])
    };
    // Count 0 and count 32 both mask to 0: the value and the carry stay.
    assert_eq!(shift(Shift::Shl, 0x8000_0001, 0, 1), (0x8000_0001, 1));
    assert_eq!(shift(Shift::Shl, 0x8000_0001, 32, 1), (0x8000_0001, 1));
    assert_eq!(shift(Shift::Shr, 0x8000_0001, 32, 0), (0x8000_0001, 0));
    // Counts 1 to 31 shift, and the carry is the last bit out.
    assert_eq!(shift(Shift::Shl, 0x8000_0001, 1, 0), (2, 1));
    assert_eq!(shift(Shift::Shr, 0x8000_0001, 31, 0), (1, 0));
    assert_eq!(shift(Shift::Shr, 0x8000_0003, 2, 0), (0x2000_0000, 1));
    assert_eq!(shift(Shift::Sar, 0x8000_0000, 31, 0), (0xFFFF_FFFF, 0));
    assert_eq!(shift(Shift::Sar, 0x8000_0002, 2, 0), (0xE000_0000, 1));
    // A rotate's carry is the top bit of the result.
    assert_eq!(shift(Shift::Ror, 0x0000_0003, 1, 0), (0x8000_0001, 1));
    assert_eq!(shift(Shift::Ror, 0x0000_0002, 1, 1), (1, 0));
}

#[test]
fn rcr_by_one_turns_the_carry_in_at_the_top_and_bit_zero_out() {
    let _guard = pool::test_lock();
    let rrx = |value: u32, carry: u32| {
        let mut ctx = [value, 0, carry, 0, 0, 0, 0, 0];
        run_assembled_in_pool(
            |w| {
                x86::load(w, EDX, 0).unwrap();
                x86::bt_mem(w, 8, 0).unwrap();
                x86::shift_ri(w, Shift::Rcr, EDX, 1).unwrap();
                x86::store(w, 12, EDX).unwrap();
                x86::setcc_mem(w, Cc::B, 16).unwrap();
                x86::ret(w).unwrap();
            },
            &mut ctx,
        );
        (ctx[3], ctx[4])
    };
    assert_eq!(rrx(0x0000_0003, 1), (0x8000_0001, 1));
    assert_eq!(rrx(0x0000_0002, 0), (1, 0));
    assert_eq!(rrx(0x0000_0002, 1), (0x8000_0001, 0));
}

#[test]
fn setcc_to_memory_writes_one_byte_and_leaves_the_rest_of_the_word() {
    let _guard = pool::test_lock();
    let mut ctx = [0xFFFF_FF00u32, 0xAABB_CC00, 0, 0, 0, 0, 0, 0];
    run_assembled_in_pool(
        |w| {
            x86::alu_rr(w, Alu::Xor, EAX, EAX).unwrap(); // zero flag set, carry clear
            x86::setcc_mem(w, Cc::E, 0).unwrap();
            x86::setcc_mem(w, Cc::B, 4).unwrap();
            x86::ret(w).unwrap();
        },
        &mut ctx,
    );
    assert_eq!(ctx[0], 0xFFFF_FF01);
    assert_eq!(ctx[1], 0xAABB_CC00);
}
