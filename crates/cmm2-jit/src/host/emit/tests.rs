//! The emitter against descriptors the decoder never produces. The decoder gives a left shift
//! of at most 31, a right shift of 1 to 32, a rotate of 1 to 31 and no rotate by a whole turn;
//! the descriptor's type admits more, and the emitter follows the architecture's rule for all
//! of it, so these tests run it over that wider ground against a calculation written from the
//! rules.

use super::super::native::NativeContext;
use super::super::pool::{self, CodePool};
use super::*;
use cmm2_core::{ImmShift, ShiftKind};

fn run(d: &DataOperands, context: &mut NativeContext) {
    let mut pool = CodePool::new(1 << 16).unwrap();
    let mut emitter = pool.begin(4096).unwrap();
    emit_instruction(emitter.writer(), d, 0).unwrap();
    x86::ret(emitter.writer()).unwrap();
    emitter.seal().unwrap().invoke(context);
}

/// The shifter by the architecture's definitions, in wide arithmetic.
fn shift(value: u32, kind: ShiftKind, amount: u32, carry: bool) -> (u32, bool) {
    let wide = u64::from(value);
    if amount == 0 && kind != ShiftKind::Rrx {
        return (value, carry);
    }
    match kind {
        ShiftKind::Lsl => {
            let shifted = if amount > 32 { 0 } else { wide << amount };
            (shifted as u32, (shifted >> 32) & 1 == 1)
        }
        ShiftKind::Lsr => (
            if amount >= 32 { 0 } else { value >> amount },
            amount <= 32 && (wide >> (amount - 1)) & 1 == 1,
        ),
        ShiftKind::Asr => {
            let signed = i64::from(value as i32);
            (
                (signed >> amount.min(31)) as u32,
                (signed >> (amount.min(63) - 1)) & 1 == 1,
            )
        }
        ShiftKind::Ror => {
            let result = value.rotate_right(amount % 32);
            (result, result >> 31 == 1)
        }
        ShiftKind::Rrx => (u32::from(carry) << 31 | value >> 1, value & 1 == 1),
    }
}

const VALUES: [u32; 7] = [
    0,
    1,
    0x8000_0000,
    0x8000_0001,
    0x7FFF_FFFF,
    0xFFFF_FFFF,
    0x1234_5679,
];

fn context(value: u32, carry: bool, other: bool) -> NativeContext {
    let mut regs = [0x5A5A_5A5A; 16];
    regs[2] = value;
    NativeContext {
        regs,
        n: u32::from(other),
        z: u32::from(!other),
        c: u32::from(carry),
        v: u32::from(other),
        exit: 0,
        done: 0,
    }
}

fn mov(shift: ImmShift, op: DataOp, set_flags: bool) -> DataOperands {
    DataOperands {
        op,
        rd: Some(1),
        rn: None,
        operand: Operand::Reg { rm: 2, shift },
        set_flags,
        size: 4,
    }
}

#[test]
fn an_immediate_shift_of_any_amount_does_what_the_architecture_says() {
    let _guard = pool::test_lock();
    let amounts: Vec<u8> = (0..=40).chain([63, 64, 65, 127, 128, 255]).collect();
    for kind in [
        ShiftKind::Lsl,
        ShiftKind::Lsr,
        ShiftKind::Asr,
        ShiftKind::Ror,
    ] {
        for &amount in &amounts {
            for op in [DataOp::Mov, DataOp::Mvn] {
                for set_flags in [true, false] {
                    let d = mov(ImmShift { kind, amount }, op, set_flags);
                    for value in VALUES {
                        for carry in [false, true] {
                            let mut ctx = context(value, carry, false);
                            let before = ctx;
                            run(&d, &mut ctx);
                            let (shifted, out) = shift(value, kind, u32::from(amount), carry);
                            let result = if op == DataOp::Mvn { !shifted } else { shifted };
                            let mut want = before;
                            want.regs[1] = result;
                            if set_flags {
                                want.n = result >> 31;
                                want.z = u32::from(result == 0);
                                want.c = u32::from(out);
                            }
                            assert_eq!(ctx, want, "{d:?} on {value:#x} with carry {carry}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_rotate_with_extend_turns_the_carry_in_for_every_value() {
    let _guard = pool::test_lock();
    for value in VALUES {
        for carry in [false, true] {
            let d = mov(
                ImmShift {
                    kind: ShiftKind::Rrx,
                    amount: 1,
                },
                DataOp::Mov,
                true,
            );
            let mut ctx = context(value, carry, true);
            run(&d, &mut ctx);
            let result = u32::from(carry) << 31 | value >> 1;
            assert_eq!(ctx.regs[1], result);
            assert_eq!(
                (ctx.n, ctx.z, ctx.c),
                (result >> 31, u32::from(result == 0), value & 1)
            );
            assert_eq!(
                ctx.v, 1,
                "the overflow flag is not a logical result's to change"
            );
        }
    }
}

#[test]
fn the_emitter_refuses_a_descriptor_it_cannot_follow() {
    let mut buf = [0u8; 4096];
    let mut check = |d: DataOperands| {
        let mut w = Writer::new(&mut buf);
        emit_instruction(&mut w, &d, 3)
    };
    let base = mov(
        ImmShift {
            kind: ShiftKind::Lsl,
            amount: 1,
        },
        DataOp::Mov,
        true,
    );
    // SP and PC are not registers of the context, in any position.
    for sp_or_pc in [13, 15] {
        assert_eq!(
            check(DataOperands {
                rd: Some(sp_or_pc),
                ..base
            }),
            Err(EmitError::NamesSpOrPc { index: 3 })
        );
        assert_eq!(
            check(DataOperands {
                rn: Some(sp_or_pc),
                op: DataOp::Add,
                ..base
            }),
            Err(EmitError::NamesSpOrPc { index: 3 })
        );
        assert_eq!(
            check(DataOperands {
                operand: Operand::Reg {
                    rm: sp_or_pc,
                    shift: ImmShift {
                        kind: ShiftKind::Lsl,
                        amount: 0
                    }
                },
                ..base
            }),
            Err(EmitError::NamesSpOrPc { index: 3 })
        );
        assert_eq!(
            check(DataOperands {
                operand: Operand::ShiftedByReg {
                    value: 2,
                    kind: ShiftKind::Lsl,
                    amount: sp_or_pc
                },
                ..base
            }),
            Err(EmitError::NamesSpOrPc { index: 3 })
        );
    }
    // An operation without the operands it needs.
    assert_eq!(
        check(DataOperands {
            op: DataOp::Add,
            rn: None,
            ..base
        }),
        Err(EmitError::NotNative { index: 3 })
    );
    assert_eq!(
        check(DataOperands {
            operand: Operand::None,
            ..base
        }),
        Err(EmitError::NotNative { index: 3 })
    );
    assert_eq!(
        check(DataOperands {
            op: DataOp::Movt,
            ..base
        }),
        Err(EmitError::NotNative { index: 3 })
    );
    assert_eq!(
        check(DataOperands {
            operand: Operand::ShiftedByReg {
                value: 2,
                kind: ShiftKind::Rrx,
                amount: 4
            },
            ..base
        }),
        Err(EmitError::NotNative { index: 3 })
    );
}
