//! The branches: the one instruction a block may end with, emitted from the core's descriptor of
//! it. Each outcome writes the next pc and says how the block ended in the context's exit word
//! (see [`super::super::native`]): a branch that is not taken writes nothing and leaves the
//! runner's own next pc and exit word, so its code is a `ret`.
//!
//! A `BX` or `BLX` register whose target has bit 0 clear leaves the block with `bail` instead
//! of branching: the interpreter's `step` sets EPSR.T from that bit (so it clears T) and
//! raises whatever it raises, and the block's context carries no T. The test of bit 0 is made
//! before `LR` is written, so a bail leaves the machine as it was in front of the branch.
//!
//! The other half of that limit: a `BX` or `BLX` to an odd target that runs here writes no T
//! either, where the interpreter writes 1. The two agree only while T is 1 at block entry,
//! which holds in every run of real code; the entry check of the strategy has to require it.
//!
//! The target of a branch is the instruction's own address plus 4 (the architecture's PC value)
//! plus the offset, with bit 0 dropped, all with wrapping arithmetic, as the interpreter does.

use super::{DONE, EXIT, Emit, FLAG_C, FLAG_N, FLAG_V, FLAG_Z, LR, PC, at};
use crate::host::native::{EXIT_BAILED, EXIT_BRANCHED};
use crate::host::x86::{self, Alu, Cc, EAX, ECX};
use crate::writer::{Label, Writer};
use cmm2_core::{BranchCondition, BranchKind, BranchOperands};

/// Where a branch from `address` with this offset lands.
fn target(address: u32, offset: u32) -> u32 {
    address.wrapping_add(4).wrapping_add(offset) & !1
}

/// The branch is taken: write the target and the exit word, and leave.
fn take(w: &mut Writer<'_>, to: u32) -> Emit {
    x86::store_imm(w, PC, to)?;
    x86::store_imm(w, EXIT, EXIT_BRANCHED)?;
    Ok(x86::ret(w)?)
}

/// Leave in front of the instruction at `address`, the `index`th of the block, with the
/// machine as it is: the instructions before it are finished and nothing of it has run. The
/// runner charges those and the interpreter's `step` runs the one left.
pub(super) fn bail(w: &mut Writer<'_>, address: u32, index: usize) -> Emit {
    x86::store_imm(w, PC, address)?;
    x86::store_imm(w, DONE, index as u32)?;
    x86::store_imm(w, EXIT, EXIT_BAILED)?;
    Ok(x86::ret(w)?)
}

/// Jump to `to` when the flag word holds 1.
fn when_set(w: &mut Writer<'_>, flag: u8, to: Label) -> Emit {
    x86::cmp_mem_imm8(w, flag, 0)?;
    Ok(x86::jcc(w, Cc::Ne, to)?)
}

/// Jump to `to` when the flag word holds 0.
fn when_clear(w: &mut Writer<'_>, flag: u8, to: Label) -> Emit {
    x86::cmp_mem_imm8(w, flag, 0)?;
    Ok(x86::jcc(w, Cc::E, to)?)
}

/// Leave the host's zero flag set when N equals V.
fn n_against_v(w: &mut Writer<'_>) -> Emit {
    x86::load(w, EAX, FLAG_N)?;
    x86::load(w, ECX, FLAG_V)?;
    Ok(x86::alu_rr(w, Alu::Xor, EAX, ECX)?)
}

/// Code that jumps to `taken` when the condition holds on the flags in the context and
/// otherwise reaches the end of itself, or jumps to `not_taken`, which is bound right there.
fn condition(w: &mut Writer<'_>, cond: BranchCondition, taken: Label, not_taken: Label) -> Emit {
    match cond {
        BranchCondition::Eq => when_set(w, FLAG_Z, taken),
        BranchCondition::Ne => when_clear(w, FLAG_Z, taken),
        BranchCondition::Cs => when_set(w, FLAG_C, taken),
        BranchCondition::Cc => when_clear(w, FLAG_C, taken),
        BranchCondition::Mi => when_set(w, FLAG_N, taken),
        BranchCondition::Pl => when_clear(w, FLAG_N, taken),
        BranchCondition::Vs => when_set(w, FLAG_V, taken),
        BranchCondition::Vc => when_clear(w, FLAG_V, taken),
        BranchCondition::Hi => {
            when_clear(w, FLAG_C, not_taken)?;
            when_clear(w, FLAG_Z, taken)
        }
        BranchCondition::Ls => {
            when_set(w, FLAG_Z, taken)?;
            when_clear(w, FLAG_C, taken)
        }
        BranchCondition::Ge => {
            n_against_v(w)?;
            Ok(x86::jcc(w, Cc::E, taken)?)
        }
        BranchCondition::Lt => {
            n_against_v(w)?;
            Ok(x86::jcc(w, Cc::Ne, taken)?)
        }
        BranchCondition::Gt => {
            when_set(w, FLAG_Z, not_taken)?;
            n_against_v(w)?;
            Ok(x86::jcc(w, Cc::E, taken)?)
        }
        BranchCondition::Le => {
            when_set(w, FLAG_Z, taken)?;
            n_against_v(w)?;
            Ok(x86::jcc(w, Cc::Ne, taken)?)
        }
    }
}

/// Emit the branch at `address`, the `index`th instruction of its block, with everything it
/// does and its `ret`s.
pub(super) fn emit_branch(
    w: &mut Writer<'_>,
    branch: &BranchOperands,
    address: u32,
    index: usize,
) -> Emit {
    match branch.kind {
        BranchKind::Jump { offset } => take(w, target(address, offset as u32)),
        BranchKind::Link { offset } => {
            // The interpreter writes the PC value, Thumb bit set.
            x86::store_imm(w, LR, address.wrapping_add(4) | 1)?;
            take(w, target(address, offset as u32))
        }
        BranchKind::Conditional { cond, offset } => {
            let (taken, not_taken) = (w.new_label(), w.new_label());
            condition(w, cond, taken, not_taken)?;
            w.bind(not_taken)?;
            x86::ret(w)?;
            w.bind(taken)?;
            take(w, target(address, offset as u32))
        }
        BranchKind::CompareZero {
            rn,
            offset,
            if_zero,
        } => {
            let rn = at(rn, index)?;
            let taken = w.new_label();
            x86::load(w, EAX, rn)?;
            x86::test_rr(w, EAX, EAX)?;
            x86::jcc(w, if if_zero { Cc::E } else { Cc::Ne }, taken)?;
            x86::ret(w)?;
            w.bind(taken)?;
            take(w, target(address, offset))
        }
        BranchKind::Register { rm, link } => {
            let rm = at(rm, index)?;
            let bails = w.new_label();
            x86::load(w, EAX, rm)?;
            x86::test_ri(w, EAX, 1)?;
            x86::jcc(w, Cc::E, bails)?;
            if link {
                // The interpreter writes the address of the instruction after this one, as
                // its PC value less 2, with the Thumb bit set. The target was read above.
                let pc = address.wrapping_add(4);
                x86::store_imm(w, LR, ((pc.wrapping_sub(2) >> 1) << 1) | 1)?;
            }
            x86::alu_ri(w, Alu::And, EAX, 0xFFFF_FFFE)?;
            x86::store(w, PC, EAX)?;
            x86::store_imm(w, EXIT, EXIT_BRANCHED)?;
            x86::ret(w)?;
            w.bind(bails)?;
            bail(w, address, index)
        }
    }
}
