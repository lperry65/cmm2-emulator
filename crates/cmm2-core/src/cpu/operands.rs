//! The operands of the data-processing instructions, in `cmm2-core`'s own words.
//!
//! [`GuestInstr::shape`] says which operation an instruction is. A translator also needs to
//! know what it works on, and that is what [`GuestInstr::operands`] answers for every
//! data-processing form the translator covers: the registers, the immediate, the shift, whether
//! the flags are written and what carry a shifted or immediate operand hands on. No type of the
//! interpreter's core appears in it.
//!
//! The descriptor says what the interpreter does, flags included, and no more:
//!
//! - `Add`, `Sub`, `Rsb`, `Adc`, `Sbc`, `Cmp` and `Cmn` write N, Z, C and V from the sum.
//! - `And`, `Orr`, `Eor`, `Bic`, `Orn`, `Tst`, `Teq`, `Mov` and `Mvn` write N and Z from the
//!   result and C from the second operand's carry out; V stays.
//! - `Movt` and `Nop` write no flag.
//!
//! `set_flags` says whether the instruction writes them at all. It is resolved for code that
//! runs outside an IT block, which is the only place a translated block runs: the forms that
//! set the flags when they are not in an IT block are reported as setting them.

use super::GuestInstr;
use zmu_cortex_m::core::instruction::{Imm32Carry, Instruction, SRType, SetFlags};
use zmu_cortex_m::core::register::Reg;

/// The operation, with the family's flag rule in the module note.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataOp {
    /// Copy the second operand. The shifts are this operation over a shifted operand.
    Mov,
    /// Copy the complement of the second operand.
    Mvn,
    /// First operand plus second.
    Add,
    /// First operand minus second.
    Sub,
    /// Second operand minus first.
    Rsb,
    /// First operand plus second plus the carry flag.
    Adc,
    /// First operand minus second, less one when the carry flag is clear.
    Sbc,
    /// First operand and second.
    And,
    /// First operand or second.
    Orr,
    /// First operand exclusive-or second.
    Eor,
    /// First operand and the complement of the second.
    Bic,
    /// First operand or the complement of the second.
    Orn,
    /// And, flags only.
    Tst,
    /// Exclusive-or, flags only.
    Teq,
    /// Subtract, flags only.
    Cmp,
    /// Add, flags only.
    Cmn,
    /// Replace the top half of the destination with the 16-bit immediate. No flags.
    Movt,
    /// Do nothing.
    Nop,
}

/// A shift or rotate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShiftKind {
    /// Logical shift left.
    Lsl,
    /// Logical shift right.
    Lsr,
    /// Arithmetic shift right.
    Asr,
    /// Rotate right.
    Ror,
    /// Rotate right by one through the carry flag.
    Rrx,
}

/// An immediate shift: the kind and the amount as the interpreter applies it. An amount of 0
/// is no shift at all, whatever the kind, and leaves the carry as it was. A right shift by 32
/// is stored as 32 and an `Rrx` as 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImmShift {
    /// The kind of shift.
    pub kind: ShiftKind,
    /// How far, in bits.
    pub amount: u8,
}

/// The carry a second operand hands to the flags of a logical operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarryOut {
    /// The carry flag as it was before the instruction.
    Unchanged,
    /// This carry, whatever the flag was.
    Fixed(bool),
}

/// The second operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operand {
    /// There is none (`Nop`).
    None,
    /// An immediate. For `Movt` this is the 16-bit value, not yet in the top half.
    Imm {
        /// The value, after any modified-immediate expansion.
        value: u32,
        /// The carry it hands on.
        carry: CarryOut,
    },
    /// A register, shifted by an immediate amount.
    Reg {
        /// The register number, 0 to 15.
        rm: u8,
        /// The shift.
        shift: ImmShift,
    },
    /// A register shifted by the low byte of another. The amount is that byte as it stands,
    /// 0 to 255, so a shift of 32 or more is possible. `kind` is never `Rrx`.
    ShiftedByReg {
        /// The register shifted.
        value: u8,
        /// The kind of shift.
        kind: ShiftKind,
        /// The register whose low byte is the amount.
        amount: u8,
    },
}

/// What a data-processing instruction works on and does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataOperands {
    /// The operation.
    pub op: DataOp,
    /// The destination register, 0 to 15, or `None` for the forms that only set flags.
    pub rd: Option<u8>,
    /// The first operand register, or `None` for the forms that have only a second operand.
    /// `Movt` reads its destination, and reports no `rn`: the destination is the operand.
    pub rn: Option<u8>,
    /// The second operand.
    pub operand: Operand,
    /// Whether the instruction writes the flags its family writes.
    pub set_flags: bool,
    /// The instruction's length in bytes, 2 or 4.
    pub size: u8,
}

pub(super) fn index(reg: Reg) -> u8 {
    reg as u32 as u8
}

fn flags(setflags: SetFlags) -> bool {
    match setflags {
        SetFlags::True | SetFlags::NotInITBlock => true,
        SetFlags::False => false,
    }
}

fn kind(shift_t: SRType) -> ShiftKind {
    match shift_t {
        SRType::LSL => ShiftKind::Lsl,
        SRType::LSR => ShiftKind::Lsr,
        SRType::ASR => ShiftKind::Asr,
        SRType::ROR => ShiftKind::Ror,
        SRType::RRX => ShiftKind::Rrx,
    }
}

fn size(thumb32: bool) -> u8 {
    if thumb32 { 4 } else { 2 }
}

/// An immediate and its carry. The interpreter keeps two precomputed answers, one for each
/// carry flag; they either agree (the immediate was rotated and the carry is the rotation's),
/// or they say "the carry stays". Any other pair is not a form the decoder produces.
fn immediate(imm32: Imm32Carry) -> Option<Operand> {
    match imm32 {
        Imm32Carry::NoCarry { imm32 } => Some(Operand::Imm {
            value: imm32,
            carry: CarryOut::Unchanged,
        }),
        Imm32Carry::Carry { imm32_c0, imm32_c1 } => {
            let ((v0, c0), (v1, c1)) = (imm32_c0, imm32_c1);
            if v0 != v1 {
                None
            } else if c0 == c1 {
                Some(Operand::Imm {
                    value: v0,
                    carry: CarryOut::Fixed(c0),
                })
            } else if !c0 && c1 {
                Some(Operand::Imm {
                    value: v0,
                    carry: CarryOut::Unchanged,
                })
            } else {
                None
            }
        }
    }
}

fn shifted(rm: Reg, shift_t: SRType, shift_n: u8) -> Operand {
    Operand::Reg {
        rm: index(rm),
        shift: ImmShift {
            kind: kind(shift_t),
            amount: shift_n,
        },
    }
}

fn plain(rm: Reg) -> Operand {
    shifted(rm, SRType::LSL, 0)
}

impl GuestInstr {
    /// The operands of a data-processing instruction, or `None` for everything else: the
    /// branches, every form this vocabulary does not name, and a form whose immediate carries
    /// a pair of answers that no decoder produces.
    ///
    /// Describing an instruction is not covering it: a form that names SP or PC is described
    /// here as it is, and [`GuestInstr::shape`] is what says it names them. The one form that
    /// names SP and is not described is ADD (SP plus register), whose first operand is SP by
    /// the shape of the instruction and has no field here.
    pub fn operands(&self) -> Option<DataOperands> {
        use Instruction::*;
        // (op, rd, rn, operand, set_flags, thumb32)
        let (op, rd, rn, operand, set_flags, thumb32) = match &self.0 {
            MOV_reg { params, thumb32 } => (
                DataOp::Mov,
                Some(params.rd),
                None,
                plain(params.rm),
                flags(params.setflags),
                *thumb32,
            ),
            MOV_imm { params, thumb32 } => (
                DataOp::Mov,
                Some(params.rd),
                None,
                immediate(params.imm32)?,
                flags(params.setflags),
                *thumb32,
            ),
            MVN_reg { params, thumb32 } => (
                DataOp::Mvn,
                Some(params.rd),
                None,
                shifted(params.rm, params.shift_t, params.shift_n),
                flags(params.setflags),
                *thumb32,
            ),
            MVN_imm { params } => (
                DataOp::Mvn,
                Some(params.rd),
                None,
                immediate(params.imm32)?,
                flags(params.setflags),
                true,
            ),
            ADD_reg { params, thumb32 } => three(DataOp::Add, params, *thumb32),
            SUB_reg { params, thumb32 } => three(DataOp::Sub, params, *thumb32),
            RSB_reg { params, thumb32 } => three(DataOp::Rsb, params, *thumb32),
            ADC_reg { params, thumb32 } => three(DataOp::Adc, params, *thumb32),
            SBC_reg { params, thumb32 } => three(DataOp::Sbc, params, *thumb32),
            AND_reg { params, thumb32 } => three(DataOp::And, params, *thumb32),
            ORR_reg { params, thumb32 } => three(DataOp::Orr, params, *thumb32),
            EOR_reg { params, thumb32 } => three(DataOp::Eor, params, *thumb32),
            BIC_reg { params, thumb32 } => three(DataOp::Bic, params, *thumb32),
            ORN_reg { params } => three(DataOp::Orn, params, true),
            ADD_imm { params, thumb32 } => arith_imm(DataOp::Add, params, *thumb32),
            SUB_imm { params, thumb32 } => arith_imm(DataOp::Sub, params, *thumb32),
            RSB_imm { params, thumb32 } => arith_imm(DataOp::Rsb, params, *thumb32),
            ADC_imm { params } => arith_imm(DataOp::Adc, params, true),
            SBC_imm { params } => arith_imm(DataOp::Sbc, params, true),
            AND_imm { params } => logic_imm(DataOp::And, params)?,
            ORR_imm { params } => logic_imm(DataOp::Orr, params)?,
            EOR_imm { params } => logic_imm(DataOp::Eor, params)?,
            BIC_imm { params } => logic_imm(DataOp::Bic, params)?,
            ORN_imm { params } => logic_imm(DataOp::Orn, params)?,
            TST_reg { params, thumb32 } => test_reg(DataOp::Tst, params, *thumb32),
            TEQ_reg { params } => test_reg(DataOp::Teq, params, true),
            CMP_reg { params, thumb32 } => test_reg(DataOp::Cmp, params, *thumb32),
            CMN_reg { params, thumb32 } => test_reg(DataOp::Cmn, params, *thumb32),
            TST_imm { params } => (
                DataOp::Tst,
                None,
                Some(params.rn),
                immediate(params.imm32)?,
                true,
                true,
            ),
            TEQ_imm { params } => (
                DataOp::Teq,
                None,
                Some(params.rn),
                immediate(params.imm32)?,
                true,
                true,
            ),
            CMP_imm { params, thumb32 } => (
                DataOp::Cmp,
                None,
                Some(params.r),
                Operand::Imm {
                    value: params.imm32,
                    carry: CarryOut::Unchanged,
                },
                true,
                *thumb32,
            ),
            CMN_imm { params } => (
                DataOp::Cmn,
                None,
                Some(params.r),
                Operand::Imm {
                    value: params.imm32,
                    carry: CarryOut::Unchanged,
                },
                true,
                true,
            ),
            LSL_imm { params, thumb32 } => shift_imm(ShiftKind::Lsl, params, *thumb32),
            LSR_imm { params, thumb32 } => shift_imm(ShiftKind::Lsr, params, *thumb32),
            ASR_imm { params, thumb32 } => shift_imm(ShiftKind::Asr, params, *thumb32),
            ROR_imm { params } => shift_imm(ShiftKind::Ror, params, true),
            LSL_reg { params, thumb32 } => shift_reg(ShiftKind::Lsl, params, *thumb32),
            LSR_reg { params, thumb32 } => shift_reg(ShiftKind::Lsr, params, *thumb32),
            ASR_reg { params, thumb32 } => shift_reg(ShiftKind::Asr, params, *thumb32),
            ROR_reg { params, thumb32 } => shift_reg(ShiftKind::Ror, params, *thumb32),
            MOVT { params } => (
                DataOp::Movt,
                Some(params.rd),
                None,
                Operand::Imm {
                    value: u32::from(params.imm16),
                    carry: CarryOut::Unchanged,
                },
                false,
                true,
            ),
            NOP { thumb32 } => (DataOp::Nop, None, None, Operand::None, false, *thumb32),
            _ => return None,
        };
        Some(DataOperands {
            op,
            rd: rd.map(index),
            rn: rn.map(index),
            operand,
            set_flags,
            size: size(thumb32),
        })
    }
}

type Parts = (DataOp, Option<Reg>, Option<Reg>, Operand, bool, bool);

use zmu_cortex_m::core::instruction::{
    Reg2ImmCarryParams, Reg2ImmParams, Reg2ShiftNParams, Reg2ShiftNoSetFlagsParams, Reg3Params,
    Reg3ShiftParams,
};

fn three(op: DataOp, params: &Reg3ShiftParams, thumb32: bool) -> Parts {
    (
        op,
        Some(params.rd),
        Some(params.rn),
        shifted(params.rm, params.shift_t, params.shift_n),
        flags(params.setflags),
        thumb32,
    )
}

fn arith_imm(op: DataOp, params: &Reg2ImmParams, thumb32: bool) -> Parts {
    (
        op,
        Some(params.rd),
        Some(params.rn),
        Operand::Imm {
            value: params.imm32,
            carry: CarryOut::Unchanged,
        },
        flags(params.setflags),
        thumb32,
    )
}

fn logic_imm(op: DataOp, params: &Reg2ImmCarryParams) -> Option<Parts> {
    Some((
        op,
        Some(params.rd),
        Some(params.rn),
        immediate(params.imm32)?,
        params.setflags,
        true,
    ))
}

fn test_reg(op: DataOp, params: &Reg2ShiftNoSetFlagsParams, thumb32: bool) -> Parts {
    (
        op,
        None,
        Some(params.rn),
        shifted(params.rm, params.shift_t, params.shift_n),
        true,
        thumb32,
    )
}

fn shift_imm(shift: ShiftKind, params: &Reg2ShiftNParams, thumb32: bool) -> Parts {
    (
        DataOp::Mov,
        Some(params.rd),
        None,
        Operand::Reg {
            rm: index(params.rm),
            shift: ImmShift {
                kind: shift,
                amount: params.shift_n,
            },
        },
        flags(params.setflags),
        thumb32,
    )
}

fn shift_reg(shift: ShiftKind, params: &Reg3Params, thumb32: bool) -> Parts {
    (
        DataOp::Mov,
        Some(params.rd),
        None,
        Operand::ShiftedByReg {
            value: index(params.rn),
            kind: shift,
            amount: index(params.rm),
        },
        flags(params.setflags),
        thumb32,
    )
}
