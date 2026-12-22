//! Hand-assembled Thumb programs for the strategy's lockstep tests, each as halfwords with the
//! disassembly beside them. They were assembled with GNU as for ARMv7-M and linked at the address
//! they run at, so a load of a label holds the real address.

/// ALU runs, a store to AXI SRAM that hands the block back, and a branch loop of 20 turns.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const MIXED: [u16; 17] = [
    0xf240, // 0x08000100 movw r5, #0
    0x0500, // 0x08000102 (second half)
    0xf2c2, // 0x08000104 movt r5, #9216
    0x4500, // 0x08000106 (second half)
    0x2400, // 0x08000108 movs r4, #0
    0x2001, // 0x0800010a movs r0, #1
    0x3003, // 0x0800010c adds r0, #3
    0x0081, // 0x0800010e lsls r1, r0, #2
    0x4041, // 0x08000110 eors r1, r0
    0x6029, // 0x08000112 str r1, [r5, #0]
    0x1dca, // 0x08000114 adds r2, r1, #7
    0x3a01, // 0x08000116 subs r2, #1
    0x4302, // 0x08000118 orrs r2, r0
    0x3401, // 0x0800011a adds r4, #1
    0x2c14, // 0x0800011c cmp r4, #20
    0xd1f4, // 0x0800011e bne.n 800010a <loop>
    0xe7fe, // 0x08000120 b.n 8000120 <done>
];
/// A loop whose conditional branches are taken and not taken: beq once, bne nine times of ten.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const CONDLOOP: [u16; 9] = [
    0x2000, // 0x08000100 movs r0, #0
    0x2100, // 0x08000102 movs r1, #0
    0x3001, // 0x08000104 adds r0, #1
    0x2805, // 0x08000106 cmp r0, #5
    0xd000, // 0x08000108 beq.n 800010c <skip>
    0x3101, // 0x0800010a adds r1, #1
    0x280a, // 0x0800010c cmp r0, #10
    0xd1f9, // 0x0800010e bne.n 8000104 <loop>
    0xe7fe, // 0x08000110 b.n 8000110 <done>
];
/// An IT block between ALU runs.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const IT_BLOCK: [u16; 10] = [
    0x2203, // 0x08000100 movs r2, #3
    0x2400, // 0x08000102 movs r4, #0
    0x2500, // 0x08000104 movs r5, #0
    0x4292, // 0x08000106 cmp r2, r2
    0xbf0c, // 0x08000108 ite eq
    0x2401, // 0x0800010a moveq r4, #1
    0x2502, // 0x0800010c movne r5, #2
    0x3405, // 0x0800010e adds r4, #5
    0x3506, // 0x08000110 adds r5, #6
    0xe7fe, // 0x08000112 b.n 8000112 <done>
];
/// Pends IRQ 5 through STIR six times; the handler counts in r8 and returns with pop and bx lr.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const HANDLER: [u16; 28] = [
    0x4807, // 0x08000100 ldr r0, [pc, #28]
    0x2120, // 0x08000102 movs r1, #32
    0x6001, // 0x08000104 str r1, [r0, #0]
    0xb662, // 0x08000106 cpsie i
    0x4a06, // 0x08000108 ldr r2, [pc, #24]
    0x2305, // 0x0800010a movs r3, #5
    0x2400, // 0x0800010c movs r4, #0
    0x3401, // 0x0800010e adds r4, #1
    0x6013, // 0x08000110 str r3, [r2, #0]
    0x1ca5, // 0x08000112 adds r5, r4, #2
    0x2609, // 0x08000114 movs r6, #9
    0x1976, // 0x08000116 adds r6, r6, r5
    0x2c06, // 0x08000118 cmp r4, #6
    0xd1f8, // 0x0800011a bne.n 800010e <loop>
    0xe7fe, // 0x0800011c b.n 800011c <done>
    0x0000, // 0x0800011e .short 0x0000
    0xe100, // 0x08000120 .word 0xe000e100
    0xe000, // 0x08000122 (second half)
    0xef00, // 0x08000124 .word 0xe000ef00
    0xe000, // 0x08000126 (second half)
    0xb500, // 0x08000128 push {lr}
    0xf108, // 0x0800012a add.w r8, r8, #1
    0x0801, // 0x0800012c (second half)
    0x2103, // 0x0800012e movs r1, #3
    0x3101, // 0x08000130 adds r1, #1
    0xf85d, // 0x08000132 ldr.w lr, [sp], #4
    0xeb04, // 0x08000134 (second half)
    0x4770, // 0x08000136 bx lr
];
/// Address of `handler``.
pub const HANDLER_HANDLER: u32 = 0x08000128;
/// SysTick at reload 30 with ENABLE and TICKINT, a 40-turn ALU loop; the handler counts in r8.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const SYSTICK_INT: [u16; 28] = [
    0x480a, // 0x08000100 ldr r0, [pc, #40]
    0x211e, // 0x08000102 movs r1, #30
    0x6041, // 0x08000104 str r1, [r0, #4]
    0x2100, // 0x08000106 movs r1, #0
    0x6081, // 0x08000108 str r1, [r0, #8]
    0x2103, // 0x0800010a movs r1, #3
    0x6001, // 0x0800010c str r1, [r0, #0]
    0x2400, // 0x0800010e movs r4, #0
    0x1c62, // 0x08000110 adds r2, r4, #1
    0x0093, // 0x08000112 lsls r3, r2, #2
    0x4053, // 0x08000114 eors r3, r2
    0x1ddd, // 0x08000116 adds r5, r3, #7
    0x3d01, // 0x08000118 subs r5, #1
    0x4315, // 0x0800011a orrs r5, r2
    0x18ee, // 0x0800011c adds r6, r5, r3
    0x0876, // 0x0800011e lsrs r6, r6, #1
    0x1cf7, // 0x08000120 adds r7, r6, #3
    0x3401, // 0x08000122 adds r4, #1
    0x2c28, // 0x08000124 cmp r4, #40
    0xd1f3, // 0x08000126 bne.n 8000110 <loop>
    0xe7fe, // 0x08000128 b.n 8000128 <done>
    0x0000, // 0x0800012a .short 0x0000
    0xe010, // 0x0800012c .word 0xe000e010
    0xe000, // 0x0800012e (second half)
    0xf108, // 0x08000130 add.w r8, r8, #1
    0x0801, // 0x08000132 (second half)
    0x4770, // 0x08000134 bx lr
    0xbf00, // 0x08000136 nop
];
/// Address of `handler``.
pub const SYSTICK_INT_HANDLER: u32 = 0x08000130;
/// The same with ENABLE only, so the expiry sets COUNTFLAG and nothing is pended.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const SYSTICK_FLAG: [u16; 28] = [
    0x480a, // 0x08000100 ldr r0, [pc, #40]
    0x211e, // 0x08000102 movs r1, #30
    0x6041, // 0x08000104 str r1, [r0, #4]
    0x2100, // 0x08000106 movs r1, #0
    0x6081, // 0x08000108 str r1, [r0, #8]
    0x2101, // 0x0800010a movs r1, #1
    0x6001, // 0x0800010c str r1, [r0, #0]
    0x2400, // 0x0800010e movs r4, #0
    0x1c62, // 0x08000110 adds r2, r4, #1
    0x0093, // 0x08000112 lsls r3, r2, #2
    0x4053, // 0x08000114 eors r3, r2
    0x1ddd, // 0x08000116 adds r5, r3, #7
    0x3d01, // 0x08000118 subs r5, #1
    0x4315, // 0x0800011a orrs r5, r2
    0x18ee, // 0x0800011c adds r6, r5, r3
    0x0876, // 0x0800011e lsrs r6, r6, #1
    0x1cf7, // 0x08000120 adds r7, r6, #3
    0x3401, // 0x08000122 adds r4, #1
    0x2c28, // 0x08000124 cmp r4, #40
    0xd1f3, // 0x08000126 bne.n 8000110 <loop>
    0xe7fe, // 0x08000128 b.n 8000128 <done>
    0x0000, // 0x0800012a .short 0x0000
    0xe010, // 0x0800012c .word 0xe000e010
    0xe000, // 0x0800012e (second half)
    0xf108, // 0x08000130 add.w r8, r8, #1
    0x0801, // 0x08000132 (second half)
    0x4770, // 0x08000134 bx lr
    0xbf00, // 0x08000136 nop
];
/// Address of `handler``.
pub const SYSTICK_FLAG_HANDLER: u32 = 0x08000130;
/// SysTick at reload 30 with TICKINT; `wfi` sleeps until it expires, five times; the handler
/// counts in r8.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const WFI_SYSTICK: [u16; 22] = [
    0x4807, // 0x08000100 ldr r0, [pc, #28]
    0x211e, // 0x08000102 movs r1, #30
    0x6041, // 0x08000104 str r1, [r0, #4]
    0x2100, // 0x08000106 movs r1, #0
    0x6081, // 0x08000108 str r1, [r0, #8]
    0x2103, // 0x0800010a movs r1, #3
    0x6001, // 0x0800010c str r1, [r0, #0]
    0x2400, // 0x0800010e movs r4, #0
    0xbf30, // 0x08000110 wfi
    0x3401, // 0x08000112 adds r4, #1
    0x1ca5, // 0x08000114 adds r5, r4, #2
    0x006e, // 0x08000116 lsls r6, r5, #1
    0x2c05, // 0x08000118 cmp r4, #5
    0xd1f9, // 0x0800011a bne.n 8000110 <loop>
    0xe7fe, // 0x0800011c b.n 800011c <done>
    0x0000, // 0x0800011e .short 0x0000
    0xe010, // 0x08000120 .word 0xe000e010
    0xe000, // 0x08000122 (second half)
    0xf108, // 0x08000124 add.w r8, r8, #1
    0x0801, // 0x08000126 (second half)
    0x4770, // 0x08000128 bx lr
    0xbf00, // 0x0800012a nop
];
/// Address of `handler``.
pub const WFI_SYSTICK_HANDLER: u32 = 0x08000124;
/// A 20-add straight run, then a read of the device that records when it was ticked.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const WAKE: [u16; 27] = [
    0xf240, // 0x08000100 movw r6, #0
    0x0600, // 0x08000102 (second half)
    0xf6c5, // 0x08000104 movt r6, #22529
    0x0601, // 0x08000106 (second half)
    0x2000, // 0x08000108 movs r0, #0
    0x3001, // 0x0800010a adds r0, #1
    0x3002, // 0x0800010c adds r0, #2
    0x3003, // 0x0800010e adds r0, #3
    0x3004, // 0x08000110 adds r0, #4
    0x3005, // 0x08000112 adds r0, #5
    0x3006, // 0x08000114 adds r0, #6
    0x3007, // 0x08000116 adds r0, #7
    0x3008, // 0x08000118 adds r0, #8
    0x3009, // 0x0800011a adds r0, #9
    0x300a, // 0x0800011c adds r0, #10
    0x300b, // 0x0800011e adds r0, #11
    0x300c, // 0x08000120 adds r0, #12
    0x300d, // 0x08000122 adds r0, #13
    0x300e, // 0x08000124 adds r0, #14
    0x300f, // 0x08000126 adds r0, #15
    0x3010, // 0x08000128 adds r0, #16
    0x3011, // 0x0800012a adds r0, #17
    0x3012, // 0x0800012c adds r0, #18
    0x3013, // 0x0800012e adds r0, #19
    0x3014, // 0x08000130 adds r0, #20
    0x6837, // 0x08000132 ldr r7, [r6, #0]
    0xe7fe, // 0x08000134 b.n 8000134 <done>
];
/// Forty blocks of one add and one branch, the last branching back to the first.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const CHAIN: [u16; 80] = [
    0x3001, // 0x08000100 adds r0, #1
    0xe7ff, // 0x08000102 b.n 8000104 <b1>
    0x3001, // 0x08000104 adds r0, #1
    0xe7ff, // 0x08000106 b.n 8000108 <b2>
    0x3001, // 0x08000108 adds r0, #1
    0xe7ff, // 0x0800010a b.n 800010c <b3>
    0x3001, // 0x0800010c adds r0, #1
    0xe7ff, // 0x0800010e b.n 8000110 <b4>
    0x3001, // 0x08000110 adds r0, #1
    0xe7ff, // 0x08000112 b.n 8000114 <b5>
    0x3001, // 0x08000114 adds r0, #1
    0xe7ff, // 0x08000116 b.n 8000118 <b6>
    0x3001, // 0x08000118 adds r0, #1
    0xe7ff, // 0x0800011a b.n 800011c <b7>
    0x3001, // 0x0800011c adds r0, #1
    0xe7ff, // 0x0800011e b.n 8000120 <b8>
    0x3001, // 0x08000120 adds r0, #1
    0xe7ff, // 0x08000122 b.n 8000124 <b9>
    0x3001, // 0x08000124 adds r0, #1
    0xe7ff, // 0x08000126 b.n 8000128 <b10>
    0x3001, // 0x08000128 adds r0, #1
    0xe7ff, // 0x0800012a b.n 800012c <b11>
    0x3001, // 0x0800012c adds r0, #1
    0xe7ff, // 0x0800012e b.n 8000130 <b12>
    0x3001, // 0x08000130 adds r0, #1
    0xe7ff, // 0x08000132 b.n 8000134 <b13>
    0x3001, // 0x08000134 adds r0, #1
    0xe7ff, // 0x08000136 b.n 8000138 <b14>
    0x3001, // 0x08000138 adds r0, #1
    0xe7ff, // 0x0800013a b.n 800013c <b15>
    0x3001, // 0x0800013c adds r0, #1
    0xe7ff, // 0x0800013e b.n 8000140 <b16>
    0x3001, // 0x08000140 adds r0, #1
    0xe7ff, // 0x08000142 b.n 8000144 <b17>
    0x3001, // 0x08000144 adds r0, #1
    0xe7ff, // 0x08000146 b.n 8000148 <b18>
    0x3001, // 0x08000148 adds r0, #1
    0xe7ff, // 0x0800014a b.n 800014c <b19>
    0x3001, // 0x0800014c adds r0, #1
    0xe7ff, // 0x0800014e b.n 8000150 <b20>
    0x3001, // 0x08000150 adds r0, #1
    0xe7ff, // 0x08000152 b.n 8000154 <b21>
    0x3001, // 0x08000154 adds r0, #1
    0xe7ff, // 0x08000156 b.n 8000158 <b22>
    0x3001, // 0x08000158 adds r0, #1
    0xe7ff, // 0x0800015a b.n 800015c <b23>
    0x3001, // 0x0800015c adds r0, #1
    0xe7ff, // 0x0800015e b.n 8000160 <b24>
    0x3001, // 0x08000160 adds r0, #1
    0xe7ff, // 0x08000162 b.n 8000164 <b25>
    0x3001, // 0x08000164 adds r0, #1
    0xe7ff, // 0x08000166 b.n 8000168 <b26>
    0x3001, // 0x08000168 adds r0, #1
    0xe7ff, // 0x0800016a b.n 800016c <b27>
    0x3001, // 0x0800016c adds r0, #1
    0xe7ff, // 0x0800016e b.n 8000170 <b28>
    0x3001, // 0x08000170 adds r0, #1
    0xe7ff, // 0x08000172 b.n 8000174 <b29>
    0x3001, // 0x08000174 adds r0, #1
    0xe7ff, // 0x08000176 b.n 8000178 <b30>
    0x3001, // 0x08000178 adds r0, #1
    0xe7ff, // 0x0800017a b.n 800017c <b31>
    0x3001, // 0x0800017c adds r0, #1
    0xe7ff, // 0x0800017e b.n 8000180 <b32>
    0x3001, // 0x08000180 adds r0, #1
    0xe7ff, // 0x08000182 b.n 8000184 <b33>
    0x3001, // 0x08000184 adds r0, #1
    0xe7ff, // 0x08000186 b.n 8000188 <b34>
    0x3001, // 0x08000188 adds r0, #1
    0xe7ff, // 0x0800018a b.n 800018c <b35>
    0x3001, // 0x0800018c adds r0, #1
    0xe7ff, // 0x0800018e b.n 8000190 <b36>
    0x3001, // 0x08000190 adds r0, #1
    0xe7ff, // 0x08000192 b.n 8000194 <b37>
    0x3001, // 0x08000194 adds r0, #1
    0xe7ff, // 0x08000196 b.n 8000198 <b38>
    0x3001, // 0x08000198 adds r0, #1
    0xe7ff, // 0x0800019a b.n 800019c <b39>
    0x3001, // 0x0800019c adds r0, #1
    0xe7af, // 0x0800019e b.n 8000100 <b0>
];
/// Ten straight instructions and a spin.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const STOP_AT: [u16; 11] = [
    0x2000, // 0x08000100 movs r0, #0
    0x3001, // 0x08000102 adds r0, #1
    0x3002, // 0x08000104 adds r0, #2
    0x3003, // 0x08000106 adds r0, #3
    0x3004, // 0x08000108 adds r0, #4
    0x3005, // 0x0800010a adds r0, #5
    0x3006, // 0x0800010c adds r0, #6
    0x3007, // 0x0800010e adds r0, #7
    0x3008, // 0x08000110 adds r0, #8
    0x3009, // 0x08000112 adds r0, #9
    0xe7fe, // 0x08000114 b.n 8000114 <done>
];
/// A bx to an even address (T clears), ALU code, then a bx to an odd one.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const T_CLEAR: [u16; 18] = [
    0x4804, // 0x08000100 ldr r0, [pc, #16]
    0x4700, // 0x08000102 bx r0
    0xbf00, // 0x08000104 nop
    0xbf00, // 0x08000106 nop
    0x2201, // 0x08000108 movs r2, #1
    0x2302, // 0x0800010a movs r3, #2
    0x18d2, // 0x0800010c adds r2, r2, r3
    0x4902, // 0x0800010e ldr r1, [pc, #8]
    0x4708, // 0x08000110 bx r1
    0xbf00, // 0x08000112 nop
    0x0108, // 0x08000114 .word 0x08000108
    0x0800, // 0x08000116 (second half)
    0x011d, // 0x08000118 .word 0x0800011d
    0x0800, // 0x0800011a (second half)
    0x2404, // 0x0800011c movs r4, #4
    0x3405, // 0x0800011e adds r4, #5
    0xe7fe, // 0x08000120 b.n 8000120 <done>
    0xbf00, // 0x08000122 nop
];
/// Copies the patching loop into DTCM and branches to it.
/// Assembled for ARMv7-M Thumb at 0x08000100.
pub const DTCM_COPY: [u16; 34] = [
    0x4806, // 0x08000100 ldr r0, [pc, #24]
    0xf240, // 0x08000102 movw r1, #256
    0x1100, // 0x08000104 (second half)
    0xf2c2, // 0x08000106 movt r1, #8192
    0x0100, // 0x08000108 (second half)
    0x2208, // 0x0800010a movs r2, #8
    0xf850, // 0x0800010c ldr.w r3, [r0], #4
    0x3b04, // 0x0800010e (second half)
    0xf841, // 0x08000110 str.w r3, [r1], #4
    0x3b04, // 0x08000112 (second half)
    0x3a01, // 0x08000114 subs r2, #1
    0xd1f9, // 0x08000116 bne.n 800010c <copy>
    0x4801, // 0x08000118 ldr r0, [pc, #4]
    0x4700, // 0x0800011a bx r0
    0x0124, // 0x0800011c .word 0x08000124
    0x0800, // 0x0800011e (second half)
    0x0101, // 0x08000120 .word 0x20000101
    0x2000, // 0x08000122 (second half)
    0xf240, // 0x08000124 .word 0x1510f240
    0x1510, // 0x08000126 (second half)
    0xf2c2, // 0x08000128 .word 0x0500f2c2
    0x0500, // 0x0800012a (second half)
    0xf243, // 0x0800012c .word 0x0603f243
    0x0603, // 0x0800012e (second half)
    0x2000, // 0x08000130 .word 0x24002000
    0x2400, // 0x08000132 (second half)
    0x3001, // 0x08000134 .word 0x34013001
    0x3401, // 0x08000136 (second half)
    0x2c05, // 0x08000138 .word 0xd1002c05
    0xd100, // 0x0800013a (second half)
    0x802e, // 0x0800013c .word 0x2c0c802e
    0x2c0c, // 0x0800013e (second half)
    0xd1f8, // 0x08000140 .word 0xe7fed1f8
    0xe7fe, // 0x08000142 (second half)
];
/// An ALU loop in AXI SRAM that touches no device.
/// Assembled for ARMv7-M Thumb at 0x24000000.
pub const AXI_LOOP: [u16; 9] = [
    0x2000, // 0x24000000 movs r0, #0
    0x2101, // 0x24000002 movs r1, #1
    0x1840, // 0x24000004 adds r0, r0, r1
    0x0042, // 0x24000006 lsls r2, r0, #1
    0x4051, // 0x24000008 eors r1, r2
    0x3301, // 0x2400000a adds r3, #1
    0x2b32, // 0x2400000c cmp r3, #50
    0xd1f9, // 0x2400000e bne.n 24000004 <loop>
    0xe7fe, // 0x24000010 b.n 24000010 <done>
];
/// The same loop with a store to a device in every turn.
/// Assembled for ARMv7-M Thumb at 0x24000000.
pub const AXI_DEVICE: [u16; 14] = [
    0xf244, // 0x24000000 movw r6, #17408
    0x4600, // 0x24000002 (second half)
    0xf6c5, // 0x24000004 movt r6, #22530
    0x0602, // 0x24000006 (second half)
    0x2000, // 0x24000008 movs r0, #0
    0x2101, // 0x2400000a movs r1, #1
    0x1840, // 0x2400000c adds r0, r0, r1
    0x0042, // 0x2400000e lsls r2, r0, #1
    0x4051, // 0x24000010 eors r1, r2
    0x6030, // 0x24000012 str r0, [r6, #0]
    0x3301, // 0x24000014 adds r3, #1
    0x2b32, // 0x24000016 cmp r3, #50
    0xd1f8, // 0x24000018 bne.n 2400000c <loop>
    0xe7fe, // 0x2400001a b.n 2400001a <done>
];
/// A loop in AXI SRAM that rewrites its own first instruction after five turns.
/// Assembled for ARMv7-M Thumb at 0x24000000.
pub const AXI_PATCH: [u16; 16] = [
    0xf240, // 0x24000000 movw r5, #16
    0x0510, // 0x24000002 (second half)
    0xf2c2, // 0x24000004 movt r5, #9216
    0x4500, // 0x24000006 (second half)
    0xf243, // 0x24000008 movw r6, #12291
    0x0603, // 0x2400000a (second half)
    0x2000, // 0x2400000c movs r0, #0
    0x2400, // 0x2400000e movs r4, #0
    0x3001, // 0x24000010 adds r0, #1
    0x3401, // 0x24000012 adds r4, #1
    0x2c05, // 0x24000014 cmp r4, #5
    0xd100, // 0x24000016 bne.n 2400001a <cont>
    0x802e, // 0x24000018 strh r6, [r5, #0]
    0x2c0c, // 0x2400001a cmp r4, #12
    0xd1f8, // 0x2400001c bne.n 24000010 <loop>
    0xe7fe, // 0x2400001e b.n 2400001e <done>
];

/// Seven instructions set SysTick going with its reload in the last two halfwords (a literal
/// of the program, so a test can change it), then ten adds and a spin are one block at
/// `CODE + 0xe`. Assembled for ARMv7-M Thumb at 0x08000100.
pub const BOUNDARY: [u16; 22] = [
    0x4808, // 0x08000100 ldr r0, [pc, #32]
    0x4909, // 0x08000102 ldr r1, [pc, #36]
    0x6041, // 0x08000104 str r1, [r0, #4]
    0x2100, // 0x08000106 movs r1, #0
    0x6081, // 0x08000108 str r1, [r0, #8]
    0x2101, // 0x0800010a movs r1, #1
    0x6001, // 0x0800010c str r1, [r0, #0]
    0x3201, // 0x0800010e adds r2, #1
    0x3202, // 0x08000110 adds r2, #2
    0x3203, // 0x08000112 adds r2, #3
    0x3204, // 0x08000114 adds r2, #4
    0x3205, // 0x08000116 adds r2, #5
    0x3206, // 0x08000118 adds r2, #6
    0x3207, // 0x0800011a adds r2, #7
    0x3208, // 0x0800011c adds r2, #8
    0x3209, // 0x0800011e adds r2, #9
    0x320a, // 0x08000120 adds r2, #10
    0xe7fe, // 0x08000122 b.n 8000122
    0xe010, // 0x08000124 .word 0xe000e010 (SysTick control)
    0xe000, // 0x08000126 (second half)
    0x3456, // 0x08000128 .word 0x00123456 (the reload)
    0x0012, // 0x0800012a (second half)
];

/// Calls a subroutine in flash sector 7 of bank 2, unlocks that bank and erases the sector,
/// then calls the subroutine again. Assembled for ARMv7-M Thumb at 0x08000100.
pub const FLASH_ERASE: [u16; 22] = [
    0x4c06, // 0x08000100 ldr r4, [pc, #24]
    0x4807, // 0x08000102 ldr r0, [pc, #28]
    0x4907, // 0x08000104 ldr r1, [pc, #28]
    0x4a08, // 0x08000106 ldr r2, [pc, #32]
    0xf240, // 0x08000108 movw r3, #1972
    0x73b4, // 0x0800010a (second half or data)
    0x2500, // 0x0800010c movs r5, #0
    0x47a0, // 0x0800010e blx r4
    0x6001, // 0x08000110 str r1, [r0, #0]
    0x6002, // 0x08000112 str r2, [r0, #0]
    0x6083, // 0x08000114 str r3, [r0, #8]
    0x47a0, // 0x08000116 blx r4
    0xe7fe, // 0x08000118 b.n 8000118 <done>
    0x0000, // 0x0800011a .short 0x0000
    0x0001, // 0x0800011c .word 0x081e0001
    0x081e, // 0x0800011e (second half or data)
    0x2104, // 0x08000120 .word 0x52002104
    0x5200, // 0x08000122 (second half or data)
    0x0123, // 0x08000124 .word 0x45670123
    0x4567, // 0x08000126 (second half or data)
    0x89ab, // 0x08000128 .word 0xcdef89ab
    0xcdef, // 0x0800012a (second half or data)
];

/// The subroutine `FLASH_ERASE` calls, which sits at the start of bank 2 sector 7: `adds r6,#7;
/// bx lr`.
pub const FLASH_SUBROUTINE: [u16; 2] = [0x3607, 0x4770];

/// Calls the subroutine in flash sector 7 of bank 2 in a loop. Assembled for ARMv7-M Thumb at
/// 0x08000100.
pub const FLASH_LOOP: [u16; 6] = [
    0x4c01, // 0x08000100 ldr r4, [pc, #4]
    0x47a0, // 0x08000102 blx r4
    0xe7fd, // 0x08000104 b.n 8000102
    0x0000, // 0x08000106 padding
    0x0001, // 0x08000108 .word 0x081e0001
    0x081e, // 0x0800010a (second half)
];

/// A loop that never ends and stores three times in every turn to AXI SRAM, between runs of
/// ALU instructions: every store is the interpreter's, and none of them touches a byte a block
/// was built from. Assembled for ARMv7-M Thumb at 0x08000100.
pub const STORE_LOOP: [u16; 16] = [
    0xf240, // movw r5, #0 (0x08000100)
    0x0500, // (second half) (0x08000102)
    0xf2c2, // movt r5, #9216 (0x08000104)
    0x4500, // (second half) (0x08000106)
    0x2400, // movs r4, #0 (0x08000108)
    0x3401, // adds r4, #1 (0x0800010a)
    0x602c, // str r4, [r5, #0] (0x0800010c)
    0x1ce6, // adds r6, r4, #3 (0x0800010e)
    0x606e, // str r6, [r5, #4] (0x08000110)
    0x00a1, // lsls r1, r4, #2 (0x08000112)
    0x4061, // eors r1, r4 (0x08000114)
    0x60a9, // str r1, [r5, #8] (0x08000116)
    0x1dca, // adds r2, r1, #7 (0x08000118)
    0x3a01, // subs r2, #1 (0x0800011a)
    0x4322, // orrs r2, r4 (0x0800011c)
    0xe7f4, // b.n 800010a <loop> (0x0800011e)
];

/// A loop in AXI SRAM that never ends and stores a counter every turn, to the address in the
/// literal in its last two halfwords. Assembled for ARMv7-M Thumb at 0x24000000.
pub const AXI_STORE: [u16; 12] = [
    0x4d04, // 0x24000000 ldr r5, [pc, #16]
    0x2000, // 0x24000002 movs r0, #0
    0x2400, // 0x24000004 movs r4, #0
    0x3001, // 0x24000006 adds r0, #1
    0x6028, // 0x24000008 str r0, [r5, #0]
    0x3401, // 0x2400000a adds r4, #1
    0x2c14, // 0x2400000c cmp r4, #20
    0xe7fa, // 0x2400000e b.n 24000006
    0xe7fe, // 0x24000010 b.n 24000010
    0xbf00, // 0x24000012 nop
    0x0200, // 0x24000014 .word 0x24000200
    0x2400, // 0x24000016 (second half)
];

/// Calls the subroutine in bank 2 sector 7, writes `adds r6,#9` over its first instruction with
/// a plain store to the flash, and calls it again. Assembled for ARMv7-M Thumb at 0x08000100.
pub const FLASH_PATCH: [u16; 14] = [
    0x4c04, // 0x08000100 ldr r4, [pc, #16]
    0x4d05, // 0x08000102 ldr r5, [pc, #20]
    0xf243, // 0x08000104 movw r2, #0x3609
    0x6209, // 0x08000106 (second half)
    0x2600, // 0x08000108 movs r6, #0
    0x47a0, // 0x0800010a blx r4
    0x802a, // 0x0800010c strh r2, [r5, #0]
    0x47a0, // 0x0800010e blx r4
    0xe7fe, // 0x08000110 b.n 8000110
    0xbf00, // 0x08000112 nop
    0x0001, // 0x08000114 .word 0x081e0001
    0x081e, // 0x08000116 (second half)
    0x0000, // 0x08000118 .word 0x081e0000
    0x081e, // 0x0800011a (second half)
];

/// A loop that never ends and programs the first word of another flash granule of bank 2 sector
/// 7 in every turn. Assembled for ARMv7-M Thumb at 0x08000100.
pub const FLASH_PROGRAM: [u16; 10] = [
    0xf240, // movw r5, #0 (0x08000100)
    0x0500, // (second half) (0x08000102)
    0xf6c0, // movt r5, #2078 (0x08000104)
    0x051e, // (second half) (0x08000106)
    0x2400, // movs r4, #0 (0x08000108)
    0x3401, // adds r4, #1 (0x0800010a)
    0x602c, // str r4, [r5, #0] (0x0800010c)
    0x35ff, // adds r5, #255 (0x0800010e)
    0x3501, // adds r5, #1 (0x08000110)
    0xe7fa, // b.n 800010a <loop> (0x08000112)
];

/// Calls the subroutine 0xFC bytes into bank 2 sector 7, then twice writes over one of its adds
/// with a plain store and calls it again: first the second add, before the granule boundary,
/// then the fourth, after it. Assembled for ARMv7-M Thumb at 0x08000100.
pub const FLASH_PATCH_HALVES: [u16; 18] = [
    0x4c06, // 0x08000100 ldr r4, [pc, #24]
    0x4d07, // 0x08000102 ldr r5, [pc, #28]
    0xf243, // 0x08000104 movw r2, #0x360a
    0x620a, // 0x08000106 (second half)
    0xf243, // 0x08000108 movw r3, #0x3614
    0x6314, // 0x0800010a (second half)
    0x2600, // 0x0800010c movs r6, #0
    0x47a0, // 0x0800010e blx r4
    0x802a, // 0x08000110 strh r2, [r5, #0]
    0x47a0, // 0x08000112 blx r4
    0x80ab, // 0x08000114 strh r3, [r5, #4]
    0x47a0, // 0x08000116 blx r4
    0xe7fe, // 0x08000118 b.n 8000118
    0xbf00, // 0x0800011a nop
    0x00fd, // 0x0800011c .word 0x081e00fd
    0x081e, // 0x0800011e (second half)
    0x00fe, // 0x08000120 .word 0x081e00fe
    0x081e, // 0x08000122 (second half)
];

/// The subroutine `FLASH_PATCH_HALVES` calls: `adds r6,#1`, `#2`, `#3`, `#4`; `bx lr`.
pub const FLASH_ADDS: [u16; 5] = [0x3601, 0x3602, 0x3603, 0x3604, 0x4770];

/// Calls a subroutine in AXI SRAM and one at the start of bank 2 sector 7, writes over the first
/// instruction of each with two plain stores in a row, and calls both again. Assembled for
/// ARMv7-M Thumb at 0x08000100.
pub const BOTH_PATCH: [u16; 24] = [
    0x4c07, // 0x08000100 ldr r4, [pc, #28]
    0x4f08, // 0x08000102 ldr r7, [pc, #32]
    0x4d08, // 0x08000104 ldr r5, [pc, #32]
    0x4909, // 0x08000106 ldr r1, [pc, #36]
    0xf243, // 0x08000108 movw r2, #0x3602
    0x6202, // 0x0800010a (second half)
    0xf243, // 0x0800010c movw r3, #0x3609
    0x6309, // 0x0800010e (second half)
    0x2600, // 0x08000110 movs r6, #0
    0x47a0, // 0x08000112 blx r4
    0x47b8, // 0x08000114 blx r7
    0x802a, // 0x08000116 strh r2, [r5, #0]
    0x800b, // 0x08000118 strh r3, [r1, #0]
    0x47a0, // 0x0800011a blx r4
    0x47b8, // 0x0800011c blx r7
    0xe7fe, // 0x0800011e b.n 800011e
    0x0001, // 0x08000120 .word 0x24000001
    0x2400, // 0x08000122 (second half)
    0x0001, // 0x08000124 .word 0x081e0001
    0x081e, // 0x08000126 (second half)
    0x0000, // 0x08000128 .word 0x24000000
    0x2400, // 0x0800012a (second half)
    0x0000, // 0x0800012c .word 0x081e0000
    0x081e, // 0x0800012e (second half)
];
