//! The branch encodings the sweep runs, one instruction each: every covered branch form,
//! 16-bit and 32-bit, with the offsets at both ends of each form's range, a conditional branch
//! for every condition in both directions, and the register forms on the registers a target can
//! sit in. Each encoding was made by assembling the source text with GNU `as` for Thumb-2 and
//! reading it back with `objdump`, and each label is the assembler text of its encoding: `.+N`
//! is the target N bytes after the branch's own address. A 16-bit encoding is one halfword; a
//! 32-bit one is written first halfword, second halfword.

pub(super) const BRANCH_ROWS: [u32; 121] = [
    0xE000,      // b.n .+4
    0xE7FF,      // b.n .+2
    0xE002,      // b.n .+8
    0xE7FC,      // b.n .-4
    0xE3FF,      // b.n .+2050
    0xE400,      // b.n .-2044
    0xE7FE,      // b.n .+0
    0xD003,      // beq.n .+10
    0xD0FC,      // beq.n .-4
    0xD104,      // bne.n .+12
    0xD1FB,      // bne.n .-6
    0xD205,      // bcs.n .+14
    0xD2FA,      // bcs.n .-8
    0xD306,      // bcc.n .+16
    0xD3F9,      // bcc.n .-10
    0xD407,      // bmi.n .+18
    0xD4F8,      // bmi.n .-12
    0xD508,      // bpl.n .+20
    0xD5F7,      // bpl.n .-14
    0xD609,      // bvs.n .+22
    0xD6F6,      // bvs.n .-16
    0xD70A,      // bvc.n .+24
    0xD7F5,      // bvc.n .-18
    0xD80B,      // bhi.n .+26
    0xD8F4,      // bhi.n .-20
    0xD90C,      // bls.n .+28
    0xD9F3,      // bls.n .-22
    0xDA0D,      // bge.n .+30
    0xDAF2,      // bge.n .-24
    0xDB0E,      // blt.n .+32
    0xDBF1,      // blt.n .-26
    0xDC0F,      // bgt.n .+34
    0xDCF0,      // bgt.n .-28
    0xDD10,      // ble.n .+36
    0xDDEF,      // ble.n .-30
    0xD07F,      // beq.n .+258
    0xD180,      // bne.n .-252
    0xD800,      // bhi.n .+4
    0xF000_B802, // b.w .+8
    0xF7FF_BFFA, // b.w .-8
    0xF000_BFFE, // b.w .+0x1000
    0xF7FE_BFFE, // b.w .-0x1000
    0xF0FF_BFFE, // b.w .+0x100000
    0xF6FF_BFFE, // b.w .-0x100000
    0xF3FF_97FF, // b.w .+0x1000002
    0xF400_9000, // b.w .-0xFFFFFC
    0xF001_BFFD, // b.w .+0x1ffe
    0xF7FD_BFFF, // b.w .-0x1ffe
    0xF000_807E, // beq.w .+0x100
    0xF43F_AF7E, // beq.w .-0x100
    0xF040_807F, // bne.w .+0x102
    0xF47F_AF7D, // bne.w .-0x102
    0xF080_8080, // bcs.w .+0x104
    0xF4BF_AF7C, // bcs.w .-0x104
    0xF0C0_8081, // bcc.w .+0x106
    0xF4FF_AF7B, // bcc.w .-0x106
    0xF100_8082, // bmi.w .+0x108
    0xF53F_AF7A, // bmi.w .-0x108
    0xF140_8083, // bpl.w .+0x10a
    0xF57F_AF79, // bpl.w .-0x10a
    0xF180_8084, // bvs.w .+0x10c
    0xF5BF_AF78, // bvs.w .-0x10c
    0xF1C0_8085, // bvc.w .+0x10e
    0xF5FF_AF77, // bvc.w .-0x10e
    0xF200_8086, // bhi.w .+0x110
    0xF63F_AF76, // bhi.w .-0x110
    0xF240_8087, // bls.w .+0x112
    0xF67F_AF75, // bls.w .-0x112
    0xF280_8088, // bge.w .+0x114
    0xF6BF_AF74, // bge.w .-0x114
    0xF2C0_8089, // blt.w .+0x116
    0xF6FF_AF73, // blt.w .-0x116
    0xF300_808A, // bgt.w .+0x118
    0xF73F_AF72, // bgt.w .-0x118
    0xF340_808B, // ble.w .+0x11a
    0xF77F_AF71, // ble.w .-0x11a
    0xF03F_AFFF, // beq.w .+0x100002
    0xF400_8000, // beq.w .-0xFFFFC
    0xF000_87FE, // beq.w .+0x1000
    0xF43E_AFFE, // beq.w .-0x1000
    0xF03F_AFFD, // beq.w .+0xFFFFE
    0xF400_8002, // beq.w .-0xFFFF8
    0xF23F_AFFF, // bhi.w .+0x100002
    0xF680_8000, // bge.w .-0xFFFFC
    0xF000_F800, // bl .+4
    0xF000_F802, // bl .+8
    0xF7FF_FFFA, // bl .-8
    0xF000_FFFE, // bl .+0x1000
    0xF7FE_FFFE, // bl .-0x1000
    0xF0FF_FFFE, // bl .+0x100000
    0xF6FF_FFFE, // bl .-0x100000
    0xF3FF_D7FF, // bl .+0x1000002
    0xF400_D000, // bl .-0xFFFFFC
    0x4700,      // bx r0
    0x4708,      // bx r1
    0x4728,      // bx r5
    0x4740,      // bx r8
    0x4760,      // bx r12
    0x4770,      // bx lr
    0x4780,      // blx r0
    0x4798,      // blx r3
    0x47B8,      // blx r7
    0x47D8,      // blx r11
    0x47E0,      // blx r12
    0x47F0,      // blx lr
    0xB100,      // cbz r0, .+4
    0xB900,      // cbnz r0, .+4
    0xB111,      // cbz r1, .+8
    0xB911,      // cbnz r1, .+8
    0xB142,      // cbz r2, .+20
    0xB942,      // cbnz r2, .+20
    0xB1FB,      // cbz r3, .+66
    0xB9FB,      // cbnz r3, .+66
    0xB385,      // cbz r5, .+100
    0xBB85,      // cbnz r5, .+100
    0xB3F6,      // cbz r6, .+128
    0xBBF6,      // cbnz r6, .+128
    0xB3FF,      // cbz r7, .+130
    0xBBFF,      // cbnz r7, .+130
    0xB10C,      // cbz r4, .+6
    0xB90C,      // cbnz r4, .+6
];
