//! Four of the exports written for the JIT, called from outside the crate as a translating JIT
//! would call them: the IT-state setter, bulk cycle accounting, the closed-form SysTick and DWT
//! catch-up, and the read-only mask state that the harness compares. Nothing in this build calls
//! them but these tests.
//!
//! The catch-up must give the same answer as the per-cycle loop for every state, so the test
//! does both on the same state and compares the counters, the SysTick registers and whether
//! SysTick is pending.

use zmu_cortex_m::Processor;
use zmu_cortex_m::bus::Bus;
use zmu_cortex_m::core::exception::{Exception, ExceptionHandling};
use zmu_cortex_m::core::register::{Apsr, BaseReg, Ipsr, Reg};
use zmu_cortex_m::decoder::{decode_16, decode_32};
use zmu_cortex_m::executor::Executor;

/// A core with SysTick in the state given. The fields are set directly because the test is
/// about the counters, not about the way the guest reaches the state.
fn systick(rvr: u32, cvr: u32, csr: u32) -> Processor {
    let mut processor = Processor::new();
    processor.syst_rvr = rvr;
    processor.syst_cvr = cvr;
    processor.syst_csr = csr;
    processor.dwt_ctrl = 1;
    processor.dwt_cyccnt = 1_000;
    processor
}

#[test]
fn the_it_state_can_be_set_and_read_back() {
    let mut processor = Processor::new();
    for state in [0u8, 0b0000_1000, 0b0001_1111, 0b0010_1100] {
        processor.set_itstate(state);
        assert_eq!(processor.get_itstate(), state);
    }
}

// The state the setter writes is what an instruction's condition is read from: `movs r0, #5`
// runs in `it eq` with Z set, and is skipped with Z clear.
#[test]
fn the_it_state_setter_puts_the_next_instruction_under_its_condition() {
    let mut taken = Processor::new();
    taken.psr.set_z_bit(true);
    taken.set_itstate(0b0000_1000);
    taken.execute(&decode_16(0x2005), 2);
    assert_eq!(taken.get_r(Reg::R0), 5);

    let mut skipped = Processor::new();
    skipped.set_itstate(0b0000_1000);
    skipped.execute(&decode_16(0x2005), 2);
    assert_eq!(skipped.get_r(Reg::R0), 0);
}

#[test]
fn the_mask_state_reads_the_defaults() {
    let processor = Processor::new();
    let state = processor.mask_state();
    assert!(!state.primask);
    assert!(!state.faultmask);
    assert_eq!(state.basepri, 0);
    assert_eq!(state.control, 0);
    assert!(!state.handler_mode);
}

// The masks, CONTROL and the mode set by real instructions: the getter must report what the
// machine itself did, not what a test staged. `cpsid f` and `cpsie f` decode as undefined in
// this core, so FAULTMASK is set with `msr faultmask, r0`, which the executor runs.
#[test]
fn the_mask_state_reports_what_real_instructions_set() {
    let mut processor = Processor::new();
    processor.set_msp(0x2000_7000);
    processor.set_psp(0x2000_8000);

    processor.execute(&decode_16(0xb672), 2); // cpsid i
    assert!(processor.mask_state().primask);
    processor.execute(&decode_16(0xb662), 2); // cpsie i
    assert!(!processor.mask_state().primask);

    #[cfg(not(feature = "armv6m"))]
    {
        // FAULTMASK is set on a core of its own: once set it refuses its own clearing while the
        // execution priority is -1, in any mode, so the exception return is what clears it
        // (`cpsie f` decodes as undefined here). The set and the refused clear are both
        // asserted below.
        let mut fault = Processor::new();
        fault.set_r(Reg::R0, 1);
        fault.execute(&decode_32(0xf380_8813), 4); // msr faultmask, r0
        assert!(fault.mask_state().faultmask);
        fault.set_r(Reg::R0, 0);
        fault.execute(&decode_32(0xf380_8813), 4); // msr faultmask, r0: refused, priority is -1
        assert!(
            fault.mask_state().faultmask,
            "a set FAULTMASK refuses its own clear"
        );

        processor.set_r(Reg::R0, 0x5a);
        processor.execute(&decode_32(0xf380_8811), 4); // msr basepri, r0
        assert_eq!(processor.mask_state().basepri, 0x5a);
        processor.set_r(Reg::R0, 0);
        processor.execute(&decode_32(0xf380_8811), 4);
        assert_eq!(processor.mask_state().basepri, 0);
    }

    // A CONTROL write picks the process stack, which is neither the default nor all ones.
    processor.set_r(Reg::R0, 0b10);
    processor.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    assert_eq!(processor.mask_state().control, 0b10);

    // CONTROL bit 2, FPCA: the bit the firmware's own FP lazy stacking sets. A getter that
    // packed only bits 0 and 1 reports the reset value here.
    #[cfg(feature = "has-fp")]
    {
        processor.set_r(Reg::R0, 0b100);
        processor.execute(&decode_32(0xf380_8814), 4); // msr control, r0
        assert_eq!(processor.mask_state().control, 0b100);
        processor.set_r(Reg::R0, 0b110);
        processor.execute(&decode_32(0xf380_8814), 4);
        assert_eq!(processor.mask_state().control, 0b110);
    }

    // svc #0 enters the SVCall handler, which takes handler mode.
    processor.write32(0x2c, 0x0000_0101).unwrap();
    processor.execute(&decode_16(0xdf00), 2);
    assert!(processor.mask_state().handler_mode);
}

/// CONTROL as `mrs r0, control` answers it: three field reads in the executor, independent of the
/// packing `mask_state` uses. The caller owns the machine, so the read's own side effects on the
/// register and the PC do not matter here.
fn control_by_mrs(processor: &mut Processor) -> u8 {
    processor.execute(&decode_32(0xf3ef_8014), 4); // mrs r0, control
    (processor.get_r(Reg::R0) & 0b111) as u8
}

/// BASEPRI as `mrs r0, basepri` answers it: one `set_bits(0..8)` in the executor, independent of
/// the packing `mask_state` uses.
#[cfg(not(feature = "armv6m"))]
fn basepri_by_mrs(processor: &mut Processor) -> u8 {
    processor.execute(&decode_32(0xf3ef_8011), 4); // mrs r0, basepri
    (processor.get_r(Reg::R0) & 0xff) as u8
}

// The getter against the route a guest has to the same state. `mask_state` packs CONTROL with
// `From<Control>`; `mrs r0, control` reads the three bits one at a time in the executor and
// shares no code with it. Two independent readings of the same fields, so a fault in either is
// caught here: a getter packed as `& 0b11` disagrees on bit 2, and one taken from the mode
// disagrees on every bit. Each value gets a fresh core, because `n_priv` refuses later writes in
// thread mode, which the last leg below asserts.
//
// The reads below cover the axes a getter could condition on: CONTROL with both masks clear (the
// sweep), with PRIMASK set, with FAULTMASK set, and in handler mode. Every leg reaches its state
// with a real instruction; none writes a CONTROL or a mask field directly, so each leg would
// catch a getter that answers from the field it branches on rather than from the one it returns.
// PRIMASK set and handler mode together was kept out of this list on the claim that `svc` does
// not preempt under PRIMASK in this core. That claim was wrong: the SVC is escalated to a forced
// HardFault and the entry is taken, so the pair is reached and the leg is in
// `the_getter_agrees_with_a_real_mrs_with_primask_set_in_handler_mode`.
#[test]
fn the_getter_agrees_with_control_read_by_a_real_mrs() {
    for value in 0u32..8 {
        let mut processor = Processor::new();
        processor.set_r(Reg::R0, value);
        processor.execute(&decode_32(0xf380_8814), 4); // msr control, r0
        let by_mrs = control_by_mrs(&mut processor);
        assert_eq!(
            processor.mask_state().control,
            by_mrs,
            "CONTROL written as {value:#05b}"
        );
    }

    // PRIMASK set, with CONTROL already written. `cpsid i` leaves the core privileged, so the
    // CONTROL write before it is the one that stands.
    let mut primask = Processor::new();
    primask.set_r(Reg::R0, 0b100);
    primask.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    primask.execute(&decode_16(0xb672), 2); // cpsid i
    assert!(primask.mask_state().primask, "cpsid i sets PRIMASK");
    let by_mrs = control_by_mrs(&mut primask);
    assert_eq!(primask.mask_state().control, by_mrs, "CONTROL with PRIMASK");
    #[cfg(feature = "has-fp")]
    assert_eq!(by_mrs, 0b100, "CONTROL with PRIMASK");

    // FAULTMASK set, which also puts the execution priority at -1. The CONTROL write is gated on
    // privilege, not on priority, so it still lands; the FAULTMASK write itself has no gate.
    #[cfg(not(feature = "armv6m"))]
    {
        let mut faultmask = Processor::new();
        faultmask.set_r(Reg::R0, 1);
        faultmask.execute(&decode_32(0xf380_8813), 4); // msr faultmask, r0
        assert!(
            faultmask.mask_state().faultmask,
            "msr faultmask sets FAULTMASK"
        );
        faultmask.set_r(Reg::R0, 0b100);
        faultmask.execute(&decode_32(0xf380_8814), 4); // msr control, r0
        let by_mrs = control_by_mrs(&mut faultmask);
        assert_eq!(
            faultmask.mask_state().control,
            by_mrs,
            "CONTROL with FAULTMASK"
        );
        #[cfg(feature = "has-fp")]
        assert_eq!(by_mrs, 0b100, "CONTROL with FAULTMASK");
    }

    // Handler mode, reached with `svc`. The entry clears CONTROL, so the leg writes it again
    // inside the handler and reads it there: the mode is the state under test, not the value.
    let mut handler = Processor::new();
    handler.set_msp(0x2000_7000);
    handler.write32(0x2c, 0x0000_0101).unwrap();
    handler.execute(&decode_16(0xdf00), 2); // svc #0
    assert!(
        handler.mask_state().handler_mode,
        "svc #0 takes handler mode"
    );
    assert_eq!(
        control_by_mrs(&mut handler),
        0b000,
        "the entry clears CONTROL"
    );
    handler.set_r(Reg::R0, 0b100);
    handler.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    let by_mrs = control_by_mrs(&mut handler);
    assert_eq!(
        handler.mask_state().control,
        by_mrs,
        "CONTROL in handler mode"
    );
    #[cfg(feature = "has-fp")]
    assert_eq!(by_mrs, 0b100, "CONTROL in handler mode");

    // The same bit set by the write site the real firmware reaches: an FP load with lazy
    // stacking active starts the FP context, and both routes must report it.
    #[cfg(feature = "has-fp")]
    {
        let mut processor = Processor::new();
        processor.set_r(Reg::R0, 0x2000_0100);
        processor.cpacr = 0x00f0_0000;
        processor.fpccr = 1 << 31; // ASPEN: lazy stacking, as the firmware configures it
        assert_eq!(processor.mask_state().control & 0b100, 0);
        processor.execute(&decode_32(0xecb0_0b04), 4); // vldmia r0!, {d0, d1}
        assert_eq!(processor.mask_state().control, 0b100);
        assert_eq!(control_by_mrs(&mut processor), 0b100);
    }

    // `n_priv` refuses a later CONTROL write in thread mode, which is why each value above gets
    // its own core. Asserted rather than assumed: the write that sets the bit lands, the next
    // one is refused and the byte is unchanged on both routes.
    let mut unprivileged = Processor::new();
    unprivileged.set_r(Reg::R0, 0b001);
    unprivileged.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    assert_eq!(
        unprivileged.mask_state().control,
        0b001,
        "the write that takes privilege away lands"
    );
    unprivileged.set_r(Reg::R0, 0b010);
    unprivileged.execute(&decode_32(0xf380_8814), 4); // msr control, r0: refused, thread mode
    assert_eq!(
        unprivileged.mask_state().control,
        0b001,
        "an unprivileged thread-mode write is refused"
    );
    assert_eq!(
        control_by_mrs(&mut unprivileged),
        0b001,
        "an unprivileged thread-mode write is refused"
    );
}

// BASEPRI through both routes, bit by bit. Before 2026-11-26 the getter was
// asserted only against `0x5a` and `0`, and `0x5a` is `0b0101_1010`: bit 7 was never set or
// cleared anywhere, so a getter of `self.basepri & 0x7f` kept the whole suite green (the mutant
// getter was planted deliberately and measured).
// Bit coverage alone was not enough: this test runs with both masks clear, so a getter that
// dropped a bit only while a mask was set survived it and the whole suite. That mask axis is
// `the_basepri_getter_agrees_with_a_real_mrs_in_every_mask_state` below, which sweeps the field.
//
// Which bits exist: the part's SVD (`crates/cmm2-core/data/STM32H743.svd`, `nvicPrioBits` = 4)
// reports four implemented priority bits, which on that part are the top four of an eight-bit
// priority field; this core does not model that truncation. `msr basepri, r0` keeps all eight bits
// (`executor/status_register.rs`, `self.basepri = r_n.get_bits(0..8) as u8`) and
// `get_execution_priority` compares the whole byte, so every one of the eight is live here and
// every one is asserted.
//
// The armv6m build has neither the register nor a route to it: `SYSm` 0x11 is not a special
// register there, so `msr` and `mrs` with BASEPRI decode as UDF (`decoder/mrs.rs`) and the getter
// is the only reading. That build asserts the getter answers 0 for every value; there is nothing
// to compare it with.
#[test]
fn the_basepri_getter_agrees_with_a_real_mrs_at_every_bit() {
    // 0, 0xff, and each single bit from 0x01 to 0x80: bit 7 goes in on its own as 0x80, with
    // every other bit clear in that same value, and comes in set with the rest in 0xff.
    for value in [0x00u8, 0xff, 0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80] {
        #[cfg(feature = "armv6m")]
        assert_eq!(
            Processor::new().mask_state().basepri,
            0,
            "armv6m has no BASEPRI: {value:#04x}"
        );
        #[cfg(not(feature = "armv6m"))]
        {
            let mut processor = Processor::new();
            processor.set_r(Reg::R0, u32::from(value));
            processor.execute(&decode_32(0xf380_8811), 4); // msr basepri, r0
            let by_mrs = basepri_by_mrs(&mut processor);
            assert_eq!(by_mrs, value, "mrs after msr with {value:#04x}");
            assert_eq!(
                processor.mask_state().basepri,
                value,
                "mask_state after msr with {value:#04x}"
            );
        }
    }
}

// BASEPRI through both routes in every mask state, for every value the field can hold. The last
// round of this getter was defeated by a fault conditioned on a field the tests never varied at
// the same time as the returned one: `& 0x7f` under PRIMASK survived everything, because no test
// read `mask_state().basepri` with a mask set. So the axes are the same four the
// CONTROL legs use — both masks clear, PRIMASK set, FAULTMASK set, handler mode — and each is
// walked over the whole domain of the byte, 0x00 to 0xff, rather than over pinned values.
//
// Twice, because the two routes must agree: `mrs r0, basepri` reads the field one way in the
// executor and `mask_state` packs it another, and the compare is between them. `by_mrs` is also
// pinned to the value written, so a leg where neither route moved the field cannot pass.
//
// The values reach the field with `msr basepri, r0`, which in this core is gated on privilege
// alone: unlike `msr faultmask` it is not refused at execution priority -1, so the FAULTMASK leg
// writes it with the priority at -1 and reads it back there. That is measured by this leg, not
// assumed; the assert on the mask inside each `prepare` is what makes each leg's state real.
#[cfg(not(feature = "armv6m"))]
fn basepri_sweep_under(label: &str, prepare: fn(&mut Processor)) {
    for value in 0u8..=0xff {
        let mut processor = Processor::new();
        prepare(&mut processor);
        processor.set_r(Reg::R0, u32::from(value));
        processor.execute(&decode_32(0xf380_8811), 4); // msr basepri, r0
        let by_mrs = basepri_by_mrs(&mut processor);
        assert_eq!(
            by_mrs, value,
            "mrs with {label}, after msr with {value:#04x}"
        );
        assert_eq!(
            processor.mask_state().basepri,
            value,
            "mask_state with {label}, after msr with {value:#04x}"
        );
    }
}

#[cfg(not(feature = "armv6m"))]
fn both_masks_clear(processor: &mut Processor) {
    let state = processor.mask_state();
    assert!(
        !state.primask && !state.faultmask && !state.handler_mode,
        "the clear leg's state is not clear"
    );
}

#[cfg(not(feature = "armv6m"))]
fn primask_set(processor: &mut Processor) {
    processor.execute(&decode_16(0xb672), 2); // cpsid i
    assert!(processor.mask_state().primask, "cpsid i sets PRIMASK");
}

#[cfg(not(feature = "armv6m"))]
fn faultmask_set(processor: &mut Processor) {
    processor.set_r(Reg::R0, 1);
    processor.execute(&decode_32(0xf380_8813), 4); // msr faultmask, r0
    assert!(
        processor.mask_state().faultmask,
        "msr faultmask sets FAULTMASK"
    );
}

#[cfg(not(feature = "armv6m"))]
fn in_handler_mode(processor: &mut Processor) {
    processor.set_msp(0x2000_7000);
    processor.write32(0x2c, 0x0000_0101).unwrap(); // SVCall vector
    processor.execute(&decode_16(0xdf00), 2); // svc #0
    assert!(
        processor.mask_state().handler_mode,
        "svc #0 takes handler mode"
    );
}

#[cfg(not(feature = "armv6m"))]
#[test]
fn the_basepri_getter_agrees_with_a_real_mrs_in_every_mask_state() {
    /// One mask state: its name for the failure message, and the way to reach it.
    type Leg = (&'static str, fn(&mut Processor));
    let legs: [Leg; 4] = [
        ("both masks clear", both_masks_clear),
        ("PRIMASK set", primask_set),
        ("FAULTMASK set", faultmask_set),
        ("handler mode", in_handler_mode),
    ];
    for (label, prepare) in legs {
        basepri_sweep_under(label, prepare);
    }
}

// PRIMASK set and handler mode together, the pair the getter record called unreachable. It is
// reached in two instructions: an SVC that cannot preempt is escalated to a forced HardFault and
// the entry is taken (executor/exception.rs), so the handler runs with PRIMASK still set. No other
// test in this file reads CONTROL in that state, so a getter conditioned on it went unseen: the
// gate planted one and the whole suite, the 50-million firmware run included, stayed green.
#[test]
fn the_getter_agrees_with_a_real_mrs_with_primask_set_in_handler_mode() {
    let mut processor = Processor::new();
    processor.set_msp(0x2000_7000);
    processor.write32(0x0c, 0x0000_0101).unwrap(); // HardFault vector
    processor.write32(0x2c, 0x0000_0101).unwrap(); // SVCall vector
    processor.execute(&decode_16(0xb672), 2); // cpsid i
    assert!(processor.mask_state().primask, "cpsid i sets PRIMASK");
    processor.execute(&decode_16(0xdf00), 2); // svc #0
    let state = processor.mask_state();
    assert!(
        state.handler_mode,
        "svc #0 with PRIMASK set takes handler mode"
    );
    assert!(state.primask, "the entry keeps PRIMASK set");
    assert_eq!(
        processor.psr.get_isr_number(),
        usize::from(Exception::HardFault),
        "the SVC could not preempt, so the entry taken is the forced HardFault"
    );

    processor.set_r(Reg::R0, 0b100);
    processor.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    let by_mrs = control_by_mrs(&mut processor);
    assert_eq!(
        processor.mask_state().control,
        by_mrs,
        "CONTROL with PRIMASK set in handler mode"
    );
    #[cfg(feature = "has-fp")]
    assert_eq!(by_mrs, 0b100, "CONTROL with PRIMASK set in handler mode");

    // The other half of the old sentence, that CONTROL cannot be written after `n_priv` is set: it
    // cannot in thread mode, but a handler is always privileged, so a write here lands with
    // `n_priv` set in the byte it writes.
    processor.set_r(Reg::R0, 0b101);
    processor.execute(&decode_32(0xf380_8814), 4); // msr control, r0
    let by_mrs = control_by_mrs(&mut processor);
    assert_eq!(
        processor.mask_state().control,
        by_mrs,
        "CONTROL with n_priv set in a handler"
    );
    #[cfg(feature = "has-fp")]
    assert_eq!(by_mrs, 0b101, "CONTROL with n_priv set in a handler");
}

#[test]
fn account_cycles_counts_the_cycle_counter_the_dwt_and_systick() {
    let mut processor = systick(9, 0, 1);
    processor.account_cycles(5);
    assert_eq!(processor.cycle_count, 5);
    assert_eq!(processor.dwt_cyccnt, 1_005);
    // Five cycles from zero: the first reloads to 9, then four count down.
    assert_eq!(processor.syst_cvr, 5);
}

// The helpers above force `dwt_ctrl = 1`, so this is the only case that exercises
// `catch_up_counters` with DWT disabled. The guard is redundant with `dwt_tick`'s own mask
// (`peripheral/dwt.rs:41-43`); what this test pins is the contract — the cycle counter is
// charged, the DWT count does not move, SysTick advances.
#[test]
fn catch_up_counters_leaves_the_dwt_count_alone_when_dwt_is_disabled() {
    let mut processor = systick(9, 0, 1);
    processor.dwt_ctrl = 0;
    processor.catch_up_counters(5);
    assert_eq!(
        processor.cycle_count, 5,
        "the cycle counter is charged anyway"
    );
    assert_eq!(
        processor.dwt_cyccnt, 1_000,
        "DWT is disabled: its count must not move"
    );
    // SysTick is not under the DWT guard: five cycles from zero, as above.
    assert_eq!(processor.syst_cvr, 5);
}

#[test]
fn the_closed_form_catch_up_gives_the_loops_answer() {
    for rvr in [0, 1, 2, 3, 7, 0x00ff_ffff] {
        for cvr in [0, 1, 2, 3, 7, 0x00ff_ffff] {
            for csr in [0, 1, 3, 7] {
                for cycles in [0, 1, 2, 3, 4, 5, 8, 9, 16, 100, 1_000] {
                    let mut looped = systick(rvr, cvr, csr);
                    let mut closed = systick(rvr, cvr, csr);
                    looped.account_cycles(cycles);
                    closed.catch_up_counters(cycles);
                    let state = format!("rvr {rvr:#x} cvr {cvr:#x} csr {csr} cycles {cycles}");
                    assert_eq!(closed.cycle_count, looped.cycle_count, "{state}");
                    assert_eq!(closed.dwt_cyccnt, looped.dwt_cyccnt, "{state}");
                    assert_eq!(closed.syst_cvr, looped.syst_cvr, "{state}");
                    assert_eq!(closed.syst_csr, looped.syst_csr, "{state}");
                    assert_eq!(
                        closed.exception_pending(Exception::SysTick),
                        looped.exception_pending(Exception::SysTick),
                        "{state}"
                    );
                }
            }
        }
    }
}

// Long runs of the loop would make the test slow, so these use a state where few zeros fall.
#[test]
fn the_closed_form_catch_up_gives_the_loops_answer_over_long_runs() {
    for (rvr, cvr, cycles) in [
        (0, 0, 1_000_000),
        (0, 1_000, 1_000_000),
        (0x00ff_ffff, 0, 1_000_000),
        (0x00ff_ffff, 1, 2_000_000),
    ] {
        let mut looped = systick(rvr, cvr, 3);
        let mut closed = systick(rvr, cvr, 3);
        looped.account_cycles(cycles);
        closed.catch_up_counters(cycles);
        let state = format!("rvr {rvr:#x} cvr {cvr:#x} cycles {cycles}");
        assert_eq!(closed.cycle_count, looped.cycle_count, "{state}");
        assert_eq!(closed.dwt_cyccnt, looped.dwt_cyccnt, "{state}");
        assert_eq!(closed.syst_cvr, looped.syst_cvr, "{state}");
        assert_eq!(closed.syst_csr, looped.syst_csr, "{state}");
        assert_eq!(
            closed.exception_pending(Exception::SysTick),
            looped.exception_pending(Exception::SysTick),
            "{state}"
        );
    }
}
