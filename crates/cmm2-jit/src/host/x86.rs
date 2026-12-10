//! The x86-64 instructions the emitter uses, one function each, writing into a
//! [`Writer`]. Every one works on 32-bit operands except the byte forms (`load_u8`,
//! `store_u8` and `setcc_*`), with the context pointer in `rdi` as the base of every memory
//! operand, so a displacement is a single byte and the generated code reaches nothing but the
//! context. Each encoding was checked byte for byte against
//! GNU `as` (the tests below carry the AT&T text of each one).
//!
//! Registers are numbers: `EAX` 0, `ECX` 1, `EDX` 2, and `R8` for the extra one.
//! Only caller-saved registers are named, so a block returns with the callee-saved ones as it
//! found them.

use crate::writer::{Label, Writer, WriterError};

/// A host register, by its number in the instruction encoding.
pub(crate) type Reg = u8;

pub(crate) const EAX: Reg = 0;
pub(crate) const ECX: Reg = 1;
pub(crate) const EDX: Reg = 2;
pub(crate) const R8: Reg = 8;

/// The register holding the context pointer on entry: the first System V argument.
const CONTEXT: u8 = 7; // rdi

pub(crate) type Emit = Result<(), WriterError>;

/// The two-operand integer instructions, by the opcode of their `op r/m32, r32` form.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Alu {
    Add,
    Or,
    Adc,
    Sbb,
    And,
    Sub,
    Xor,
    Cmp,
}

impl Alu {
    /// The `op r/m32, r32` opcode.
    fn opcode(self) -> u8 {
        match self {
            Alu::Add => 0x01,
            Alu::Or => 0x09,
            Alu::Adc => 0x11,
            Alu::Sbb => 0x19,
            Alu::And => 0x21,
            Alu::Sub => 0x29,
            Alu::Xor => 0x31,
            Alu::Cmp => 0x39,
        }
    }

    /// The `/n` of the immediate forms (`81 /n` and `83 /n`).
    fn extension(self) -> u8 {
        (self.opcode() >> 3) & 7
    }
}

/// The shifts and rotates, by their `/n` extension.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Shift {
    Ror = 1,
    Rcr = 3,
    Shl = 4,
    Shr = 5,
    Sar = 7,
}

/// The conditions `setcc` and the short jumps read, by their low nibble.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Cc {
    O = 0,
    B = 2,
    Ae = 3,
    E = 4,
    Ne = 5,
    S = 8,
}

/// The REX prefix for a register-to-register or register-to-memory form, or nothing when no
/// register is one of the extra eight.
fn rex(w: &mut Writer<'_>, reg: Reg, rm: Reg) -> Emit {
    let bits = u8::from(reg >= 8) << 2 | u8::from(rm >= 8);
    if bits == 0 {
        Ok(())
    } else {
        w.emit(&[0x40 | bits])
    }
}

/// The ModRM byte and displacement of `[rdi + offset]` with `reg` in the register field. An
/// offset of 0 needs no displacement byte; every other one is one byte, so no offset reaches
/// past 127.
fn memory(w: &mut Writer<'_>, reg: Reg, offset: u8) -> Emit {
    assert!(
        offset < 128,
        "context offset {offset} does not fit one displacement byte"
    );
    if offset == 0 {
        w.emit(&[(reg & 7) << 3 | CONTEXT])
    } else {
        w.emit(&[0x40 | (reg & 7) << 3 | CONTEXT, offset])
    }
}

/// `mov reg, dword [rdi + offset]`
pub(crate) fn load(w: &mut Writer<'_>, reg: Reg, offset: u8) -> Emit {
    rex(w, reg, 0)?;
    w.emit(&[0x8B])?;
    memory(w, reg, offset)
}

/// `mov dword [rdi + offset], reg`
pub(crate) fn store(w: &mut Writer<'_>, offset: u8, reg: Reg) -> Emit {
    rex(w, reg, 0)?;
    w.emit(&[0x89])?;
    memory(w, reg, offset)
}

/// `movzx reg, byte [rdi + offset]`
pub(crate) fn load_u8(w: &mut Writer<'_>, reg: Reg, offset: u8) -> Emit {
    rex(w, reg, 0)?;
    w.emit(&[0x0F, 0xB6])?;
    memory(w, reg, offset)
}

/// `mov byte [rdi + offset], reg8`, for `reg` among `EAX` to `EDX` and `R8` and up.
pub(crate) fn store_u8(w: &mut Writer<'_>, offset: u8, reg: Reg) -> Emit {
    assert!(
        !(4..8).contains(&reg),
        "register {reg} has no low byte without a prefix"
    );
    rex(w, reg, 0)?;
    w.emit(&[0x88])?;
    memory(w, reg, offset)
}

/// `mov dword [rdi + offset], imm32`
pub(crate) fn store_imm(w: &mut Writer<'_>, offset: u8, imm: u32) -> Emit {
    w.emit(&[0xC7])?;
    memory(w, 0, offset)?;
    w.emit(&imm.to_le_bytes())
}

/// `mov dst, src`
pub(crate) fn mov_rr(w: &mut Writer<'_>, dst: Reg, src: Reg) -> Emit {
    alu_rr_opcode(w, 0x89, dst, src)
}

/// `mov dst, imm32`
pub(crate) fn mov_ri(w: &mut Writer<'_>, dst: Reg, imm: u32) -> Emit {
    if dst >= 8 {
        w.emit(&[0x41])?;
    }
    w.emit(&[0xB8 | (dst & 7)])?;
    w.emit(&imm.to_le_bytes())
}

fn alu_rr_opcode(w: &mut Writer<'_>, opcode: u8, dst: Reg, src: Reg) -> Emit {
    rex(w, src, dst)?;
    w.emit(&[opcode, 0xC0 | (src & 7) << 3 | (dst & 7)])
}

/// `op dst, src`
pub(crate) fn alu_rr(w: &mut Writer<'_>, op: Alu, dst: Reg, src: Reg) -> Emit {
    alu_rr_opcode(w, op.opcode(), dst, src)
}

/// `op dst, imm`, in the one-byte form when the immediate, read as signed, fits.
pub(crate) fn alu_ri(w: &mut Writer<'_>, op: Alu, dst: Reg, imm: u32) -> Emit {
    rex(w, 0, dst)?;
    let signed = imm as i32;
    if i8::try_from(signed).is_ok() {
        w.emit(&[0x83, 0xC0 | op.extension() << 3 | (dst & 7), imm as u8])
    } else {
        w.emit(&[0x81, 0xC0 | op.extension() << 3 | (dst & 7)])?;
        w.emit(&imm.to_le_bytes())
    }
}

/// `test a, b`
pub(crate) fn test_rr(w: &mut Writer<'_>, a: Reg, b: Reg) -> Emit {
    alu_rr_opcode(w, 0x85, a, b)
}

/// `test reg, imm32`
pub(crate) fn test_ri(w: &mut Writer<'_>, reg: Reg, imm: u32) -> Emit {
    rex(w, 0, reg)?;
    w.emit(&[0xF7, 0xC0 | (reg & 7)])?;
    w.emit(&imm.to_le_bytes())
}

/// `not reg`
pub(crate) fn not_r(w: &mut Writer<'_>, reg: Reg) -> Emit {
    rex(w, 0, reg)?;
    w.emit(&[0xF7, 0xD0 | (reg & 7)])
}

/// `shift reg, count`, with a count of 1 in the short form.
pub(crate) fn shift_ri(w: &mut Writer<'_>, shift: Shift, reg: Reg, count: u8) -> Emit {
    assert!((1..32).contains(&count), "a shift count of {count}");
    rex(w, 0, reg)?;
    let modrm = 0xC0 | (shift as u8) << 3 | (reg & 7);
    if count == 1 {
        w.emit(&[0xD1, modrm])
    } else {
        w.emit(&[0xC1, modrm, count])
    }
}

/// `shift reg, cl`; the host takes the count modulo 32.
pub(crate) fn shift_cl(w: &mut Writer<'_>, shift: Shift, reg: Reg) -> Emit {
    rex(w, 0, reg)?;
    w.emit(&[0xD3, 0xC0 | (shift as u8) << 3 | (reg & 7)])
}

/// `bt dword [rdi + offset], bit`: the carry flag takes the bit.
pub(crate) fn bt_mem(w: &mut Writer<'_>, offset: u8, bit: u8) -> Emit {
    w.emit(&[0x0F, 0xBA])?;
    memory(w, 4, offset)?;
    w.emit(&[bit])
}

/// `cmp dword [rdi + offset], imm8`
pub(crate) fn cmp_mem_imm8(w: &mut Writer<'_>, offset: u8, imm: i8) -> Emit {
    w.emit(&[0x83])?;
    memory(w, 7, offset)?;
    w.emit(&[imm as u8])
}

/// `setcc byte [rdi + offset]`
pub(crate) fn setcc_mem(w: &mut Writer<'_>, cc: Cc, offset: u8) -> Emit {
    w.emit(&[0x0F, 0x90 | cc as u8])?;
    memory(w, 0, offset)
}

/// `setcc reg8`, for `reg` among `EAX` to `EDX` and `R8` and up.
pub(crate) fn setcc_r(w: &mut Writer<'_>, cc: Cc, reg: Reg) -> Emit {
    assert!(
        !(4..8).contains(&reg),
        "register {reg} has no low byte without a prefix"
    );
    rex(w, 0, reg)?;
    w.emit(&[0x0F, 0x90 | cc as u8, 0xC0 | (reg & 7)])
}

/// `jcc label`, a short jump.
pub(crate) fn jcc(w: &mut Writer<'_>, cc: Cc, label: Label) -> Emit {
    w.emit(&[0x70 | cc as u8])?;
    w.rel8(label)
}

/// `jmp label`, a short jump.
pub(crate) fn jmp(w: &mut Writer<'_>, label: Label) -> Emit {
    w.emit(&[0xEB])?;
    w.rel8(label)
}

/// `ret`
pub(crate) fn ret(w: &mut Writer<'_>) -> Emit {
    w.emit(&[0xC3])
}

#[cfg(test)]
mod tests {
    use super::*;

    type Row = (&'static [u8], &'static str, fn(&mut Writer<'_>) -> Emit);

    /// Every helper against the bytes GNU `as` makes of the AT&T text beside it.
    #[test]
    fn every_helper_writes_the_bytes_the_assembler_writes() {
        let rows: &[Row] = &[
            (&[0x8b, 0x47, 0x14], "movl 0x14(%rdi), %eax", |w| {
                load(w, EAX, 0x14)
            }),
            (&[0x8b, 0x0f], "movl (%rdi), %ecx", |w| load(w, ECX, 0)),
            (&[0x44, 0x8b, 0x47, 0x4c], "movl 0x4c(%rdi), %r8d", |w| {
                load(w, R8, 0x4c)
            }),
            (&[0x8b, 0x57, 0x7c], "movl 0x7c(%rdi), %edx", |w| {
                load(w, EDX, 0x7c)
            }),
            (&[0x89, 0x57, 0x20], "movl %edx, 0x20(%rdi)", |w| {
                store(w, 0x20, EDX)
            }),
            (&[0x44, 0x89, 0x47, 0x3c], "movl %r8d, 0x3c(%rdi)", |w| {
                store(w, 0x3c, R8)
            }),
            (&[0x89, 0x07], "movl %eax, (%rdi)", |w| store(w, 0, EAX)),
            (
                &[0xc7, 0x47, 0x3c, 0x78, 0x56, 0x34, 0x12],
                "movl $0x12345678, 0x3c(%rdi)",
                |w| store_imm(w, 0x3c, 0x1234_5678),
            ),
            (
                &[0xc7, 0x47, 0x50, 0x01, 0x00, 0x00, 0x00],
                "movl $1, 0x50(%rdi)",
                |w| store_imm(w, 0x50, 1),
            ),
            (
                &[0xc7, 0x07, 0xff, 0xff, 0xff, 0xff],
                "movl $0xffffffff, (%rdi)",
                |w| store_imm(w, 0, 0xFFFF_FFFF),
            ),
            (
                &[0x44, 0x0f, 0xb6, 0x47, 0x48],
                "movzbl 0x48(%rdi), %r8d",
                |w| load_u8(w, R8, 0x48),
            ),
            (&[0x0f, 0xb6, 0x4f, 0x40], "movzbl 0x40(%rdi), %ecx", |w| {
                load_u8(w, ECX, 0x40)
            }),
            (&[0x89, 0xd0], "movl %edx, %eax", |w| mov_rr(w, EAX, EDX)),
            (&[0x41, 0x89, 0xc0], "movl %eax, %r8d", |w| {
                mov_rr(w, R8, EAX)
            }),
            (&[0x44, 0x89, 0xc2], "movl %r8d, %edx", |w| {
                mov_rr(w, EDX, R8)
            }),
            (&[0x45, 0x89, 0xc1], "movl %r8d, %r9d", |w| mov_rr(w, 9, R8)),
            (
                &[0xb8, 0x78, 0x56, 0x34, 0x12],
                "movl $0x12345678, %eax",
                |w| mov_ri(w, EAX, 0x1234_5678),
            ),
            (
                &[0x41, 0xb8, 0xff, 0xff, 0xff, 0xff],
                "movl $0xffffffff, %r8d",
                |w| mov_ri(w, R8, 0xFFFF_FFFF),
            ),
            (&[0x01, 0xd0], "addl %edx, %eax", |w| {
                alu_rr(w, Alu::Add, EAX, EDX)
            }),
            (&[0x44, 0x09, 0xc1], "orl %r8d, %ecx", |w| {
                alu_rr(w, Alu::Or, ECX, R8)
            }),
            (&[0x11, 0xd0], "adcl %edx, %eax", |w| {
                alu_rr(w, Alu::Adc, EAX, EDX)
            }),
            (&[0x19, 0xd0], "sbbl %edx, %eax", |w| {
                alu_rr(w, Alu::Sbb, EAX, EDX)
            }),
            (&[0x41, 0x21, 0xd0], "andl %edx, %r8d", |w| {
                alu_rr(w, Alu::And, R8, EDX)
            }),
            (&[0x44, 0x29, 0xc0], "subl %r8d, %eax", |w| {
                alu_rr(w, Alu::Sub, EAX, R8)
            }),
            (&[0x31, 0xc0], "xorl %eax, %eax", |w| {
                alu_rr(w, Alu::Xor, EAX, EAX)
            }),
            (&[0x39, 0xd0], "cmpl %edx, %eax", |w| {
                alu_rr(w, Alu::Cmp, EAX, EDX)
            }),
            (&[0x83, 0xe8, 0x01], "subl $1, %eax", |w| {
                alu_ri(w, Alu::Sub, EAX, 1)
            }),
            (&[0x83, 0xe1, 0x1f], "andl $0x1f, %ecx", |w| {
                alu_ri(w, Alu::And, ECX, 0x1F)
            }),
            (&[0x41, 0x83, 0xe0, 0x01], "andl $1, %r8d", |w| {
                alu_ri(w, Alu::And, R8, 1)
            }),
            (&[0x83, 0xf9, 0x20], "cmpl $32, %ecx", |w| {
                alu_ri(w, Alu::Cmp, ECX, 32)
            }),
            (
                &[0x81, 0xe2, 0xff, 0xff, 0x00, 0x00],
                "andl $0xffff, %edx",
                |w| alu_ri(w, Alu::And, EDX, 0xFFFF),
            ),
            (
                &[0x81, 0xca, 0x00, 0x00, 0xff, 0xff],
                "orl $0xffff0000, %edx",
                |w| alu_ri(w, Alu::Or, EDX, 0xFFFF_0000),
            ),
            (&[0x83, 0xe0, 0xff], "andl $-1, %eax", |w| {
                alu_ri(w, Alu::And, EAX, 0xFFFF_FFFF)
            }),
            (&[0x85, 0xc0], "testl %eax, %eax", |w| test_rr(w, EAX, EAX)),
            (&[0x41, 0x85, 0xd0], "testl %edx, %r8d", |w| {
                test_rr(w, R8, EDX)
            }),
            (
                &[0xf7, 0xc1, 0x1f, 0x00, 0x00, 0x00],
                "testl $0x1f, %ecx",
                |w| test_ri(w, ECX, 0x1F),
            ),
            (&[0xf7, 0xd2], "notl %edx", |w| not_r(w, EDX)),
            (&[0xc1, 0xe2, 0x05], "shll $5, %edx", |w| {
                shift_ri(w, Shift::Shl, EDX, 5)
            }),
            (&[0x41, 0xc1, 0xe8, 0x1f], "shrl $31, %r8d", |w| {
                shift_ri(w, Shift::Shr, R8, 31)
            }),
            (&[0xc1, 0xfa, 0x1f], "sarl $31, %edx", |w| {
                shift_ri(w, Shift::Sar, EDX, 31)
            }),
            (&[0xc1, 0xca, 0x03], "rorl $3, %edx", |w| {
                shift_ri(w, Shift::Ror, EDX, 3)
            }),
            (&[0xd1, 0xda], "rcrl $1, %edx", |w| {
                shift_ri(w, Shift::Rcr, EDX, 1)
            }),
            (&[0xd3, 0xe2], "shll %cl, %edx", |w| {
                shift_cl(w, Shift::Shl, EDX)
            }),
            (&[0xd3, 0xea], "shrl %cl, %edx", |w| {
                shift_cl(w, Shift::Shr, EDX)
            }),
            (&[0xd3, 0xfa], "sarl %cl, %edx", |w| {
                shift_cl(w, Shift::Sar, EDX)
            }),
            (&[0x41, 0xd3, 0xc8], "rorl %cl, %r8d", |w| {
                shift_cl(w, Shift::Ror, R8)
            }),
            (&[0x0f, 0xba, 0x67, 0x48, 0x00], "btl $0, 0x48(%rdi)", |w| {
                bt_mem(w, 0x48, 0)
            }),
            (&[0x83, 0x7f, 0x48, 0x01], "cmpl $1, 0x48(%rdi)", |w| {
                cmp_mem_imm8(w, 0x48, 1)
            }),
            (&[0x0f, 0x90, 0x47, 0x4c], "seto 0x4c(%rdi)", |w| {
                setcc_mem(w, Cc::O, 0x4c)
            }),
            (&[0x0f, 0x92, 0x47, 0x48], "setc 0x48(%rdi)", |w| {
                setcc_mem(w, Cc::B, 0x48)
            }),
            (&[0x0f, 0x93, 0x47, 0x48], "setnc 0x48(%rdi)", |w| {
                setcc_mem(w, Cc::Ae, 0x48)
            }),
            (&[0x0f, 0x94, 0x47, 0x44], "setz 0x44(%rdi)", |w| {
                setcc_mem(w, Cc::E, 0x44)
            }),
            (&[0x0f, 0x98, 0x47, 0x40], "sets 0x40(%rdi)", |w| {
                setcc_mem(w, Cc::S, 0x40)
            }),
            (&[0x41, 0x0f, 0x92, 0xc0], "setc %r8b", |w| {
                setcc_r(w, Cc::B, R8)
            }),
            (&[0x0f, 0x92, 0xc0], "setc %al", |w| setcc_r(w, Cc::B, EAX)),
            (&[0x0f, 0x93, 0xc1], "setnc %cl", |w| {
                setcc_r(w, Cc::Ae, ECX)
            }),
            (&[0x44, 0x88, 0x47, 0x48], "movb %r8b, 0x48(%rdi)", |w| {
                store_u8(w, 0x48, R8)
            }),
            (&[0x88, 0x47, 0x40], "movb %al, 0x40(%rdi)", |w| {
                store_u8(w, 0x40, EAX)
            }),
            (&[0x88, 0x17], "movb %dl, (%rdi)", |w| store_u8(w, 0, EDX)),
            (&[0xc3], "ret", |w| ret(w)),
        ];
        for (want, text, emit) in rows {
            let mut buf = [0u8; 16];
            let mut w = Writer::new(&mut buf);
            emit(&mut w).unwrap();
            assert_eq!(w.finish().unwrap(), *want, "{text}");
        }
    }

    #[test]
    fn a_short_jump_closes_to_the_displacement_from_its_end() {
        // jne over a one-byte nop: 75 01 90; jmp over two bytes: eb 02 90 90.
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let skip = w.new_label();
        jcc(&mut w, Cc::Ne, skip).unwrap();
        w.emit(&[0x90]).unwrap();
        w.bind(skip).unwrap();
        let end = w.new_label();
        jmp(&mut w, end).unwrap();
        w.emit(&[0x90, 0x90]).unwrap();
        w.bind(end).unwrap();
        assert_eq!(
            w.finish().unwrap(),
            &[0x75, 0x01, 0x90, 0xEB, 0x02, 0x90, 0x90]
        );
    }

    #[test]
    #[should_panic(expected = "does not fit one displacement byte")]
    fn a_context_offset_past_the_one_byte_displacement_is_refused() {
        let mut buf = [0u8; 16];
        let mut w = Writer::new(&mut buf);
        let _ = load(&mut w, EAX, 128);
    }
}
