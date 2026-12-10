//! The emitter: x86-64 for the data-processing forms of the covered list (plan section 5), and
//! for the branch a block ends with (`branch`).
//!
//! Every instruction is emitted from the core's descriptor of its operands and works on the
//! context struct in memory, flags included: the ARM flags live in four words, and each
//! instruction that sets them recomputes them from its own result, with the host's flags read
//! at once into memory and never kept. A shifter or an immediate hands its carry to the logical
//! operations in `r8`, and every shift is built from the rules of the architecture, not from
//! what the host's own shifts happen to do: a count of 0, 32 or more, and the carry out of
//! each.
//!
//! The generated code reads and writes the context and nothing else. It touches `eax`,
//! `ecx`, `edx` and `r8d` only, never divides, never calls and never leaves the block but at
//! its last `ret`.
//!
//! The context holds the sixteen registers by number, then the flags, as [`super::native`]'s
//! `NativeContext` lays them out; the offsets below are checked against that layout there.

use super::x86::{self, Alu, Cc, EAX, EDX, R8};
use crate::block::{BuiltBlock, Coverage};
use crate::writer::{Writer, WriterError};
use cmm2_core::{CarryOut, DataOp, DataOperands, Operand};

/// Where the flags sit in the context, one word each holding 0 or 1.
pub(super) const FLAG_N: u8 = 64;
pub(super) const FLAG_Z: u8 = 68;
pub(super) const FLAG_C: u8 = 72;
pub(super) const FLAG_V: u8 = 76;
/// How the block ended, and how many instructions a bail had finished.
pub(super) const EXIT: u8 = 80;
pub(super) const DONE: u8 = 84;
/// Where LR and PC sit among the registers.
pub(super) const LR: u8 = 56;
pub(super) const PC: u8 = 60;

/// Why a block could not be emitted.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EmitError {
    /// The instruction at this index is not native here: it is the interpreter's, or a branch
    /// that is not the last of its block.
    NotNative { index: usize },
    /// The instruction at this index names SP or PC, which the context's registers do not
    /// stand for.
    NamesSpOrPc { index: usize },
    /// The writer refused a byte or a label.
    Writer(WriterError),
}

impl From<WriterError> for EmitError {
    fn from(error: WriterError) -> EmitError {
        EmitError::Writer(error)
    }
}

type Emit = Result<(), EmitError>;

/// Emit `block`'s instructions in order, then `ret`. A branch is the last instruction of a
/// block and ends it with its own `ret`s.
pub(crate) fn emit_block(w: &mut Writer<'_>, block: &BuiltBlock) -> Emit {
    let last = block.instructions.len().saturating_sub(1);
    for (index, planned) in block.instructions.iter().enumerate() {
        if planned.coverage != Coverage::Covered {
            return Err(EmitError::NotNative { index });
        }
        if let Some(described) = planned.instr.operands() {
            emit_instruction(w, &described, index)?;
        } else if let (Some(branch), true) = (planned.instr.branch_operands(), index == last) {
            return branch::emit_branch(w, &branch, planned.address, index);
        } else {
            return Err(EmitError::NotNative { index });
        }
    }
    x86::ret(w)?;
    Ok(())
}

/// The context offset of register `n`, refusing SP and PC.
fn at(n: u8, index: usize) -> Result<u8, EmitError> {
    if n == 13 || n >= 15 {
        Err(EmitError::NamesSpOrPc { index })
    } else {
        Ok(4 * n)
    }
}

/// Where the carry a second operand hands on is.
#[derive(Clone, Copy)]
enum Carry {
    /// The flag as it was: nothing to do.
    Unchanged,
    /// A known value.
    Const(bool),
    /// In the low byte of `r8`.
    InR8,
}

/// Emit one described instruction. `index` is its place in the block, for the errors.
pub(super) fn emit_instruction(w: &mut Writer<'_>, d: &DataOperands, index: usize) -> Emit {
    let rd = d.rd.map(|n| at(n, index)).transpose()?;
    let rn = d.rn.map(|n| at(n, index)).transpose()?;
    match d.op {
        DataOp::Nop => return Ok(()),
        DataOp::Movt => {
            let (Some(rd), Operand::Imm { value, .. }) = (rd, d.operand) else {
                return Err(EmitError::NotNative { index });
            };
            x86::load(w, EAX, rd)?;
            x86::alu_ri(w, Alu::And, EAX, 0xFFFF)?;
            x86::alu_ri(w, Alu::Or, EAX, value << 16)?;
            x86::store(w, rd, EAX)?;
            return Ok(());
        }
        _ => {}
    }
    let logical = !matches!(
        d.op,
        DataOp::Add
            | DataOp::Sub
            | DataOp::Rsb
            | DataOp::Adc
            | DataOp::Sbc
            | DataOp::Cmp
            | DataOp::Cmn
    );
    let carry = second_operand(w, d, logical && d.set_flags, index)?;
    let first = |w: &mut Writer<'_>| -> Emit {
        let rn = rn.ok_or(EmitError::NotNative { index })?;
        Ok(x86::load(w, EAX, rn)?)
    };
    match d.op {
        DataOp::Mov => x86::mov_rr(w, EAX, EDX)?,
        DataOp::Mvn => {
            x86::not_r(w, EDX)?;
            x86::mov_rr(w, EAX, EDX)?;
        }
        DataOp::And | DataOp::Tst => {
            first(w)?;
            x86::alu_rr(w, Alu::And, EAX, EDX)?;
        }
        DataOp::Orr => {
            first(w)?;
            x86::alu_rr(w, Alu::Or, EAX, EDX)?;
        }
        DataOp::Eor | DataOp::Teq => {
            first(w)?;
            x86::alu_rr(w, Alu::Xor, EAX, EDX)?;
        }
        DataOp::Bic => {
            first(w)?;
            x86::not_r(w, EDX)?;
            x86::alu_rr(w, Alu::And, EAX, EDX)?;
        }
        DataOp::Orn => {
            first(w)?;
            x86::not_r(w, EDX)?;
            x86::alu_rr(w, Alu::Or, EAX, EDX)?;
        }
        DataOp::Add | DataOp::Cmn => {
            first(w)?;
            x86::alu_rr(w, Alu::Add, EAX, EDX)?;
        }
        DataOp::Adc => {
            first(w)?;
            // The host's carry takes the ARM flag, so the add carries it in.
            x86::bt_mem(w, FLAG_C, 0)?;
            x86::alu_rr(w, Alu::Adc, EAX, EDX)?;
        }
        DataOp::Sub | DataOp::Cmp => {
            first(w)?;
            x86::alu_rr(w, Alu::Sub, EAX, EDX)?;
        }
        DataOp::Sbc => {
            first(w)?;
            // ARM's carry is the host's borrow turned over: the host's carry takes 1 - C.
            x86::cmp_mem_imm8(w, FLAG_C, 1)?;
            x86::alu_rr(w, Alu::Sbb, EAX, EDX)?;
        }
        DataOp::Rsb => {
            first(w)?;
            x86::alu_rr(w, Alu::Sub, EDX, EAX)?;
            x86::mov_rr(w, EAX, EDX)?;
        }
        DataOp::Movt | DataOp::Nop => unreachable!("handled above"),
    }
    if let Some(rd) = rd {
        x86::store(w, rd, EAX)?;
    }
    if !d.set_flags {
        return Ok(());
    }
    if logical {
        x86::test_rr(w, EAX, EAX)?;
        x86::setcc_mem(w, Cc::S, FLAG_N)?;
        x86::setcc_mem(w, Cc::E, FLAG_Z)?;
        match carry {
            Carry::Unchanged => {}
            Carry::Const(value) => {
                x86::mov_ri(w, R8, u32::from(value))?;
                x86::store_u8(w, FLAG_C, R8)?;
            }
            Carry::InR8 => x86::store_u8(w, FLAG_C, R8)?,
        }
    } else {
        // The host's carry is ARM's for an addition and its complement for a subtraction.
        let carry_cc = match d.op {
            DataOp::Add | DataOp::Adc | DataOp::Cmn => Cc::B,
            _ => Cc::Ae,
        };
        x86::setcc_mem(w, Cc::S, FLAG_N)?;
        x86::setcc_mem(w, Cc::E, FLAG_Z)?;
        x86::setcc_mem(w, carry_cc, FLAG_C)?;
        x86::setcc_mem(w, Cc::O, FLAG_V)?;
    }
    Ok(())
}

/// The second operand into `edx`, with the carry it hands on when `want_carry` says the
/// instruction will use it.
fn second_operand(
    w: &mut Writer<'_>,
    d: &DataOperands,
    want_carry: bool,
    index: usize,
) -> Result<Carry, EmitError> {
    match d.operand {
        Operand::None => Err(EmitError::NotNative { index }),
        Operand::Imm { value, carry } => {
            x86::mov_ri(w, EDX, value)?;
            Ok(match carry {
                CarryOut::Unchanged => Carry::Unchanged,
                CarryOut::Fixed(value) => Carry::Const(value),
            })
        }
        Operand::Reg { rm, shift } => {
            x86::load(w, EDX, at(rm, index)?)?;
            immediate_shift(w, shift, want_carry)
        }
        Operand::ShiftedByReg {
            value,
            kind,
            amount,
        } => {
            let (value, amount) = (at(value, index)?, at(amount, index)?);
            register_shift(w, value, kind, amount, want_carry, index)
        }
    }
}

mod branch;
mod shift;
use shift::{immediate_shift, register_shift};

#[cfg(test)]
mod tests;
