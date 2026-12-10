//! The shifters of the second operand: an immediate shift, whose amount is known as the code is
//! written, and a shift by a register, whose amount is known only when it runs.

use super::{Carry, Emit, EmitError, FLAG_C};
use crate::host::x86::{self, Alu, Cc, ECX, EDX, R8, Shift};
use crate::writer::{Label, Writer};
use cmm2_core::{ImmShift, ShiftKind};

pub(super) fn zero(w: &mut Writer<'_>, reg: x86::Reg) -> Emit {
    Ok(x86::alu_rr(w, Alu::Xor, reg, reg)?)
}

/// `edx` shifted by a fixed amount, as the architecture defines the result and the carry out.
/// An amount of 0 is no shift. The host shifts only up to 31 places, so 32 and over are built
/// from other instructions.
pub(super) fn immediate_shift(
    w: &mut Writer<'_>,
    shift: ImmShift,
    want: bool,
) -> Result<Carry, EmitError> {
    let n = shift.amount;
    let carry = if want { Carry::InR8 } else { Carry::Unchanged };
    if n == 0 && shift.kind != ShiftKind::Rrx {
        return Ok(Carry::Unchanged);
    }
    // Carry out is the last bit shifted out, which the host leaves in its own carry.
    let by_host = |w: &mut Writer<'_>, how: Shift, count: u8| -> Emit {
        x86::shift_ri(w, how, EDX, count)?;
        if want {
            x86::setcc_r(w, Cc::B, R8)?;
        }
        Ok(())
    };
    match shift.kind {
        ShiftKind::Lsl => match n {
            1..=31 => by_host(w, Shift::Shl, n)?,
            32 => {
                if want {
                    x86::mov_rr(w, R8, EDX)?;
                    x86::alu_ri(w, Alu::And, R8, 1)?;
                }
                zero(w, EDX)?;
            }
            _ => {
                zero(w, EDX)?;
                return Ok(Carry::Const(false));
            }
        },
        ShiftKind::Lsr => match n {
            1..=31 => by_host(w, Shift::Shr, n)?,
            32 => {
                if want {
                    x86::mov_rr(w, R8, EDX)?;
                    x86::shift_ri(w, Shift::Shr, R8, 31)?;
                }
                zero(w, EDX)?;
            }
            _ => {
                zero(w, EDX)?;
                return Ok(Carry::Const(false));
            }
        },
        ShiftKind::Asr => match n {
            1..=31 => by_host(w, Shift::Sar, n)?,
            _ => {
                // All sign bits, and the carry is the sign.
                x86::shift_ri(w, Shift::Sar, EDX, 31)?;
                if want {
                    x86::mov_rr(w, R8, EDX)?;
                    x86::alu_ri(w, Alu::And, R8, 1)?;
                }
            }
        },
        ShiftKind::Ror => {
            if n.is_multiple_of(32) {
                // A whole turn changes nothing; the carry is the top bit.
                if want {
                    x86::mov_rr(w, R8, EDX)?;
                    x86::shift_ri(w, Shift::Shr, R8, 31)?;
                }
            } else {
                by_host(w, Shift::Ror, n % 32)?;
            }
        }
        ShiftKind::Rrx => {
            // The flag turns in at the top, bit 0 turns out into the carry.
            x86::bt_mem(w, FLAG_C, 0)?;
            x86::shift_ri(w, Shift::Rcr, EDX, 1)?;
            if want {
                x86::setcc_r(w, Cc::B, R8)?;
            }
        }
    }
    Ok(carry)
}

/// The register at `value` shifted by the low byte of the register at `amount`, into `edx`.
/// The count is known only at run time, so the cases are branches: 0 leaves value and carry,
/// 1 to 31 is the host's shift, 32 and over are built from other instructions.
pub(super) fn register_shift(
    w: &mut Writer<'_>,
    value: u8,
    kind: ShiftKind,
    amount: u8,
    want: bool,
    index: usize,
) -> Result<Carry, EmitError> {
    x86::load_u8(w, ECX, amount)?;
    x86::load(w, EDX, value)?;
    if want {
        // The carry as it was, kept by the path that does not shift.
        x86::load_u8(w, R8, FLAG_C)?;
    }
    let done = w.new_label();
    x86::test_rr(w, ECX, ECX)?;
    x86::jcc(w, Cc::E, done)?;
    match kind {
        ShiftKind::Lsl | ShiftKind::Lsr => {
            let (big, over) = (w.new_label(), w.new_label());
            let how = if kind == ShiftKind::Lsl {
                Shift::Shl
            } else {
                Shift::Shr
            };
            x86::alu_ri(w, Alu::Cmp, ECX, 32)?;
            x86::jcc(w, Cc::Ae, big)?;
            x86::shift_cl(w, how, EDX)?;
            if want {
                x86::setcc_r(w, Cc::B, R8)?;
            }
            x86::jmp(w, done)?;
            w.bind(big)?;
            // The flags are still the comparison's: equal is exactly 32.
            x86::jcc(w, Cc::Ne, over)?;
            if want {
                x86::mov_rr(w, R8, EDX)?;
                if kind == ShiftKind::Lsl {
                    x86::alu_ri(w, Alu::And, R8, 1)?;
                } else {
                    x86::shift_ri(w, Shift::Shr, R8, 31)?;
                }
            }
            zero(w, EDX)?;
            x86::jmp(w, done)?;
            w.bind(over)?;
            zero(w, EDX)?;
            if want {
                x86::mov_ri(w, R8, 0)?;
            }
        }
        ShiftKind::Asr => {
            let big = w.new_label();
            x86::alu_ri(w, Alu::Cmp, ECX, 32)?;
            x86::jcc(w, Cc::Ae, big)?;
            x86::shift_cl(w, Shift::Sar, EDX)?;
            if want {
                x86::setcc_r(w, Cc::B, R8)?;
            }
            x86::jmp(w, done)?;
            w.bind(big)?;
            x86::shift_ri(w, Shift::Sar, EDX, 31)?;
            if want {
                x86::mov_rr(w, R8, EDX)?;
                x86::alu_ri(w, Alu::And, R8, 1)?;
            }
        }
        ShiftKind::Ror => {
            let whole: Label = w.new_label();
            x86::test_ri(w, ECX, 31)?;
            x86::jcc(w, Cc::E, whole)?;
            x86::shift_cl(w, Shift::Ror, EDX)?;
            w.bind(whole)?;
            if want {
                // The carry is the top bit of the result, a whole turn included.
                x86::mov_rr(w, R8, EDX)?;
                x86::shift_ri(w, Shift::Shr, R8, 31)?;
            }
        }
        ShiftKind::Rrx => return Err(EmitError::NotNative { index }),
    }
    w.bind(done)?;
    Ok(if want { Carry::InR8 } else { Carry::Unchanged })
}
