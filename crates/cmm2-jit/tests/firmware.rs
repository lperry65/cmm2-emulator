//! The real firmware: the interpreter against the stub JIT, with no differences. It needs
//! `CMM2_FIRMWARE`, as the core's real-firmware tests do:
//!
//! `CMM2_FIRMWARE=<path> cargo test -p cmm2-jit --release -- --ignored --nocapture`
//!
//! Three tests: the 50-million-instruction run with a whole-RAM comparison every 100,000
//! instructions, the short full-strength run that compares the whole of RAM at every block, and
//! the pair that shows where the throttle reports a planted RAM byte and where the strict
//! setting does.

use std::time::Instant;

use cmm2_core::oracle::{Config, Lockstep, Mutation};
use cmm2_core::{Cpu, Firmware, Irqs, Stop, cmm2_memory_with_rng_seed};
use cmm2_jit::Stub;

/// A byte of DTCM that the first few instructions do not touch, for the planted change.
const RAM_BYTE: u32 = 0x2000_0000;

/// How long the full-strength run is. One whole-RAM comparison costs about 0.8 ms here, so
/// this puts it near 80 s; it is the measured length, not a guess (see `docs/jit.md`).
const EVERY_BLOCK_INSTRUCTIONS: u64 = 100_000;

/// A board machine from the firmware, with the RNG seeded so that both sides read the same
/// values.
fn machine(firmware: &Firmware) -> Cpu {
    let irqs = Irqs::new();
    Cpu::new(firmware, cmm2_memory_with_rng_seed(&irqs, 1), irqs).unwrap()
}

/// The interpreter's machine and the JIT's, built from the same firmware, under `config`.
fn two_machines(firmware: &Firmware, config: Config) -> Lockstep<Stub> {
    Lockstep::new(machine(firmware), machine(firmware), Stub, config)
}

fn firmware() -> Firmware {
    let path = std::env::var("CMM2_FIRMWARE")
        .expect("CMM2_FIRMWARE must be set to the path of CMM2_MMBasic_7.00.00b5.bin");
    Firmware::load(path).unwrap()
}

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_and_the_stub_jit_agree_for_fifty_million_instructions() {
    let firmware = firmware();
    // The registers, the flags, the counters and the device log are compared after every
    // instruction; the whole of RAM every 100,000 blocks, which is 100,000 instructions here,
    // because a byte-for-byte comparison of 34.6 MB at every one is far too slow.
    let mut pair = two_machines(
        &firmware,
        Config {
            block: 1,
            ram_every: 100_000,
        },
    );
    let started = Instant::now();
    let report = pair.run(50_000_000).expect("no difference");
    let host_time = started.elapsed();
    println!(
        "50,000,000 instructions in {} blocks, {} cycles, {} device accesses, {:.1} s of host time",
        report.blocks,
        report.cycles,
        report.device_accesses,
        host_time.as_secs_f64(),
    );
    assert_eq!(report.instructions, 50_000_000);
    assert_eq!(report.stop, Stop::InstructionLimit);

    // The byte the harness compares is not a constant: the interpreter's own FP lazy stacking
    // sets CONTROL.FPCA during this boot, so a getter that dropped bit 2 would make a real
    // divergence read as equal. Counted on a separate core run the same way, in steps of a
    // thousand instructions, because taking an exception sets the bit false again and one
    // reading at the end could miss it.
    let mut counted = machine(&firmware);
    assert_eq!(
        counted.mask_state().control & 0b100,
        0,
        "a fresh core has no FP context"
    );
    let mut first_set = None;
    let mut steps_set = 0u32;
    while counted.instruction_count() < 50_000_000 {
        let before = counted.instruction_count();
        let stop = counted.run(1_000);
        assert_ne!(
            counted.instruction_count(),
            before,
            "the core stopped early: {stop:?}"
        );
        if counted.mask_state().control & 0b100 != 0 {
            steps_set += 1;
            first_set.get_or_insert(counted.instruction_count());
        }
    }
    println!(
        "CONTROL.FPCA was first read set after {} instructions, and was set at the end of \
         {steps_set} of the 50,000 steps of a thousand instructions",
        first_set.expect("CONTROL.FPCA was never read set: the compared byte is a constant")
    );
}

// The strict setting on the real firmware: the whole of RAM compared at every block boundary.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_and_the_stub_jit_agree_at_every_block_with_ram_compared_every_time() {
    let firmware = firmware();
    let mut pair = two_machines(
        &firmware,
        Config {
            block: 1,
            ram_every: 1,
        },
    );
    let started = Instant::now();
    let report = pair.run(EVERY_BLOCK_INSTRUCTIONS).expect("no difference");
    let host_time = started.elapsed();
    println!(
        "{} instructions in {} blocks with the whole of RAM compared every block, {} cycles, \
         {:.1} s of host time",
        report.instructions,
        report.blocks,
        report.cycles,
        host_time.as_secs_f64(),
    );
    assert_eq!(report.instructions, EVERY_BLOCK_INSTRUCTIONS);
    assert_eq!(report.stop, Stop::InstructionLimit);
}

// Where the throttle reports a planted RAM byte. With `ram_every` 1 the byte is named at the
// boundary after it changed; with `ram_every` 8 it is not seen at that boundary, and the run
// goes on until the next comparison. The end of every run compares the whole of RAM, so no run
// lets the byte through unseen: the throttle costs latency, not the check.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn a_planted_ram_byte_is_named_at_once_with_ram_every_one_and_later_with_the_throttle() {
    let firmware = firmware();
    let mut strict = two_machines(
        &firmware,
        Config {
            block: 1,
            ram_every: 1,
        },
    );
    strict.mutate_after_blocks(5, Mutation::Ram { addr: RAM_BYTE });
    let at_once = strict.run(20).unwrap_err();
    assert_eq!(at_once.at_instruction, 5);
    assert!(
        at_once.to_string().contains("RAM byte at 0x20000000"),
        "{at_once}"
    );

    let mut throttled = two_machines(
        &firmware,
        Config {
            block: 1,
            ram_every: 8,
        },
    );
    throttled.mutate_after_blocks(5, Mutation::Ram { addr: RAM_BYTE });
    let later = throttled.run(20).unwrap_err();
    assert_eq!(later.at_instruction, 8);
    assert!(
        later.to_string().contains("RAM byte at 0x20000000"),
        "{later}"
    );
    assert!(later.at_instruction > at_once.at_instruction);
    println!(
        "the planted byte was named at instruction {} with ram_every 1 and at {} with \
         ram_every 8",
        at_once.at_instruction, later.at_instruction
    );
}
