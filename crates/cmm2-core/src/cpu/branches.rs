//! The operands of the branch instructions, in `cmm2-core`'s own words.
//!
//! [`GuestInstr::branch_operands`] answers for every branch form a translator covers what the
//! instruction branches to and under what rule, as the interpreter computes it. No type of the
//! interpreter's core appears in it.
//!
//! An offset is added, wrapping, to the architecture's value of the PC: the instruction's own
//! address plus 4, whatever the instruction's length. The target's bit 0 is then dropped, as the
//! interpreter's branch write does.
//!
//! What a branch costs and writes, as the interpreter does it outside an IT block:
//!
//! - `Jump`, `Link`, and the register forms always branch. `Jump` takes 3 cycles, `Link` 4 and
//!   the register forms 3.
//! - `Conditional` takes 3 cycles when it branches and 1 when it does not, and then the next
//!   instruction is the one after it.
//! - `CompareZero` takes 1 cycle either way, and when it does not branch the next instruction is
//!   the one after it. It reads its register and changes no flag.
//! - `Link` writes `LR` with the instruction's address plus 4 (the base of its offset) and bit 0
//!   set. A register form that links (`BLX`) writes `LR` with the address of the next
//!   instruction, which is its own address plus 2, and bit 0 set. The register is read before
//!   `LR` is written.
//! - A register form sets EPSR.T from bit 0 of its target, and branches to the target with bit 0
//!   dropped. In handler mode a target whose bits 31:28 are all ones is an exception return, for
//!   `BX` and not for `BLX`; this descriptor says nothing of that, and the runner in front of a
//!   translated block is what keeps the form out of handler mode.

use super::GuestInstr;
use super::operands::index;
use zmu_cortex_m::core::condition::Condition;
use zmu_cortex_m::core::instruction::Instruction;

/// The condition of a conditional branch, by the architecture's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchCondition {
    /// Z set.
    Eq,
    /// Z clear.
    Ne,
    /// C set.
    Cs,
    /// C clear.
    Cc,
    /// N set.
    Mi,
    /// N clear.
    Pl,
    /// V set.
    Vs,
    /// V clear.
    Vc,
    /// C set and Z clear.
    Hi,
    /// C clear or Z set.
    Ls,
    /// N equal to V.
    Ge,
    /// N not equal to V.
    Lt,
    /// Z clear and N equal to V.
    Gt,
    /// Z set or N not equal to V.
    Le,
}

/// What a branch does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchKind {
    /// `B`, every form: always branches, 3 cycles.
    Jump {
        /// Added to the PC value to make the target.
        offset: i32,
    },
    /// `B<cond>`, both forms: branches when the condition holds on the flags.
    Conditional {
        /// The condition.
        cond: BranchCondition,
        /// Added to the PC value to make the target.
        offset: i32,
    },
    /// `BL`: writes `LR`, then branches. 4 cycles.
    Link {
        /// Added to the PC value to make the target.
        offset: i32,
    },
    /// `BX` and `BLX` register: branch to the register's value, as the module note says.
    Register {
        /// The register holding the target, 0 to 15.
        rm: u8,
        /// `BLX`: write `LR` too.
        link: bool,
    },
    /// `CBZ` and `CBNZ`: branch when the register is zero, or when it is not.
    CompareZero {
        /// The register tested, 0 to 7.
        rn: u8,
        /// Added to the PC value to make the target.
        offset: u32,
        /// `CBZ` branches on zero, `CBNZ` on anything else.
        if_zero: bool,
    },
}

/// A branch instruction, described.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchOperands {
    /// What it does.
    pub kind: BranchKind,
    /// The instruction's length in bytes, 2 or 4.
    pub size: u8,
}

fn condition(cond: Condition) -> Option<BranchCondition> {
    Some(match cond {
        Condition::EQ => BranchCondition::Eq,
        Condition::NE => BranchCondition::Ne,
        Condition::CS => BranchCondition::Cs,
        Condition::CC => BranchCondition::Cc,
        Condition::MI => BranchCondition::Mi,
        Condition::PL => BranchCondition::Pl,
        Condition::VS => BranchCondition::Vs,
        Condition::VC => BranchCondition::Vc,
        Condition::HI => BranchCondition::Hi,
        Condition::LS => BranchCondition::Ls,
        Condition::GE => BranchCondition::Ge,
        Condition::LT => BranchCondition::Lt,
        Condition::GT => BranchCondition::Gt,
        Condition::LE => BranchCondition::Le,
        // The decoder never makes an always-branch of the conditional form.
        Condition::AL => return None,
    })
}

impl GuestInstr {
    /// The operands of a branch instruction, or `None` for everything else. Describing a branch
    /// is not covering it: a register form that names SP or PC is described as it is, and
    /// [`GuestInstr::shape`] is what says it names them.
    pub fn branch_operands(&self) -> Option<BranchOperands> {
        let (kind, size) = match &self.0 {
            Instruction::B_t24 { imm32, thumb32 } => (
                BranchKind::Jump { offset: *imm32 },
                if *thumb32 { 4 } else { 2 },
            ),
            Instruction::B_t13 { params, thumb32 } => (
                BranchKind::Conditional {
                    cond: condition(params.cond)?,
                    offset: params.imm32,
                },
                if *thumb32 { 4 } else { 2 },
            ),
            Instruction::BL { imm32 } => (BranchKind::Link { offset: *imm32 }, 4),
            Instruction::BX { rm } => (
                BranchKind::Register {
                    rm: index(*rm),
                    link: false,
                },
                2,
            ),
            Instruction::BLX { rm } => (
                BranchKind::Register {
                    rm: index(*rm),
                    link: true,
                },
                2,
            ),
            Instruction::CBZ { params } => (
                BranchKind::CompareZero {
                    rn: index(params.rn),
                    offset: params.imm32,
                    if_zero: true,
                },
                2,
            ),
            Instruction::CBNZ { params } => (
                BranchKind::CompareZero {
                    rn: index(params.rn),
                    offset: params.imm32,
                    if_zero: false,
                },
                2,
            ),
            _ => return None,
        };
        Some(BranchOperands { kind, size })
    }
}
