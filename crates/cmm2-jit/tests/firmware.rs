//! The real firmware: the interpreter against the JIT strategy, with no differences. The
//! tests need `CMM2_FIRMWARE` (7.00.00b5) or `CMM2_FIRMWARE_RC6` (7.00.00RC6), as the core's
//! real-firmware tests do:
//!
//! `CMM2_FIRMWARE=<path> CMM2_FIRMWARE_RC6=<path> \
//!     cargo test -p cmm2-jit --release --test firmware -- --ignored --nocapture`
//!
//! There are four kinds of run: the run of each image to the `>` prompt under the translating
//! strategy, the 50-million-instruction run with a whole-RAM comparison every
//! 100,000 blocks (100,000 instructions under the stub, which runs at block 1, and 3.2 million
//! under the translating strategy, which runs at block 32), the short full-strength run that
//! compares the whole of RAM at every block, and the pair that shows where the throttle reports
//! a planted RAM byte and where the strict setting does. Each kind runs under the stub, which
//! steps every instruction and is the baseline the other counts are measured against, and under
//! the translating strategy. The tests for the stub have `stub_jit` or `under_the_stub` in the
//! name, and the tests for the translating strategy have `under_the_jit`; no name has both.
//!
//! Every run of the JIT prints one line of what it did: how much of the run was native, how the
//! rest was handed to the interpreter, and how its host time divides.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cmm2_core::oracle::{Config, Lockstep, Mutation, Report};
use cmm2_core::{Cpu, ExecutionStrategy, Fault, Firmware, Irqs, Stop, cmm2_memory_with_rng_seed};
use cmm2_jit::{Counters, Jit, Stub};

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

fn firmware_rc6() -> Firmware {
    let path = std::env::var("CMM2_FIRMWARE_RC6")
        .expect("CMM2_FIRMWARE_RC6 must be set to the path of CMM2_MMBasic_7.00.00RC6.bin");
    Firmware::load(path).unwrap()
}

/// The strategy behind a handle, so that the run can read its counters afterwards.
struct Shared(Rc<RefCell<Jit>>);

impl ExecutionStrategy for Shared {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault> {
        self.0.borrow_mut().run_block(cpu, budget, stop_at)
    }
}

/// The interpreter's machine and the real strategy's, built from the same firmware under
/// `config`, and the strategy to read its counters from.
fn real_machines(
    firmware: &Firmware,
    config: Config,
    jit: Jit,
) -> (Lockstep<Shared>, Rc<RefCell<Jit>>) {
    let jit = Rc::new(RefCell::new(jit));
    let pair = Lockstep::new(
        machine(firmware),
        machine(firmware),
        Shared(jit.clone()),
        config,
    );
    (pair, jit)
}

/// Runs `instructions` under the real strategy with no difference, checks what must hold of
/// every such run, prints one line of what the strategy did, and returns the counters.
fn run_real(
    label: &str,
    firmware: &Firmware,
    config: Config,
    jit: Jit,
    instructions: u64,
) -> (Report, Counters) {
    let (mut pair, jit) = real_machines(firmware, config, jit);
    let started = Instant::now();
    let report = pair.run(instructions).expect("no difference");
    let host_time = started.elapsed();
    let counters = jit.borrow().counters();
    assert_eq!(report.instructions, instructions);
    assert_eq!(report.stop, Stop::InstructionLimit);
    assert_eq!(
        pair.interpreter().instruction_count(),
        pair.jit().instruction_count()
    );
    assert_eq!(counters.internal_errors, 0, "{counters:?}");
    assert_eq!(
        counters.native_instructions + counters.steps(),
        pair.jit().instruction_count(),
        "{counters:?}"
    );
    if cmm2_jit::available() {
        assert!(counters.native_blocks > 0, "{counters:?}");
        assert!(counters.translations > 0, "{counters:?}");
    }
    print_run(label, &report, &counters, host_time);
    (report, counters)
}

/// One line of what a run of the strategy did. The pool time and the emit time are the
/// strategy's own clocks, and the strategy runs only the JIT's machine; the host time covers
/// both machines and every comparison.
fn print_run(label: &str, report: &Report, counters: &Counters, host_time: Duration) {
    let share = |part: u64| 100.0 * part as f64 / report.instructions as f64;
    let micros = |time: Duration, per: u64| time.as_secs_f64() * 1e6 / per.max(1) as f64;
    let guard = &counters.guard;
    println!(
        "{label}: {} instructions in {} blocks, {} cycles, {} device accesses, {:.1} s of \
         host time; native {} instructions ({:.1}%) in {} native blocks; {} translations, {} \
         cache flushes, {} pool rotations, {} granule changes, {} blocks dropped; steps {} \
         (uncovered {}, bail {}, budget {}, stub {}, guard {}: stop_at {}, it_state {}, \
         interrupt {}, thumb_clear {}, handler_mode {}, systick {}, wake {}); pool time {:.3} \
         s ({:.2}% of host time, {:.2} us a translation), emit time {:.3} s ({:.2} us a \
         translation)",
        report.instructions,
        report.blocks,
        report.cycles,
        report.device_accesses,
        host_time.as_secs_f64(),
        counters.native_instructions,
        share(counters.native_instructions),
        counters.native_blocks,
        counters.translations,
        counters.cache_flushes,
        counters.pool_rotations,
        counters.granule_changes,
        counters.blocks_dropped,
        counters.steps(),
        counters.steps_uncovered,
        counters.steps_bail,
        counters.steps_budget,
        counters.steps_stub,
        guard.total(),
        guard.stop_at,
        guard.it_state,
        guard.interrupt,
        guard.thumb_clear,
        guard.handler_mode,
        guard.systick,
        guard.wake,
        counters.pool_time.as_secs_f64(),
        100.0 * counters.pool_time.as_secs_f64() / host_time.as_secs_f64(),
        micros(counters.pool_time, counters.translations),
        counters.emit_time.as_secs_f64(),
        micros(counters.emit_time, counters.translations),
    );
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
fn a_planted_ram_byte_is_named_at_once_and_later_with_the_throttle_under_the_stub() {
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

// ---------------------------------------------------------------------------------------------
// The translating strategy, on both images.
// ---------------------------------------------------------------------------------------------

/// The 50-million-instruction boot run at the block size a translated block is built for: the
/// registers, the flags, the counters and the device log are compared at every block, and the
/// whole of RAM every 100,000 blocks, which is 3.2 million instructions here.
const FIFTY_MILLION: Config = Config {
    block: 32,
    ram_every: 100_000,
};

/// The pool of the 50-million runs. At the usual size such a run rotates a handful of times at
/// most; at this one it rotates often enough to exercise rotation on the real firmware.
const SMALL_POOL: usize = 256 * 1024;

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_b5_under_the_jit_agrees_for_fifty_million_instructions() {
    let (_, counters) = run_real(
        "b5 under the JIT, block 32, RAM every 100,000 blocks",
        &firmware(),
        FIFTY_MILLION,
        Jit::with_pool_bytes(SMALL_POOL),
        50_000_000,
    );
    // A boot that runs 50 million instructions rotates the pool and flushes the cache many
    // times: both are exercised on the real firmware, not only by the pool-pressure test.
    if cmm2_jit::available() {
        assert!(counters.pool_rotations > 0, "{counters:?}");
        assert!(counters.cache_flushes > 0, "{counters:?}");
    }
}

#[test]
#[ignore = "needs the RC6 firmware: CMM2_FIRMWARE_RC6=<path> cargo test --release -- --ignored"]
fn real_firmware_rc6_under_the_jit_agrees_for_fifty_million_instructions() {
    let (_, counters) = run_real(
        "RC6 under the JIT, block 32, RAM every 100,000 blocks",
        &firmware_rc6(),
        FIFTY_MILLION,
        Jit::with_pool_bytes(SMALL_POOL),
        50_000_000,
    );
    if cmm2_jit::available() {
        assert!(counters.pool_rotations > 0, "{counters:?}");
        assert!(counters.cache_flushes > 0, "{counters:?}");
    }
}

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_b5_under_the_jit_agrees_at_every_block_of_32_with_ram_compared_every_time() {
    run_real(
        "b5 under the JIT, block 32, whole of RAM every block",
        &firmware(),
        Config {
            block: 32,
            ram_every: 1,
        },
        Jit::new(),
        EVERY_BLOCK_INSTRUCTIONS,
    );
}

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_b5_under_the_jit_agrees_at_every_instruction_with_ram_compared_every_time() {
    // At block 1 the budget is one instruction, so only a translated block of one instruction
    // runs natively. Every other instruction is a step: either one the translator does not cover
    // yet, or the start of a translated block that is longer than the budget.
    run_real(
        "b5 under the JIT, block 1, whole of RAM every block",
        &firmware(),
        Config {
            block: 1,
            ram_every: 1,
        },
        Jit::new(),
        EVERY_BLOCK_INSTRUCTIONS,
    );
}

#[test]
#[ignore = "needs the RC6 firmware: CMM2_FIRMWARE_RC6=<path> cargo test --release -- --ignored"]
fn real_firmware_rc6_under_the_jit_agrees_at_every_block_of_32_with_ram_compared_every_time() {
    run_real(
        "RC6 under the JIT, block 32, whole of RAM every block",
        &firmware_rc6(),
        Config {
            block: 32,
            ram_every: 1,
        },
        Jit::new(),
        EVERY_BLOCK_INSTRUCTIONS,
    );
}

// The planted byte under the real strategy. At a block of one instruction the byte is named at
// the same instruction as under the stub; at a block of 32 it is named at the boundary after the
// fifth block, which is instruction 160.
#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn a_planted_ram_byte_is_named_at_once_and_later_with_the_throttle_under_the_jit() {
    let firmware = firmware();
    let plant = |block: u64, ram_every: u64| -> (u64, u64) {
        let (mut pair, jit) = real_machines(&firmware, Config { block, ram_every }, Jit::new());
        pair.mutate_after_blocks(5, Mutation::Ram { addr: RAM_BYTE });
        let difference = pair.run(1_000).unwrap_err();
        assert!(
            difference.to_string().contains("RAM byte at 0x20000000"),
            "{difference}"
        );
        let counters = jit.borrow().counters();
        assert_eq!(counters.internal_errors, 0);
        (difference.at_instruction, counters.native_blocks)
    };
    // Block 1: after five blocks, which are five instructions.
    let (strict, _) = plant(1, 1);
    let (throttled, _) = plant(1, 8);
    assert_eq!(strict, 5);
    assert_eq!(throttled, 8);
    // Block 32: five blocks are 160 instructions, and the throttle names the byte at the eighth
    // boundary, 256 instructions in.
    let (strict_wide, native_strict) = plant(32, 1);
    let (throttled_wide, native_throttled) = plant(32, 8);
    if cmm2_jit::available() {
        assert!(native_strict > 0 && native_throttled > 0);
    }
    assert_eq!(strict_wide, 160);
    assert_eq!(throttled_wide, 256);
    println!(
        "under the JIT the planted byte was named at instruction {strict} with ram_every 1 and \
         {throttled} with ram_every 8 at block 1, and at {strict_wide} and {throttled_wide} at \
         block 32"
    );
}

// ---------------------------------------------------------------------------------------------
// To the prompt, on both images.
// ---------------------------------------------------------------------------------------------

/// What the first boot of a new machine asks, and what is typed at it. The firmware then resets
/// and boots to the prompt.
const SETUP_ANSWERS: [(&str, &[u8]); 3] = [
    ("Keyboard type", b"1"),
    ("HH:MM:SS", b"12:00:00\r"),
    ("DD/MM/YY", b"12/11/26\r"),
];

/// The console is read, and typed at, every this many instructions.
const SLICE: u64 = 1_000_000;

/// How long the boot may take before the run is given up.
const PROMPT_LIMIT: u64 = 700_000_000;

/// The whole of RAM is compared every this many blocks of 32 instructions, and at the end of
/// every slice: it makes each run take about a minute.
const TO_PROMPT_RAM_EVERY: u64 = 1_000;

/// Boots `firmware` to the `>` prompt, answering the setup questions on both machines, with no
/// difference and the same console text on both.
fn run_to_prompt(label: &str, firmware: &Firmware) {
    let config = Config {
        block: 32,
        ram_every: TO_PROMPT_RAM_EVERY,
    };
    let (mut pair, jit) = real_machines(firmware, config, Jit::new());
    let consoles = [
        pair.interpreter().memory().console(),
        pair.jit().memory().console(),
    ];
    let started = Instant::now();
    let (mut answered, mut resets, mut text) = (0, 0, String::new());
    let report = loop {
        let report = pair.run(SLICE).expect("no difference");
        assert_eq!(report.stop, Stop::InstructionLimit);
        let output = consoles[0].take_output();
        assert_eq!(output, consoles[1].take_output(), "the console text");
        text.push_str(&String::from_utf8_lossy(&output));
        if pair.jit().resets() != resets {
            resets = pair.jit().resets();
            text.clear();
        }
        if let Some((question, keys)) = SETUP_ANSWERS.get(answered)
            && text.contains(question)
        {
            consoles.iter().for_each(|console| console.push_input(keys));
            answered += 1;
            text.clear();
        }
        if resets > 0 && text.contains("\r\n> ") {
            break report;
        }
        assert!(
            pair.jit().instruction_count() < PROMPT_LIMIT,
            "no prompt: {text:?}"
        );
    };
    let host_time = started.elapsed();
    assert_eq!(answered, SETUP_ANSWERS.len());
    let counters = jit.borrow().counters();
    let instructions = pair.jit().instruction_count();
    assert_eq!(pair.interpreter().instruction_count(), instructions);
    assert_eq!(counters.internal_errors, 0, "{counters:?}");
    assert_eq!(
        counters.native_instructions + counters.steps(),
        instructions,
        "{counters:?}"
    );
    if cmm2_jit::available() {
        // Only a rotation of the pool drops the whole cache here, once each: the boot writes its
        // settings to flash granules that hold no code, and a refusal of memory would flush once
        // as well, and must not have happened. The written granules that drop blocks are
        // satisfied by the RAM alone.
        assert_eq!(counters.steps_stub, 0, "{counters:?}");
        assert_eq!(
            counters.cache_flushes, counters.pool_rotations,
            "{counters:?}"
        );
        assert!(counters.granule_changes > 0, "{counters:?}");
        assert!(counters.blocks_dropped > 0, "{counters:?}");
    }
    let report = Report {
        instructions,
        ..report
    };
    print_run(label, &report, &counters, host_time);
}

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_b5_under_the_jit_agrees_to_the_prompt() {
    run_to_prompt("b5 under the JIT to the prompt", &firmware());
}

#[test]
#[ignore = "needs the RC6 firmware: CMM2_FIRMWARE_RC6=<path> cargo test --release -- --ignored"]
fn real_firmware_rc6_under_the_jit_agrees_to_the_prompt() {
    run_to_prompt("RC6 under the JIT to the prompt", &firmware_rc6());
}
