@ The measured loops. The harness (harness.c) calls each with
@   r0  the number of turns, at least 1
@   r1  a pointer to { p, q, size, groups, stride }
@ and times it with one count of turns and with twice as many, so that what is outside the loop
@ and the last branch, which is not taken, are in both and drop out.
@
@ BEGIN gives the kernel its row in the table: its offset, the operations of one turn, and for a
@ kernel that walks over memory the bytes of one turn. LOOP is the first instruction of the
@ measured loop, on a cache line; AGAIN is its end. test_build.py holds each loop to its name.
@
@ Every access is aligned to its own width: some of the memory may be of the Device type, where
@ an unaligned access is a fault.

    .syntax unified
    .thumb
    .cpu cortex-m7
    .fpu fpv5-d16

    .section .text.table, "ax", %progbits
    .p2align 2
    .hidden tm_table
    .global tm_table
tm_table:

    .section .text.kernels, "ax", %progbits

    .macro BEGIN name, ops, bytes=0
    .pushsection .text.table, "ax", %progbits
t_\name:
    .word k_\name - tm_table, \ops, \bytes
    .popsection
    .type k_\name, %function
k_\name:
    push {r4-r11, lr}
    .endm

    .macro LOOP name
    .p2align 5
l_\name:
    .endm

    .macro AGAIN name
    subs r0, r0, #1
    bne.w l_\name
e_\name:
    .endm

    .macro FINISH name
    AGAIN \name
    pop {r4-r11, pc}
    .endm

@ ---- instructions ---------------------------------------------------------------------------

@ Most of the measured instructions are 32 bits wide, so that fetching costs the same in each. Not
@ so the push and pop of push_pop, the eors of FLIP, or the cmp and itt of it_true and it_false;
@ each of those last two kinds is compared with a twin that has the same layout.

    BEGIN loop_empty, 1
    LOOP loop_empty
    FINISH loop_empty

    .macro INTEGERS
    movw r2, #0x5A71
    movs r3, #3
    movs r4, #7
    movs r5, #1
    .endm

    BEGIN add_dep, 32
    INTEGERS
    LOOP add_dep
    .rept 32
    add.w r4, r4, r2
    .endr
    FINISH add_dep

    @ Eight targets in turn; the sources never change.
    .macro EIGHT op:req, tail:vararg
    .irp to, r4, r5, r6, r7, r8, r9, r10, r11
    \op \to, \tail
    .endr
    .endm

    BEGIN add_ind, 32
    INTEGERS
    LOOP add_ind
    .rept 4
    EIGHT add.w, r2, r3
    .endr
    FINISH add_ind

    @ The chain goes through the operand that is shifted.
    BEGIN add_lsl_dep, 32
    INTEGERS
    LOOP add_lsl_dep
    .rept 32
    add.w r4, r2, r4, lsl #3
    .endr
    FINISH add_lsl_dep

    BEGIN add_lsl_ind, 32
    INTEGERS
    LOOP add_lsl_ind
    .rept 4
    EIGHT add.w, r2, r3, lsl #3
    .endr
    FINISH add_lsl_ind

    BEGIN lsl_reg_dep, 32
    INTEGERS
    LOOP lsl_reg_dep
    .rept 32
    lsl.w r4, r4, r5
    .endr
    FINISH lsl_reg_dep

    BEGIN mul_dep, 32
    INTEGERS
    LOOP mul_dep
    .rept 32
    mul r4, r4, r2
    .endr
    FINISH mul_dep

    BEGIN mul_ind, 32
    INTEGERS
    LOOP mul_ind
    .rept 4
    EIGHT mul, r2, r3
    .endr
    FINISH mul_ind

    @ The chain goes through the sum, as in a sum of products.
    BEGIN mla_dep, 32
    INTEGERS
    LOOP mla_dep
    .rept 32
    mla r4, r2, r3, r4
    .endr
    FINISH mla_dep

    BEGIN mla_ind, 32
    INTEGERS
    LOOP mla_ind
    .rept 4
    EIGHT mla, r2, r3, r3
    .endr
    FINISH mla_ind

    BEGIN umull_dep, 32
    INTEGERS
    LOOP umull_dep
    .rept 32
    umull r4, r5, r4, r2
    .endr
    FINISH umull_dep

    BEGIN umull_ind, 32
    INTEGERS
    LOOP umull_ind
    .rept 8
    umull r4, r5, r2, r3
    umull r6, r7, r2, r3
    umull r8, r9, r2, r3
    umull r10, r11, r2, r3
    .endr
    FINISH umull_ind

    BEGIN udiv_small, 16      @ 7 / 3
    INTEGERS
    movs r2, #7
    LOOP udiv_small
    .rept 2
    EIGHT udiv, r2, r3
    .endr
    FINISH udiv_small

    BEGIN udiv_large, 16      @ 0xFFFFFFFF / 1
    mvn r2, #0
    movs r3, #1
    LOOP udiv_large
    .rept 2
    EIGHT udiv, r2, r3
    .endr
    FINISH udiv_large

@ Each taken branch jumps over one NOP, so that it goes somewhere the next fetch would not.

    @ The compare is for nothing here: with it b_taken and bcc_taken differ only in the condition.
    BEGIN b_taken, 16
    LOOP b_taken
    cmp.w r1, r1
    .rept 16
    b.w 1f
    nop.w
1:
    .endr
    FINISH b_taken

    BEGIN bcc_taken, 16
    LOOP bcc_taken
    cmp.w r1, r1
    .rept 16
    beq.w 1f
    nop.w
1:
    .endr
    FINISH bcc_taken

    BEGIN bcc_not, 16
    LOOP bcc_not
    cmp.w r1, #0
    .rept 16
    beq.w 2f
    .endr
    AGAIN bcc_not
2:
    pop {r4-r11, pc}

    @ One branch, seen once a turn. bcc_same takes it every time; bcc_alt takes it every other
    @ time. The two loops are the same code.
    .macro FLIP name, by
    BEGIN \name, 1
    movs r4, #\by
    movs r5, #\by
    LOOP \name
    eors r4, r4, r5
    beq.w 1f
    nop.w
1:
    FINISH \name
    .endm

    FLIP bcc_same, 0
    FLIP bcc_alt, 1

    @ One branch a turn on a bit that cannot be guessed: r4 is the state of a xorshift, with a
    @ period of 2^32 - 1, and its lowest bit after each step says which way the branch goes.
    @ bcc_rand_same is the same code with that bit taken out, so its branch is always taken.
    .macro RANDOM name, mask
    BEGIN \name, 1
    movw r4, #0xF491
    movt r4, #0x2545
    movs r5, #\mask
    LOOP \name
    eor.w r4, r4, r4, lsl #13
    eor.w r4, r4, r4, lsr #17
    eor.w r4, r4, r4, lsl #5
    ands.w r6, r4, r5
    beq.w 1f
    nop.w
1:
    FINISH \name
    .endm

    RANDOM bcc_rand, 1
    RANDOM bcc_rand_same, 0

    BEGIN call_ret, 8
    LOOP call_ret
    .rept 8
    bl 9f
    .endr
    FINISH call_ret
    .p2align 5
9:
    bx lr

    BEGIN it_true, 8
    INTEGERS
    LOOP it_true
    cmp r1, r1
    .rept 4
    itt eq
    addeq.w r4, r2, r3
    addeq.w r5, r2, r3
    itt eq
    addeq.w r6, r2, r3
    addeq.w r7, r2, r3
    .endr
    FINISH it_true

    BEGIN it_false, 8
    INTEGERS
    LOOP it_false
    cmp r1, r1
    .rept 4
    itt ne
    addne.w r4, r2, r3
    addne.w r5, r2, r3
    itt ne
    addne.w r6, r2, r3
    addne.w r7, r2, r3
    .endr
    FINISH it_false

    @ r4 is loaded and then used by the next instruction, or not used at all.
    .macro STACKLOAD name, from
    BEGIN \name, 16
    INTEGERS
    push {r2, r3}
    LOOP \name
    .rept 16
    ldr.w r4, [sp]
    add.w r5, r5, \from
    .endr
    AGAIN \name
    add sp, sp, #8
    pop {r4-r11, pc}
    .endm

    STACKLOAD ldr_use, r4
    STACKLOAD ldr_nouse, r3

    BEGIN push_pop, 8
    LOOP push_pop
    .rept 8
    push {r4-r7}
    pop {r4-r7}
    .endr
    FINISH push_pop

@ Floating point, in doubles (d) and singles (s). x and y are 3.0 and 1.75, exact in both.

    .macro FBEGIN name, ops
    BEGIN \name, \ops
    vpush {d8-d15}
    .endm

    .macro FFINISH name
    AGAIN \name
    vpop {d8-d15}
    pop {r4-r11, pc}
    .endm

    .macro FEIGHT op:req, tail:vararg
    .irp to, 16, 17, 18, 19, 20, 21, 22, 23
    \op s\to, \tail
    .endr
    .endm

    .macro DEIGHT op:req, tail:vararg
    .irp to, 8, 9, 10, 11, 12, 13, 14, 15
    \op d\to, \tail
    .endr
    .endm

    .macro FLOATS size, r, each
    FBEGIN vadd_\size\()_dep, 32
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    LOOP vadd_\size\()_dep
    .rept 32
    vadd.\size \r\()0, \r\()0, \r\()1
    .endr
    FFINISH vadd_\size\()_dep

    FBEGIN vadd_\size\()_ind, 32
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    LOOP vadd_\size\()_ind
    .rept 4
    \each vadd.\size, \r\()0, \r\()1
    .endr
    FFINISH vadd_\size\()_ind

    @ Times 1.0, so that the chain neither grows nor fades to nothing.
    FBEGIN vmul_\size\()_dep, 32
    vmov.\size \r\()0, #1.75
    vmov.\size \r\()1, #1.0
    LOOP vmul_\size\()_dep
    .rept 32
    vmul.\size \r\()0, \r\()0, \r\()1
    .endr
    FFINISH vmul_\size\()_dep

    FBEGIN vmul_\size\()_ind, 32
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    LOOP vmul_\size\()_ind
    .rept 4
    \each vmul.\size, \r\()0, \r\()1
    .endr
    FFINISH vmul_\size\()_ind

    FBEGIN vmla_\size\()_dep, 32
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    vmov.\size \r\()2, #3.0
    LOOP vmla_\size\()_dep
    .rept 32
    vmla.\size \r\()0, \r\()1, \r\()2
    .endr
    FFINISH vmla_\size\()_dep

    @ VMLA adds to its target, so each target is used again only after seven others.
    FBEGIN vmla_\size\()_ind, 32
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    \each vmov.\size, #1.0
    LOOP vmla_\size\()_ind
    .rept 4
    \each vmla.\size, \r\()0, \r\()1
    .endr
    FFINISH vmla_\size\()_ind

    @ x = 3 / x goes between 1.75 and 1.714..., so the quotient never becomes a simple number.
    FBEGIN vdiv_\size\()_dep, 8
    vmov.\size \r\()0, #1.75
    vmov.\size \r\()1, #3.0
    LOOP vdiv_\size\()_dep
    .rept 8
    vdiv.\size \r\()0, \r\()1, \r\()0
    .endr
    FFINISH vdiv_\size\()_dep

    FBEGIN vdiv_\size\()_ind, 8
    vmov.\size \r\()0, #3.0
    vmov.\size \r\()1, #1.75
    LOOP vdiv_\size\()_ind
    \each vdiv.\size, \r\()0, \r\()1
    FFINISH vdiv_\size\()_ind

    FBEGIN vsqrt_\size\()_ind, 8
    vmov.\size \r\()0, #3.0
    LOOP vsqrt_\size\()_ind
    \each vsqrt.\size, \r\()0
    FFINISH vsqrt_\size\()_ind
    .endm

    FLOATS f64, d, DEIGHT
    FLOATS f32, s, FEIGHT

    @ A chain of square roots soon settles at 1, so each turn starts again from a large number,
    @ 2^1023 and 2^127, which eight roots do not bring to 1.
    FBEGIN vsqrt_f64_dep, 8
    movs r2, #0
    movw r3, #0
    movt r3, #0x7FE0
    vmov d1, r2, r3
    LOOP vsqrt_f64_dep
    vmov.f64 d0, d1
    .rept 8
    vsqrt.f64 d0, d0
    .endr
    FFINISH vsqrt_f64_dep

    FBEGIN vsqrt_f32_dep, 8
    movw r3, #0
    movt r3, #0x7F00
    vmov s1, r3
    LOOP vsqrt_f32_dep
    vmov.f32 s0, s1
    .rept 8
    vsqrt.f32 s0, s0
    .endr
    FFINISH vsqrt_f32_dep

    BEGIN cvt_i32_f64, 8
    INTEGERS
    LOOP cvt_i32_f64
    .rept 8
    vmov s0, r2
    vcvt.f64.s32 d1, s0
    vcvt.s32.f64 s0, d1
    vmov r2, s0
    .endr
    FINISH cvt_i32_f64

@ ---- memory ---------------------------------------------------------------------------------

@ A walk goes over `size` bytes in `groups` turns and starts again at the front, without a branch.
@   r1 the place in p   r2 the place in q   r3 size   lr groups   r12 the groups left

    .macro WALKBEGIN name, ops, bytes
    BEGIN \name, \ops, \bytes
    ldrd r2, r3, [r1, #4]
    ldrd lr, r4, [r1, #12]
    ldr r1, [r1]
    mov r12, lr
    movs r5, #0
    .endm

    .macro WALKAGAIN name
    subs.w r12, r12, #1
    itt eq
    subeq.w r1, r1, r3
    moveq.w r12, lr
    FINISH \name
    .endm

    .macro COPYAGAIN name
    subs.w r12, r12, #1
    ittt eq
    subeq.w r1, r1, r3
    subeq.w r2, r2, r3
    moveq.w r12, lr
    FINISH \name
    .endm

@ The chase: r5 is what was loaded, made 0, and the next address is r1 + r5. It needs nothing
@ written in the memory, and the core cannot know the address before the load is done. r4 is the
@ stride. loop_chase is the same loop with no loads.

    WALKBEGIN loop_chase, 1, 0
    LOOP loop_chase
    .rept 4
    and.w r5, r5, #0
    add.w r1, r1, r4
    .endr
    WALKAGAIN loop_chase

    WALKBEGIN chase, 4, 0
    LOOP chase
    .rept 4
    ldr.w r5, [r1, r5]
    and.w r5, r5, #0
    add.w r1, r1, r4
    .endr
    WALKAGAIN chase

    WALKBEGIN loop_seq, 1, 64
    LOOP loop_seq
    add.w r1, r1, #64
    WALKAGAIN loop_seq

    @ `count` accesses of `width` bytes, `step` apart, with r4 to r11 in turn.
    .macro SEQUENCE name, op, count, width, step
    WALKBEGIN \name, \count, \count * \step
    LOOP \name
    .set at, 0
    .rept \count / 8
    .irp reg, r4, r5, r6, r7, r8, r9, r10, r11
    \op \reg, [r1, #at]
    .set at, at + \step
    .endr
    .endr
    add.w r1, r1, #\count * \step
    WALKAGAIN \name
    .endm

    SEQUENCE ldrb, ldrb.w, 64, 1, 1
    SEQUENCE ldrh, ldrh.w, 32, 2, 2
    SEQUENCE ldr, ldr.w, 16, 4, 4
    SEQUENCE strb, strb.w, 64, 1, 1
    SEQUENCE strh, strh.w, 32, 2, 2
    SEQUENCE str, str.w, 16, 4, 4
    SEQUENCE str_line, str.w, 8, 4, 32

    .macro DOUBLES name, op
    WALKBEGIN \name, 8, 64
    LOOP \name
    .set at, 0
    .rept 2
    \op r4, r5, [r1, #at]
    \op r6, r7, [r1, #at + 8]
    \op r8, r9, [r1, #at + 16]
    \op r10, r11, [r1, #at + 24]
    .set at, at + 32
    .endr
    add.w r1, r1, #64
    WALKAGAIN \name
    .endm

    DOUBLES ldrd, ldrd
    DOUBLES strd, strd

    .macro VDOUBLES name, op
    WALKBEGIN \name, 8, 64
    LOOP \name
    .set at, 0
    .irp reg, d0, d1, d2, d3, d4, d5, d6, d7
    \op \reg, [r1, #at]
    .set at, at + 8
    .endr
    add.w r1, r1, #64
    WALKAGAIN \name
    .endm

    VDOUBLES vldr64, vldr
    VDOUBLES vstr64, vstr

    WALKBEGIN ldm8, 2, 64
    LOOP ldm8
    .rept 2
    ldmia.w r1!, {r4-r11}
    .endr
    WALKAGAIN ldm8

    WALKBEGIN stm8, 2, 64
    LOOP stm8
    .rept 2
    stmia.w r1!, {r4-r11}
    .endr
    WALKAGAIN stm8

    WALKBEGIN copy_ldr, 16, 64
    LOOP copy_ldr
    .set at, 0
    .rept 2
    .irp reg, r4, r5, r6, r7, r8, r9, r10, r11
    ldr.w \reg, [r1, #at]
    str.w \reg, [r2, #at]
    .set at, at + 4
    .endr
    .endr
    add.w r1, r1, #64
    add.w r2, r2, #64
    COPYAGAIN copy_ldr

    WALKBEGIN copy_ldm, 2, 64
    LOOP copy_ldm
    .rept 2
    ldmia.w r1!, {r4-r11}
    stmia.w r2!, {r4-r11}
    .endr
    COPYAGAIN copy_ldm

@ ---- straight lines --------------------------------------------------------------------------

#ifdef STRAIGHT
@ Straight-line code that fits in the 16 KB instruction cache, and code that is three times its
@ size. The instructions are those of add_dep, so what a turn costs above that is the fetching.

    BEGIN line_8k, 2048
    INTEGERS
    LOOP line_8k
    .rept 2048
    add.w r4, r4, r2
    .endr
    FINISH line_8k

    BEGIN line_48k, 12288
    INTEGERS
    LOOP line_48k
    .rept 12288
    add.w r4, r4, r2
    .endr
    FINISH line_48k
#endif
