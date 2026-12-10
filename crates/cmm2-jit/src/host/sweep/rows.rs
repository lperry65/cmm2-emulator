//! The encodings the sweep runs, one instruction each: every data-processing form of the
//! covered list, 16-bit and 32-bit, with the register positions that can differ and the
//! immediates whose rotation does and does not set the carry. Each encoding was made by
//! assembling the source text with GNU `as` for Thumb-2 and reading it back with `objdump`,
//! and each label is the disassembler's rendering of its encoding, in its own mnemonic (a left
//! shift by an immediate reads as `mov.w` with a shifted register, a negation as `negs`).
//! A 16-bit encoding is one halfword; a 32-bit one is written first halfword, second halfword.

pub(super) const ROWS: [u32; 251] = [
    0x2001,      // movs r0, #1
    0x27FF,      // movs r7, #0xff
    0x2300,      // movs r3, #0
    0x4640,      // mov r0, r8
    0x4688,      // mov r8, r1
    0x46E1,      // mov r9, r12
    0x46AE,      // mov lr, r5
    0x4672,      // mov r2, lr
    0x002A,      // movs r2, r5
    0xEA4F_0102, // mov.w r1, r2
    0xEA5F_0102, // movs.w r1, r2
    0xEA4F_0E03, // mov.w lr, r3
    0xEA4F_0C0E, // mov.w r12, lr
    0xF04F_14FF, // mov.w r4, #0xff00ff
    0xF05F_14FF, // movs.w r4, #0xff00ff
    0xF05F_25AB, // movs.w r5, #0xab00ab00
    0xF05F_36AB, // movs.w r6, #0xabababab
    0xF45F_77FF, // movs.w r7, #0x1fe
    0xF05F_4800, // movs.w r8, #0x80000000
    0xF05F_497F, // movs.w r9, #0xff000000
    0xF05F_4AFF, // movs.w r10, #0x7f800000
    0xF44F_3B7F, // mov.w r11, #0x3fc00
    0xF05F_0C00, // movs.w r12, #0
    0xF04F_407F, // mov.w r0, #0xff000000
    0xF241_2134, // movw r1, #0x1234
    0xF64F_72FF, // movw r2, #0xffff
    0xF240_0300, // movw r3, #0
    0xF248_0E00, // movw lr, #0x8000
    0xF6CA_31CD, // movt r1, #0xabcd
    0xF2C8_0C00, // movt r12, #0x8000
    0xF2C0_0E01, // movt lr, #1
    0xF2C0_0400, // movt r4, #0
    0x43C8,      // mvns r0, r1
    0x43DB,      // mvns r3, r3
    0xEA6F_0203, // mvn.w r2, r3
    0xEA7F_0405, // mvns.w r4, r5
    0xEA6F_06C7, // mvn.w r6, r7, lsl #3
    0xEA7F_1657, // mvns.w r6, r7, lsr #5
    0xEA7F_0829, // mvns.w r8, r9, asr #32
    0xEA7F_11F2, // mvns.w r1, r2, ror #7
    0xEA6F_0031, // mvn.w r0, r1, rrx
    0xEA7F_0031, // mvns.w r0, r1, rrx
    0xEA6F_7ACE, // mvn.w r10, lr, lsl #31
    0xF06F_10FF, // mvn.w r0, #0xff00ff
    0xF07F_4000, // mvns.w r0, #0x80000000
    0xF07F_01FF, // mvns.w r1, #0xff
    0xF07F_42FF, // mvns.w r2, #0x7f800000
    0xF06F_437F, // mvn.w r3, #0xff000000
    0x1C08,      // adds r0, r1, #0
    0x1DC8,      // adds r0, r1, #7
    0x3201,      // adds r2, #1
    0x32FF,      // adds r2, #0xff
    0x3305,      // adds r3, #5
    0xF101_10FF, // add.w r0, r1, #0xff00ff
    0xF111_4000, // adds.w r0, r1, #0x80000000
    0xF113_02FF, // adds.w r2, r3, #0xff
    0xF504_74FF, // add.w r4, r4, #0x1fe
    0xF11C_2EAB, // adds.w lr, r12, #0xab00ab00
    0xF601_70FF, // addw r0, r1, #0xfff
    0xF202_0300, // addw r3, r2, #0
    0x1888,      // adds r0, r1, r2
    0x191B,      // adds r3, r3, r4
    0x196D,      // adds r5, r5, r5
    0x4440,      // add r0, r8
    0x4480,      // add r8, r0
    0x44D1,      // add r9, r10
    0xEB01_0002, // add.w r0, r1, r2
    0xEB11_0002, // adds.w r0, r1, r2
    0xEB00_0000, // add.w r0, r0, r0
    0xEB15_0506, // adds.w r5, r5, r6
    0xEB1E_080C, // adds.w r8, lr, r12
    0xEB01_00C2, // add.w r0, r1, r2, lsl #3
    0xEB11_1052, // adds.w r0, r1, r2, lsr #5
    0xEB11_0022, // adds.w r0, r1, r2, asr #32
    0xEB01_0012, // add.w r0, r1, r2, lsr #32
    0xEB01_1072, // add.w r0, r1, r2, ror #5
    0xEB11_0032, // adds.w r0, r1, r2, rrx
    0xEB1E_78CC, // adds.w r8, lr, r12, lsl #31
    0xEB01_0141, // add.w r1, r1, r1, lsl #1
    0x1E08,      // subs r0, r1, #0
    0x1FC8,      // subs r0, r1, #7
    0x3A01,      // subs r2, #1
    0x3AFF,      // subs r2, #0xff
    0x3B05,      // subs r3, #5
    0xF1A1_10FF, // sub.w r0, r1, #0xff00ff
    0xF1B1_4000, // subs.w r0, r1, #0x80000000
    0xF1B3_02FF, // subs.w r2, r3, #0xff
    0xF5A4_74FF, // sub.w r4, r4, #0x1fe
    0xF6A1_70FF, // subw r0, r1, #0xfff
    0xF2A2_0300, // subw r3, r2, #0
    0x1A88,      // subs r0, r1, r2
    0x1B1B,      // subs r3, r3, r4
    0x1B6D,      // subs r5, r5, r5
    0xEBA1_0002, // sub.w r0, r1, r2
    0xEBB1_0002, // subs.w r0, r1, r2
    0xEBA0_0000, // sub.w r0, r0, r0
    0xEBBE_080C, // subs.w r8, lr, r12
    0xEBA1_00C2, // sub.w r0, r1, r2, lsl #3
    0xEBB1_1052, // subs.w r0, r1, r2, lsr #5
    0xEBB1_0022, // subs.w r0, r1, r2, asr #32
    0xEBA1_1072, // sub.w r0, r1, r2, ror #5
    0xEBB1_0032, // subs.w r0, r1, r2, rrx
    0xEBBE_78CC, // subs.w r8, lr, r12, lsl #31
    0x4248,      // negs r0, r1
    0x4252,      // negs r2, r2
    0xF5C1_7080, // rsb r0, r1, #0x100
    0xF1D1_0000, // rsbs.w r0, r1, #0
    0xF1D3_4200, // rsbs r2, r3, #0x80000000
    0xEBC3_0204, // rsb r2, r3, r4
    0xEBD3_0204, // rsbs r2, r3, r4
    0xEBD3_0284, // rsbs r2, r3, r4, lsl #2
    0xEBC2_0133, // rsb r1, r2, r3, rrx
    0xEBD5_0526, // rsbs r5, r5, r6, asr #32
    0xEBCE_287C, // rsb r8, lr, r12, ror #9
    0xEBD0_0000, // rsbs r0, r0, r0
    0x4148,      // adcs r0, r1
    0x415B,      // adcs r3, r3
    0xEB41_0002, // adc.w r0, r1, r2
    0xEB51_00C2, // adcs.w r0, r1, r2, lsl #3
    0xEB44_0335, // adc.w r3, r4, r5, rrx
    0xF141_10FF, // adc.w r0, r1, #0xff00ff
    0xF151_4000, // adcs.w r0, r1, #0x80000000
    0xF15E_0800, // adcs.w r8, lr, #0
    0x4188,      // sbcs r0, r1
    0x419B,      // sbcs r3, r3
    0xEB61_0002, // sbc.w r0, r1, r2
    0xEB71_00C2, // sbcs.w r0, r1, r2, lsl #3
    0xEB64_0335, // sbc.w r3, r4, r5, rrx
    0xF161_10FF, // sbc.w r0, r1, #0xff00ff
    0xF171_4000, // sbcs.w r0, r1, #0x80000000
    0xF17E_0800, // sbcs.w r8, lr, #0
    0x4008,      // ands r0, r1
    0x4308,      // orrs r0, r1
    0x4048,      // eors r0, r1
    0x4388,      // bics r0, r1
    0x4024,      // ands r4, r4
    0xEA01_0002, // and.w r0, r1, r2
    0xEA11_0002, // ands.w r0, r1, r2
    0xEA11_00C2, // ands.w r0, r1, r2, lsl #3
    0xEA11_0012, // ands.w r0, r1, r2, lsr #32
    0xEA01_0022, // and.w r0, r1, r2, asr #32
    0xEA44_0305, // orr.w r3, r4, r5
    0xEA54_13F5, // orrs.w r3, r4, r5, ror #7
    0xEA44_0335, // orr.w r3, r4, r5, rrx
    0xEA5E_78CC, // orrs.w r8, lr, r12, lsl #31
    0xEA87_0608, // eor.w r6, r7, r8
    0xEA97_0658, // eors.w r6, r7, r8, lsr #1
    0xEA87_0638, // eor.w r6, r7, r8, rrx
    0xEA2A_090B, // bic.w r9, r10, r11
    0xEA3A_192B, // bics.w r9, r10, r11, asr #4
    0xEA2A_093B, // bic.w r9, r10, r11, rrx
    0xEA61_0002, // orn r0, r1, r2
    0xEA71_0002, // orns r0, r1, r2
    0xEA71_1002, // orns r0, r1, r2, lsl #4
    0xEA61_0032, // orn r0, r1, r2, rrx
    0xF001_10FF, // and.w r0, r1, #0xff00ff
    0xF011_4000, // ands.w r0, r1, #0x80000000
    0xF011_00FF, // ands.w r0, r1, #0xff
    0xF043_22AB, // orr.w r2, r3, #0xab00ab00
    0xF053_42FF, // orrs.w r2, r3, #0x7f800000
    0xF053_427F, // orrs.w r2, r3, #0xff000000
    0xF085_34AB, // eor.w r4, r5, #0xabababab
    0xF495_74FF, // eors.w r4, r5, #0x1fe
    0xF027_06FF, // bic.w r6, r7, #0xff
    0xF037_4600, // bics.w r6, r7, #0x80000000
    0xF069_18FF, // orn r8, r9, #0xff00ff
    0xF079_4800, // orns r8, r9, #0x80000000
    0xF079_08FF, // orns r8, r9, #0xff
    0xF079_48FF, // orns r8, r9, #0x7f800000
    0x4208,      // tst r0, r1
    0xEA10_0F01, // tst.w r0, r1
    0xEA10_1F01, // tst.w r0, r1, lsl #4
    0xEA18_0F1E, // tst.w r8, lr, lsr #32
    0xEA10_0F31, // tst.w r0, r1, rrx
    0xF010_4F00, // tst.w r0, #0x80000000
    0xF010_0FFF, // tst.w r0, #0xff
    0xF010_4FFF, // tst.w r0, #0x7f800000
    0xF010_1FFF, // tst.w r0, #0xff00ff
    0xEA90_0F01, // teq r0, r1
    0xEA90_1F01, // teq r0, r1, lsl #4
    0xEA90_1FF1, // teq r0, r1, ror #7
    0xEA90_0F31, // teq r0, r1, rrx
    0xF090_4F00, // teq r0, #0x80000000
    0xF090_0FFF, // teq r0, #0xff
    0xF090_4FFF, // teq r0, #0x7f800000
    0x2800,      // cmp r0, #0
    0x28C8,      // cmp r0, #0xc8
    0x2FFF,      // cmp r7, #0xff
    0x4288,      // cmp r0, r1
    0x4588,      // cmp r8, r1
    0x4548,      // cmp r0, r9
    0xEBB0_0F01, // cmp.w r0, r1
    0xEBB0_0F81, // cmp.w r0, r1, lsl #2
    0xEBB0_0F11, // cmp.w r0, r1, lsr #32
    0xEBB0_0F21, // cmp.w r0, r1, asr #32
    0xEBB0_0F31, // cmp.w r0, r1, rrx
    0xF1B0_1FFF, // cmp.w r0, #0xff00ff
    0xF1B8_4F00, // cmp.w r8, #0x80000000
    0xF5B8_7FFF, // cmp.w r8, #0x1fe
    0x42C8,      // cmn r0, r1
    0xEB10_0F01, // cmn.w r0, r1
    0xEB10_0F81, // cmn.w r0, r1, lsl #2
    0xEB10_0F31, // cmn.w r0, r1, rrx
    0xEB10_0F71, // cmn.w r0, r1, ror #1
    0xF110_4F00, // cmn.w r0, #0x80000000
    0xF110_0F01, // cmn.w r0, #1
    0xF118_1FFF, // cmn.w r8, #0xff00ff
    0xEB1E_0F0C, // cmn.w lr, r12
    0x0008,      // movs r0, r1
    0x0048,      // lsls r0, r1, #1
    0x07DA,      // lsls r2, r3, #31
    0x0164,      // lsls r4, r4, #5
    0x0848,      // lsrs r0, r1, #1
    0x0FC8,      // lsrs r0, r1, #31
    0x0808,      // lsrs r0, r1, #32
    0x1048,      // asrs r0, r1, #1
    0x17C8,      // asrs r0, r1, #31
    0x1008,      // asrs r0, r1, #32
    0xEA4F_00C1, // mov.w r0, r1, lsl #3
    // The assembler rejects this text; it takes the encoding only as `lsls.w r0, r1, #3`.
    0xEA5F_00C1, // movs.w r0, r1, lsl #3
    0xEA5F_78CE, // movs.w r8, lr, lsl #31
    0xEA4F_0112, // mov.w r1, r2, lsr #32
    // The assembler rejects this text; it takes the encoding only as `lsrs.w r1, r2, #1`.
    0xEA5F_0152, // movs.w r1, r2, lsr #1
    0xEA4F_0324, // mov.w r3, r4, asr #32
    // The assembler rejects this text; it takes the encoding only as `asrs.w r3, r4, #31`.
    0xEA5F_73E4, // movs.w r3, r4, asr #31
    0xEA4F_0071, // mov.w r0, r1, ror #1
    0xEA5F_70F1, // movs.w r0, r1, ror #31
    0xEA4F_4839, // mov.w r8, r9, ror #16
    0xEA5F_10F1, // movs.w r0, r1, ror #7
    0x4088,      // lsls r0, r1
    0x40C8,      // lsrs r0, r1
    0x4108,      // asrs r0, r1
    0x41C8,      // rors r0, r1
    0x409B,      // lsls r3, r3
    0xFA01_F002, // lsl.w r0, r1, r2
    0xFA11_F002, // lsls.w r0, r1, r2
    0xFA21_F002, // lsr.w r0, r1, r2
    0xFA31_F002, // lsrs.w r0, r1, r2
    0xFA41_F002, // asr.w r0, r1, r2
    0xFA51_F002, // asrs.w r0, r1, r2
    0xFA61_F002, // ror.w r0, r1, r2
    0xFA71_F002, // rors.w r0, r1, r2
    0xFA1E_F80C, // lsls.w r8, lr, r12
    0xFA3E_F80C, // lsrs.w r8, lr, r12
    0xFA5E_F80C, // asrs.w r8, lr, r12
    0xFA7E_F80C, // rors.w r8, lr, r12
    0xFA12_F202, // lsls.w r2, r2, r2
    0xFA76_F505, // rors.w r5, r6, r5
    0xFA35_F605, // lsrs.w r6, r5, r5
    0xBF00,      // nop
    0xF3AF_8000, // nop.w
];
