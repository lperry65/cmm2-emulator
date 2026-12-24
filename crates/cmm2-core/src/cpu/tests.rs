use super::*;
use crate::ds3231::STATE_SIZE;
use crate::{
    AccessKind, B5, FLASH_BASE, Firmware, GRANULE_BYTES, PeripheralAccess, RC6, Svd, UnmappedAccess,
};
use crate::{Console, FLASH_REGS_BASE, FLASH_REGS_SIZE, FlashController, cmm2_memory};
use crate::{Ds3231Slot, SdSlot, TIM16_BASE, TIMER_SIZE, Timer};
use crate::{GPIO_PORT_SIZE, Gpio, RCC_BASE, RCC_SIZE, RTC_BASE, RTC_SIZE, Rcc, Rtc};
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

const CODE: u32 = FLASH_BASE + 0x100;
// These numbers repeat the profile table's on purpose: the ignored real-firmware tests check the
// table's against the real images, and these check that the code does what the table says.
// The start of the user flash on b5, after the 32-byte block that it keeps in its own image.
const USER_FLASH_BASE: u32 = 0x0812_0000;
const BLOCK: usize = 32;
// The flash part of the saved state of b5, and its sizes with the clock and the DS3231 after.
const FLASH_PART: usize = 917_536;
const PERSISTENT_SIZE: usize = FLASH_PART + 8;
const WITH_DS3231_SIZE: usize = PERSISTENT_SIZE + STATE_SIZE;
const VERSION_1_SIZE: usize = PERSISTENT_SIZE + 8;
const SP: u32 = 0x2000_8000;

// Thumb code assembled with binutils, as halfwords.
const ARITH: [u16; 3] = [0x2005, 0x3002, 0xE7FE]; // movs r0,#5; adds r0,#2; b .
// movs r0,#0xff; adds r0,#1; b . — the value wraps the byte to 0x100 and no flag is set:
// C is the carry out of bit 31, and 255+1 does not reach it. The test below uses it for
// value transport; the four flags have their own transport tests.
const CARRY: [u16; 3] = [0x20FF, 0x3001, 0xE7FE];
const SPIN: [u16; 2] = [0x3401, 0xE7FD]; // adds r4,#1; b .-2
// Stores 0xCAFEF00D to AXI SRAM, SDRAM and DTCM, then loads it back from DTCM into r4.
const STORES: [u16; 12] = [
    0xF04F, 0x5110, 0xF04F, 0x4250, 0xF04F, 0x5300, 0x4802, 0x6008, 0x6010, 0x6018, 0x681C, 0xE7FE,
];
const STORES_POOL: [u16; 2] = [0xF00D, 0xCAFE];
// movs r0,#1; str r0,[0x6000_0000] (the str is at +6)
const UNMAPPED: [u16; 5] = [0xF04F, 0x41C0, 0x2001, 0x6008, 0xE7FE];
// Writes 42 to 0x5802_4400 (at +4), then reads it back (at +6).
const PERIPHERAL: [u16; 8] = [
    0x4902, 0x202A, 0x6008, 0x680A, 0xE7FE, 0x0000, 0x4400, 0x5802,
];
// Enables IRQ 5 in the NVIC, then counts in r4.
const ENABLE_AND_COUNT: [u16; 8] = [
    0x4902, 0x2020, 0x6008, 0xB662, 0x3401, 0xE7FD, 0xE100, 0xE000,
];
// Adds one to the word at 0x2400_0000 and returns.
const COUNT_IN_AXI: [u16; 6] = [0xF04F, 0x5110, 0x6808, 0x3001, 0x6008, 0x4770];
const UNDEFINED: [u16; 1] = [0xDE00]; // udf #0
// movs r0,#1; movs r1,#2; movs r2,#3; b .
const THREE: [u16; 4] = [0x2001, 0x2102, 0x2203, 0xE7FE];
// ldr r0,[pc,#4]; bx r0 into 0xE000_0000, which the core cannot fetch from.
const JUMP_TO_NOWHERE: [u16; 6] = [0x4801, 0x4700, 0xE7FE, 0x0000, 0x0001, 0xE000];

/// A vector table (initial SP, reset into `code`, then `handlers` as (irq, offset into
/// `code`)) followed by the code at `CODE`.
fn image(code: &[u16], handlers: &[(usize, u32)]) -> Firmware {
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    for &(irq, offset) in handlers {
        words[16 + irq] = (CODE + offset) | 1;
    }
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(code.iter().flat_map(|h| h.to_le_bytes()));
    Firmware::from_bytes(bytes).unwrap().with_profile(&B5)
}

fn cpu(code: &[u16]) -> Cpu {
    Cpu::new(&image(code, &[]), MemoryMap::new(), Irqs::new()).unwrap()
}

#[test]
fn starts_at_the_reset_handler() {
    let mut cpu = cpu(&ARITH);
    assert_eq!(cpu.pc(), CODE);
    assert_eq!(cpu.sp(), SP);
    assert_eq!(cpu.instruction_count(), 0);
}

#[test]
fn steps_execute_instructions() {
    let mut cpu = cpu(&ARITH);
    assert!(cpu.step().is_none());
    assert!(cpu.step().is_none());
    assert_eq!(cpu.reg(0), 7);
    assert_eq!(cpu.instruction_count(), 2);
    assert_eq!(cpu.pc(), CODE + 4);
    assert!(cpu.cycle_count() >= 2);
}

#[test]
fn run_stops_at_the_instruction_limit() {
    let mut cpu = cpu(&ARITH);
    cpu.run(2);
    assert!(matches!(cpu.run(10), Stop::InstructionLimit));
    assert_eq!(cpu.instruction_count(), 12);
}

// The seam: every instruction the run loop executes goes through a strategy, and the
// interpreter is the strategy `run` uses.
struct Counting {
    calls: u64,
}

impl ExecutionStrategy for Counting {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        self.calls += 1;
        cpu.step()
    }
}

// Records what the loop hands each block. A native block that ran past the remaining budget
// or `stop_at` would move a harness comparison point, so the loop must pass both in.
struct Recorder {
    blocks: Vec<(u64, Option<u32>)>,
}

impl ExecutionStrategy for Recorder {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault> {
        self.blocks.push((budget, stop_at));
        cpu.step()
    }
}

#[test]
fn the_run_loop_hands_each_block_the_remaining_budget() {
    let mut cpu = cpu(&THREE);
    let mut recorder = Recorder { blocks: Vec::new() };
    assert_eq!(
        cpu.run_until_with(5, None, &mut recorder),
        Stop::InstructionLimit
    );
    let budgets: Vec<u64> = recorder.blocks.iter().map(|(budget, _)| *budget).collect();
    assert_eq!(budgets, [5, 4, 3, 2, 1]);
    assert!(
        recorder.blocks.iter().all(|(_, stop_at)| stop_at.is_none()),
        "{:?}",
        recorder.blocks
    );
}

#[test]
fn the_run_loop_hands_each_block_the_stop_address() {
    let mut cpu = cpu(&THREE);
    let mut recorder = Recorder { blocks: Vec::new() };
    assert_eq!(
        cpu.run_until_with(100, Some(CODE + 4), &mut recorder),
        Stop::Address(CODE + 4)
    );
    // The loop still checks the address between blocks, so the block that would run at the
    // address is never asked for, and every block is handed the address to stop at.
    assert_eq!(
        recorder.blocks,
        [(100, Some(CODE + 4)), (99, Some(CODE + 4))]
    );
}

// The default run must keep the interpreter's own figures, not merely agree with another run of
// the same code: these are the values `run` gave at fdfd48f, before the seam.
#[test]
fn the_interpreter_strategy_gives_the_same_run_as_the_default() {
    let mut default = cpu(&THREE);
    assert_eq!(default.run(7), Stop::InstructionLimit);
    let mut seamed = cpu(&THREE);
    assert_eq!(
        seamed.run_until_with(7, None, &mut Interpreter),
        Stop::InstructionLimit
    );
    for machine in [&mut default, &mut seamed] {
        assert_eq!(machine.instruction_count(), 7);
        assert_eq!(machine.cycle_count(), 15);
        assert_eq!(machine.pc(), 0x0800_0106);
        assert_eq!(machine.reg(0), 1);
        assert_eq!(machine.reg(1), 2);
        assert_eq!(machine.reg(2), 3);
        assert_eq!(machine.reg(13), 0x2000_8000);
        assert_eq!(machine.reg(15), 0x0800_010a);
        for n in [3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 14] {
            assert_eq!(machine.reg(n), 0, "r{n}");
        }
    }
}

#[test]
fn the_run_loop_asks_the_strategy_for_each_block() {
    let mut cpu = cpu(&THREE);
    let mut counting = Counting { calls: 0 };
    cpu.run_until_with(5, None, &mut counting);
    assert_eq!(counting.calls, 5);
    assert_eq!(cpu.instruction_count(), 5);
    assert_eq!(cpu.reg(0), 1);
}

#[test]
fn loads_and_stores_reach_the_machine() {
    let code: Vec<u16> = [&STORES[..], &STORES_POOL[..]].concat();
    let mut cpu = cpu(&code);
    cpu.run(20);
    assert_eq!(cpu.memory().read32(0x2400_0000), 0xCAFE_F00D);
    assert_eq!(cpu.memory().read32(0xD000_0000), 0xCAFE_F00D);
    assert_eq!(cpu.reg(4), 0xCAFE_F00D);
    assert!(cpu.memory().take_unmapped().is_empty());
}

#[test]
fn unmapped_access_records_the_pc() {
    let mut cpu = cpu(&UNMAPPED);
    cpu.run(10);
    assert_eq!(
        cpu.memory().take_unmapped(),
        [UnmappedAccess {
            addr: 0x6000_0000,
            size: 4,
            kind: AccessKind::Write(1),
            pc: CODE + 6,
        }]
    );
}

#[test]
fn peripheral_trace_records_the_pc() {
    let mut memory = MemoryMap::new();
    memory.map_unmodelled_peripherals().unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = log.clone();
    memory.set_peripheral_trace(Some(Box::new(move |a| sink.borrow_mut().push(*a))));
    let mut cpu = Cpu::new(&image(&PERIPHERAL, &[]), memory, Irqs::new()).unwrap();
    cpu.run(10);
    let access = |write, pc| PeripheralAccess {
        addr: 0x5802_4400,
        size: 4,
        write,
        value: 42,
        pc,
    };
    assert_eq!(
        log.borrow()[..2],
        [access(true, CODE + 4), access(false, CODE + 6)]
    );
    assert!(Svd::stm32h743().lookup(0x5802_4400).is_some());
}

fn with_handler(main: &[u16]) -> Cpu {
    let handler = 2 * main.len() as u32;
    let code: Vec<u16> = [main, &COUNT_IN_AXI[..]].concat();
    Cpu::new(
        &image(&code, &[(5, handler)]),
        MemoryMap::new(),
        Irqs::new(),
    )
    .unwrap()
}

#[test]
fn raised_interrupt_runs_its_handler_once() {
    let mut cpu = with_handler(&ENABLE_AND_COUNT);
    cpu.run(20);
    let before = cpu.reg(4);
    cpu.irqs().raise(5);
    cpu.run(50);
    assert_eq!(cpu.memory().read32(0x2400_0000), 1);
    assert!(cpu.reg(4) > before);
    let after = cpu.reg(4);
    cpu.run(20);
    assert!(cpu.reg(4) > after);
}

/// Enables IRQ 5, then `cmp r2,r2` (Z set), `ite eq`, `movs r4,#1`, `movs r5,#2`. The
/// handler sets r6 unconditionally and returns (r3 would be
/// restored from the frame).
fn it_block_cpu() -> Cpu {
    let mut code = assemble(
        &[
            Load(0, 0),
            Raw(0x2120), // movs r1,#0x20
            Raw(0x6001), // str r1,[r0]
            Raw(0xB662), // cpsie i
            Raw(0x4292), // cmp r2,r2
            Raw(0xBF0C), // ite eq
            Raw(0x2401), // moveq r4,#1
            Raw(0x2502), // movne r5,#2
            Raw(SPIN_HERE),
        ],
        &[0xE000_E100],
    );
    let handler = 2 * code.len() as u32;
    code.extend([0x2607, 0x4770]); // movs r6,#7; bx lr
    Cpu::new(
        &image(&code, &[(5, handler)]),
        MemoryMap::new(),
        Irqs::new(),
    )
    .unwrap()
}

/// Steps `before` instructions, raises the interrupt and runs on to the end. The line is
/// pended after the next step and taken at the end of the one after it.
fn run_it_block_with_interrupt_raised_after(before: usize) -> Cpu {
    let mut cpu = it_block_cpu();
    for _ in 0..before {
        cpu.step();
    }
    cpu.irqs().raise(5);
    for _ in 0..14 {
        cpu.step();
    }
    cpu
}

#[test]
fn interrupt_right_after_ite_leaves_the_it_block_intact() {
    // Raised before cmp, so it is taken at the end of ite
    let mut cpu = run_it_block_with_interrupt_raised_after(4);
    assert_eq!(cpu.reg(6), 7);
    assert_eq!(cpu.reg(4), 1);
    assert_eq!(cpu.reg(5), 0);
    assert_eq!(cpu.pc(), CODE + 16);
}

#[test]
fn interrupt_inside_the_it_block_leaves_the_it_block_intact() {
    // Raised before ite, so it is taken at the end of the first instruction of the block
    let mut cpu = run_it_block_with_interrupt_raised_after(5);
    assert_eq!(cpu.reg(6), 7);
    assert_eq!(cpu.reg(4), 1);
    assert_eq!(cpu.reg(5), 0);
    assert_eq!(cpu.pc(), CODE + 16);
}

#[test]
fn interrupt_that_is_not_enabled_stays_pending() {
    let mut cpu = with_handler(&SPIN);
    cpu.irqs().raise(5);
    cpu.run(50);
    assert_eq!(cpu.memory().read32(0x2400_0000), 0);
}

#[test]
fn undefined_instruction_stops_the_run() {
    let mut cpu = cpu(&UNDEFINED);
    let Stop::Fault(fault) = cpu.run(10) else {
        panic!("expected a fault");
    };
    assert_eq!(fault.pc, CODE);
    // No fault handlers are set up, so the usage fault escalates to a hard fault.
    assert!(fault.description.contains("UndefInstr"));
    assert!(fault.description.contains("HardFault"));
}

#[test]
fn run_until_stops_before_the_instruction_at_the_address() {
    let mut cpu = cpu(&THREE);
    assert_eq!(cpu.run_until(100, Some(CODE + 4)), Stop::Address(CODE + 4));
    assert_eq!(cpu.instruction_count(), 2);
    assert_eq!(cpu.reg(0), 1);
    assert_eq!(cpu.reg(1), 2);
    assert_eq!(cpu.reg(2), 0);
}

#[test]
fn run_until_ignores_the_thumb_bit_of_the_address() {
    let mut cpu = cpu(&THREE);
    assert_eq!(
        cpu.run_until(100, Some((CODE + 4) | 1)),
        Stop::Address(CODE + 4)
    );
    assert_eq!(cpu.instruction_count(), 2);
}

#[test]
fn run_until_an_address_never_reached_hits_the_limit() {
    let mut cpu = cpu(&THREE);
    assert_eq!(cpu.run_until(10, Some(CODE + 0x80)), Stop::InstructionLimit);
    assert_eq!(cpu.instruction_count(), 10);
}

#[test]
fn run_until_at_the_address_already_runs_nothing() {
    let mut cpu = cpu(&THREE);
    cpu.run_until(100, Some(CODE + 4));
    assert_eq!(cpu.run_until(100, Some(CODE + 4)), Stop::Address(CODE + 4));
    assert_eq!(cpu.instruction_count(), 2);
}

#[test]
fn run_traced_reports_each_instruction_before_it_runs() {
    let mut cpu = cpu(&THREE);
    let mut seen = Vec::new();
    let stop = cpu.run_traced(4, None, |pc, text| seen.push((pc, text.to_string())));
    assert_eq!(stop, Stop::InstructionLimit);
    let pcs: Vec<u32> = seen.iter().map(|(pc, _)| *pc).collect();
    assert_eq!(pcs, [CODE, CODE + 2, CODE + 4, CODE + 6]);
    assert!(seen.iter().all(|(_, text)| !text.is_empty()));
    assert_eq!(seen[0].1, "mov r0, #1");
    assert_eq!(seen.len() as u64, cpu.instruction_count());
}

#[test]
fn run_traced_stops_at_the_address_without_tracing_it() {
    let mut cpu = cpu(&THREE);
    let mut pcs = Vec::new();
    let stop = cpu.run_traced(100, Some(CODE + 4), |pc, _| pcs.push(pc));
    assert_eq!(stop, Stop::Address(CODE + 4));
    assert_eq!(pcs, [CODE, CODE + 2]);
}

#[test]
fn run_traced_includes_the_interrupt_handler() {
    let mut cpu = with_handler(&ENABLE_AND_COUNT);
    cpu.run(20);
    cpu.irqs().raise(5);
    let handler = CODE + 2 * ENABLE_AND_COUNT.len() as u32;
    let mut pcs = Vec::new();
    cpu.run_traced(50, None, |pc, _| pcs.push(pc));
    assert!(pcs.contains(&handler), "{pcs:x?}");
    assert!(pcs.contains(&(handler + 10)), "{pcs:x?}");
    assert_eq!(pcs.len(), 50);
}

#[test]
// zmu prints no "s" on the flag-setting forms, so this is `mov` for a `movs`.
fn describe_next_reads_the_instruction_at_the_pc() {
    let mut cpu = cpu(&THREE);
    assert_eq!(cpu.describe_next(), "mov r0, #1");
    cpu.step();
    assert_eq!(cpu.describe_next(), "mov r1, #2");
}

#[test]
fn describe_next_names_an_undefined_instruction() {
    let mut cpu = cpu(&UNDEFINED);
    assert!(cpu.describe_next().contains("udf"));
}

#[test]
fn describe_next_survives_a_fetch_fault() {
    let mut cpu = cpu(&JUMP_TO_NOWHERE);
    cpu.run(2);
    assert_eq!(cpu.pc(), 0xE000_0000);
    assert_eq!(cpu.describe_next(), "fetch fault");
}

#[test]
fn new_keeps_the_callers_unmapped_log() {
    let mut memory = MemoryMap::new();
    memory.read32(0x6000_0000);
    let cpu = Cpu::new(&image(&ARITH, &[]), memory, Irqs::new()).unwrap();
    assert_eq!(
        cpu.memory().take_unmapped(),
        [UnmappedAccess {
            addr: 0x6000_0000,
            size: 4,
            kind: AccessKind::Read,
            pc: 0,
        }]
    );
}

#[test]
fn read32_reads_flash_dtcm_and_the_machine() {
    let code: Vec<u16> = [&STORES[..], &STORES_POOL[..]].concat();
    let mut cpu = cpu(&code);
    cpu.run(20);
    assert_eq!(cpu.read32(FLASH_BASE), SP);
    assert_eq!(cpu.read32(0x2000_0000), 0xCAFE_F00D);
    assert_eq!(cpu.read32(0x2400_0000), 0xCAFE_F00D);
}

/// A machine with the clock mapped, as the persistent state includes it.
fn board(code: &[u16]) -> Cpu {
    Cpu::new(&image(code, &[]), cmm2_memory(&Irqs::new()), Irqs::new()).unwrap()
}

fn set_clock(cpu: &mut Cpu, tr: u32, dr: u32) {
    cpu.memory().rtc().set_calendar([tr, dr]);
}

#[test]
fn the_persistent_state_is_the_end_of_the_flash_and_the_clock() {
    let mut cpu = board(&THREE);
    let state = cpu.persistent().unwrap();
    assert_eq!(state.len(), PERSISTENT_SIZE);
    assert_eq!(PERSISTENT_SIZE, 0xE_0028);
    assert_eq!(WITH_DS3231_SIZE, 0xE_0032);
    assert_eq!(VERSION_1_SIZE, 0xE_0030);
    // The image's own bytes (the synthetic image has none there) and the user flash, erased.
    assert!(state[..FLASH_PART].iter().all(|&byte| byte == 0xFF));
    // The clock's reset values: 00:00:00 on Monday 01/01/00. Nothing of the DS3231's, which
    // is as it was made.
    assert_eq!(state[FLASH_PART..], [0, 0, 0, 0, 0x01, 0x21, 0, 0]);
}

#[test]
fn loaded_state_reads_back_and_leaves_the_firmware_alone() {
    let mut cpu = board(&THREE);
    let mut state = vec![0xFF; PERSISTENT_SIZE];
    state[BLOCK..BLOCK + 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    let last = FLASH_PART - 4;
    state[last..FLASH_PART].copy_from_slice(&0xCAFE_F00Du32.to_le_bytes());
    state[FLASH_PART..FLASH_PART + 4].copy_from_slice(&0x12_00_00u32.to_le_bytes());
    state[FLASH_PART + 4..].copy_from_slice(&0x26_91_12u32.to_le_bytes());

    cpu.load_persistent(&state).unwrap();

    assert_eq!(cpu.read32(USER_FLASH_BASE), 0x1234_5678);
    assert_eq!(cpu.read32(0x0820_0000 - 4), 0xCAFE_F00D);
    assert_eq!(cpu.persistent().unwrap(), state);
    assert_eq!(cpu.read32(FLASH_BASE), SP);
    assert_eq!(cpu.read32(USER_FLASH_BASE - 4), 0xFFFF_FFFF);
}

#[test]
fn flash_the_guest_wrote_is_saved() {
    let code = [boot_program(1), COUNT_IN_AXI.to_vec()].concat();
    let mut cpu = Cpu::new(&image(&code, &[]), cmm2_memory(&Irqs::new()), Irqs::new()).unwrap();
    cpu.run(100);
    let state = cpu.persistent().unwrap();
    let at = (FLASH_WORD - USER_FLASH_BASE) as usize + BLOCK;
    assert_eq!(state[at..at + 4], 1u32.to_le_bytes());
}

#[test]
fn the_clock_is_saved_and_carries_on_in_a_new_machine() {
    let mut first = board(&THREE);
    set_clock(&mut first, 0x12_30_45, 0x26_91_12);
    let state = first.persistent().unwrap();
    assert_eq!(
        state[FLASH_PART..FLASH_PART + 4],
        0x12_30_45u32.to_le_bytes()
    );
    assert_eq!(
        state[FLASH_PART + 4..FLASH_PART + 8],
        0x26_91_12u32.to_le_bytes()
    );

    let mut second = board(&THREE);
    second.load_persistent(&state).unwrap();
    assert_eq!(second.persistent().unwrap(), state);
}

#[test]
fn the_ds3231_is_saved_after_the_clock_once_it_is_set_and_carries_on_in_a_new_machine() {
    let mut first = board(&THREE);
    first
        .memory()
        .ds3231()
        .set_offset_millis(Some(-86_400_000 * 3 - 7))
        .unwrap();
    let state = first.persistent().unwrap();
    assert_eq!(state.len(), WITH_DS3231_SIZE);
    let ds3231 = &state[PERSISTENT_SIZE..];
    assert_eq!(ds3231[..8], (-86_400_000i64 * 3 - 7).to_le_bytes());
    // Time set, and the status as the chip powers up.
    assert_eq!(ds3231[8..], [1, 0x88]);

    let mut second = board(&THREE);
    second.load_persistent(&state).unwrap();
    assert_eq!(
        second.memory().ds3231().offset_millis(),
        Some(-86_400_000 * 3 - 7)
    );
    assert_eq!(second.persistent().unwrap(), state);
}

#[test]
fn a_ds3231_with_its_time_never_set_but_its_status_cleared_is_saved_and_loaded() {
    let mut first = board(&THREE);
    let mut saved = [0; STATE_SIZE];
    saved[9] = 0x08;
    first.memory().ds3231().load(saved).unwrap();
    let state = first.persistent().unwrap();
    assert_eq!(state[PERSISTENT_SIZE + 8..], [0, 0x08]);

    let mut second = board(&THREE);
    second.memory().ds3231().set_offset_millis(Some(5)).unwrap();
    second.load_persistent(&state).unwrap();
    assert_eq!(second.memory().ds3231().offset_millis(), None);
    assert_eq!(second.persistent().unwrap(), state);
}

#[test]
fn state_saved_before_the_ds3231_was_modelled_loads_and_leaves_it_as_it_was_made() {
    let mut cpu = board(&THREE);
    cpu.memory()
        .ds3231()
        .set_offset_millis(Some(99_000))
        .unwrap();
    let mut old = vec![0xFF; PERSISTENT_SIZE];
    old[BLOCK..BLOCK + 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    old[FLASH_PART..FLASH_PART + 4].copy_from_slice(&0x12_00_00u32.to_le_bytes());
    old[FLASH_PART + 4..].copy_from_slice(&0x26_91_12u32.to_le_bytes());

    cpu.load_persistent(&old).unwrap();

    assert_eq!(cpu.memory().ds3231().offset_millis(), None);
    assert_eq!(cpu.read32(USER_FLASH_BASE), 0x1234_5678);
    // Saved again it is the same bytes: the DS3231's state is added only once it is not as made.
    assert_eq!(cpu.persistent().unwrap(), old);
}

#[test]
fn state_saved_by_the_first_version_with_a_ds3231_is_converted() {
    let mut cpu = board(&THREE);
    let mut v1 = vec![0xFF; VERSION_1_SIZE];
    v1[FLASH_PART..FLASH_PART + 8].fill(0);
    v1[PERSISTENT_SIZE..].copy_from_slice(&(-3600i64).to_le_bytes());

    cpu.load_persistent(&v1).unwrap();

    // The host's clock was UTC (the default FixedClock): seconds on, as milliseconds.
    assert_eq!(cpu.memory().ds3231().offset_millis(), Some(-3_600_000));
    v1[PERSISTENT_SIZE..].fill(0);
    cpu.load_persistent(&v1).unwrap();
    assert_eq!(cpu.memory().ds3231().offset_millis(), None);
    assert_eq!(cpu.persistent().unwrap().len(), PERSISTENT_SIZE);
}

#[test]
fn a_saved_offset_that_is_too_far_away_is_refused_and_nothing_is_loaded() {
    let mut cpu = board(&THREE);
    let mut state = vec![0xFF; WITH_DS3231_SIZE];
    state[FLASH_PART..PERSISTENT_SIZE].fill(0);
    state[PERSISTENT_SIZE..PERSISTENT_SIZE + 8].copy_from_slice(&i64::MAX.to_le_bytes());
    state[PERSISTENT_SIZE + 8] = 1;
    state[BLOCK..BLOCK + 4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    let error = cpu.load_persistent(&state).unwrap_err();
    assert_eq!(
        error,
        PersistentError::Offset(OffsetError { millis: i64::MAX })
    );
    assert_eq!(cpu.read32(USER_FLASH_BASE), 0xFFFF_FFFF);
    assert!(error.to_string().contains("200 years"));

    let mut v1 = vec![0; VERSION_1_SIZE];
    v1[PERSISTENT_SIZE..].copy_from_slice(&i64::MIN.to_le_bytes());
    assert!(matches!(
        cpu.load_persistent(&v1),
        Err(PersistentError::Offset(_))
    ));
}

#[test]
fn saving_and_loading_the_state_leave_no_trace_on_the_bus() {
    let mut cpu = board(&THREE);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let sink = seen.clone();
    cpu.memory()
        .set_peripheral_trace(Some(Box::new(move |access| {
            sink.borrow_mut().push(*access)
        })));
    let state = cpu.persistent().unwrap();
    cpu.load_persistent(&state).unwrap();
    assert_eq!(seen.borrow().len(), 0, "{:?}", seen.borrow());
}

#[test]
fn state_of_the_wrong_length_is_refused() {
    let mut cpu = board(&THREE);
    for len in [
        0,
        FLASH_PART,
        PERSISTENT_SIZE - 4,
        PERSISTENT_SIZE + 4,
        VERSION_1_SIZE - 4,
        VERSION_1_SIZE + 1,
        WITH_DS3231_SIZE - 1,
        WITH_DS3231_SIZE + 4,
    ] {
        assert_eq!(
            cpu.load_persistent(&vec![0; len]),
            Err(PersistentError::Size(PersistentSizeError {
                got: len,
                profile: &B5
            }))
        );
    }
    assert!(
        cpu.persistent().unwrap()[..FLASH_PART]
            .iter()
            .all(|&byte| byte == 0xFF)
    );
}

#[test]
fn the_size_error_names_every_size_that_loads() {
    let message = PersistentSizeError {
        got: 3,
        profile: &B5,
    }
    .to_string();
    for size in [PERSISTENT_SIZE, VERSION_1_SIZE, WITH_DS3231_SIZE] {
        assert!(message.contains(&size.to_string()), "{message}");
    }
    assert!(message.ends_with("not 3"), "{message}");
}

/// An instruction that is either a halfword or a load of a pool word into a register.
enum Op {
    Raw(u16),
    Load(u16, usize),
}
use Op::{Load, Raw};

/// The instructions, then the pool they load from, which starts on a word boundary.
fn assemble(ops: &[Op], pool: &[u32]) -> Vec<u16> {
    let pool_at = (2 * ops.len() as u32).next_multiple_of(4);
    let mut code: Vec<u16> = ops
        .iter()
        .enumerate()
        .map(|(i, op)| match *op {
            Raw(half) => half,
            Load(rt, entry) => {
                let from = (2 * i as u32 + 4) & !3;
                0x4800 | rt << 8 | ((pool_at + 4 * entry as u32 - from) / 4) as u16
            }
        })
        .collect();
    code.resize(pool_at as usize / 2, 0);
    code.extend(pool.iter().flat_map(|w| [*w as u16, (*w >> 16) as u16]));
    code
}

fn flash_machine() -> (MemoryMap, Irqs) {
    let mut memory = MemoryMap::new();
    let irqs = Irqs::new();
    let controller = FlashController::new(irqs.clone(), memory.flash_ops());
    memory
        .map_peripheral(FLASH_REGS_BASE, FLASH_REGS_SIZE, Box::new(controller))
        .unwrap();
    (memory, irqs)
}

const STR_R1_R0: u16 = 0x6001; // str r1,[r0]
const STR_R2_R0: u16 = 0x6002; // str r2,[r0]
const STR_R3_R0_8: u16 = 0x6083; // str r3,[r0,#8]
const SPIN_HERE: u16 = 0xE7FE; // b .
const KEYR2: u32 = 0x5200_2104;
const KEY1: u32 = 0x4567_0123;
const KEY2: u32 = 0xCDEF_89AB;
const SR2: u32 = 0x5200_2110;

#[test]
fn a_flash_erase_clears_the_sector_in_the_core() {
    // Zeroes a word in sector 7 and one in sector 6 of bank 2, unlocks the bank and erases
    // sector 7 (CR2 = SER | START | SNB 7 | PSIZE 3).
    let code = assemble(
        &[
            Load(0, 0),
            Load(1, 1),
            Load(2, 2),
            Load(3, 3),
            Load(4, 4),
            Load(6, 5),
            Raw(0x2500), // movs r5,#0
            Raw(0x6025), // str r5,[r4]
            Raw(0x6035), // str r5,[r6]
            Raw(STR_R1_R0),
            Raw(STR_R2_R0),
            Raw(STR_R3_R0_8),
            Raw(SPIN_HERE),
        ],
        &[KEYR2, KEY1, KEY2, 0x7B4, 0x081E_0000, 0x081C_0000],
    );
    let (memory, irqs) = flash_machine();
    let mut cpu = Cpu::new(&image(&code, &[]), memory, irqs).unwrap();
    cpu.run(30);
    assert_eq!(cpu.read32(0x081E_0000), 0xFFFF_FFFF);
    assert_eq!(cpu.read32(0x081C_0000), 0);
}

#[test]
fn the_flash_interrupt_runs_its_handler_once() {
    // Enables IRQ 4, unlocks bank 2 and starts an erase with EOPIE set. The handler counts
    // in AXI SRAM and clears EOP through FLASH_CCR2.
    let main = assemble(
        &[
            Load(0, 0),
            Raw(0x2110), // movs r1,#0x10
            Raw(0x6001), // str r1,[r0]
            Raw(0xB662), // cpsie i
            Load(0, 1),
            Load(1, 2),
            Load(2, 3),
            Load(3, 4),
            Raw(STR_R1_R0),
            Raw(STR_R2_R0),
            Raw(STR_R3_R0_8),
            Raw(SPIN_HERE),
        ],
        &[0xE000_E100, KEYR2, KEY1, KEY2, 0x1_07B4],
    );
    let handler = assemble(
        &[
            Load(0, 0),
            Raw(0x6801), // ldr r1,[r0]
            Raw(0x3101), // adds r1,#1
            Raw(0x6001), // str r1,[r0]
            Load(2, 1),
            Load(3, 2),
            Raw(0x6013), // str r3,[r2]
            Raw(0x4770), // bx lr
        ],
        &[0x2400_0000, 0x5200_2114, 0x1_0000],
    );
    let offset = 2 * main.len() as u32;
    let code = [main, handler].concat();
    let (memory, irqs) = flash_machine();
    let mut cpu = Cpu::new(&image(&code, &[(4, offset)]), memory, irqs).unwrap();
    cpu.run(200);
    assert_eq!(cpu.memory().read32(0x2400_0000), 1);
    assert_eq!(cpu.memory().read32(SR2), 0);
}

/// Enables USART1's interrupt (IRQ 37) in the NVIC, then stores `cr1` in USART1_CR1 and
/// spins.
fn usart_main(cr1: u16) -> Vec<u16> {
    assemble(
        &[
            Load(0, 0),
            Raw(0x2120), // movs r1,#0x20
            Raw(0x6001), // str r1,[r0]
            Raw(0xB662), // cpsie i
            Load(0, 1),
            Raw(0x2100 | cr1), // movs r1,#cr1
            Raw(0x6001),
            Raw(SPIN_HERE),
        ],
        &[0xE000_E104, 0x4001_1000],
    )
}

fn usart_cpu(main: Vec<u16>, handler: Vec<u16>) -> (Cpu, Console) {
    let irqs = Irqs::new();
    let memory = cmm2_memory(&irqs);
    let console = memory.console();
    let offset = 2 * main.len() as u32;
    let code = [main, handler].concat();
    let cpu = Cpu::new(&image(&code, &[(37, offset)]), memory, irqs).unwrap();
    (cpu, console)
}

#[test]
fn the_usart1_transmit_interrupt_sends_a_byte() {
    // CR1 = UE | TE | TCIE. The handler stops the interrupt, then sends 'A'.
    let handler = assemble(
        &[
            Load(2, 0),
            Raw(0x2109), // movs r1,#9 (TCIE off)
            Raw(0x6011), // str r1,[r2]
            Load(0, 1),
            Raw(0x2141), // movs r1,#'A'
            Raw(0x6001), // str r1,[r0]
            Raw(0x4770), // bx lr
        ],
        &[0x4001_1000, 0x4001_1028],
    );
    let (mut cpu, console) = usart_cpu(usart_main(0x49), handler);
    cpu.run(200);
    assert_eq!(console.take_output(), b"A");
}

#[test]
fn the_usart1_receive_interrupt_delivers_a_byte_once() {
    // CR1 = UE | RE | RXNEIE. The handler reads RDR into AXI SRAM and counts in the next
    // word.
    let handler = assemble(
        &[
            Load(0, 0),
            Raw(0x6801), // ldr r1,[r0]
            Load(2, 1),
            Raw(0x6011), // str r1,[r2]
            Raw(0x6853), // ldr r3,[r2,#4]
            Raw(0x3301), // adds r3,#1
            Raw(0x6053), // str r3,[r2,#4]
            Raw(0x4770), // bx lr
        ],
        &[0x4001_1024, 0x2400_0000],
    );
    let (mut cpu, console) = usart_cpu(usart_main(0x25), handler);
    cpu.run(100);
    assert_eq!(cpu.memory().read32(0x2400_0004), 0);
    console.push_input(b"1");
    cpu.run(200);
    assert_eq!(cpu.memory().read32(0x2400_0000), u32::from(b'1'));
    assert_eq!(cpu.memory().read32(0x2400_0004), 1);
}

#[test]
fn orn_with_an_immediate_ors_the_complement() {
    // orn r3,r5,#127 and orn r4,r5,#0x00FF00FF, with r5 = 0x45.
    let code = assemble(
        &[
            Load(5, 0),
            Raw(0xF065),
            Raw(0x037F),
            Raw(0xF065),
            Raw(0x14FF),
            Raw(SPIN_HERE),
        ],
        &[0x45],
    );
    let mut cpu = cpu(&code);
    cpu.run(4);
    assert_eq!(cpu.reg(3), 0xFFFF_FFC5);
    assert_eq!(cpu.reg(4), 0xFF00_FF45);
}

// Runs `instruction`, a Thumb-2 halfword pair, from flash on a core with the FPU on.
// d0 starts as the pair (r0, r1) = `operands[0..2]`, d1 as `operands[2..4]` and d2 as
// `operands[4..6]`, so s0 is operands[0], s1 operands[1], s2 operands[2] and s3 operands[3].
// The result is d0 in r2 (low word) and r3, s0 in r6 and the FPSCR in r7.
fn run_vfp(instruction: [u16; 2], operands: [u32; 6]) -> Cpu {
    const CPACR: u32 = 0xE000_ED88;
    const FPU_ON: u32 = 0x00F0_0000;
    let ops = [
        Load(0, 0),
        Load(1, 1),
        Raw(STR_R1_R0), // str r1,[r0]
        Load(0, 2),
        Load(1, 3),
        Load(2, 4),
        Load(3, 5),
        Load(4, 6),
        Load(5, 7),
        Raw(0xEC41), // vmov d0, r0, r1
        Raw(0x0B10),
        Raw(0xEC43), // vmov d1, r2, r3
        Raw(0x2B11),
        Raw(0xEC45), // vmov d2, r4, r5
        Raw(0x4B12),
        Raw(instruction[0]),
        Raw(instruction[1]),
        Raw(0xEC53), // vmov r2, r3, d0
        Raw(0x2B10),
        Raw(0xEE10), // vmov r6, s0
        Raw(0x6A10),
        Raw(0xEEF1), // vmrs r7, fpscr
        Raw(0x7A10),
        Raw(SPIN_HERE),
    ];
    let mut pool = vec![CPACR, FPU_ON];
    pool.extend(operands);
    let mut cpu = cpu(&assemble(&ops, &pool));
    // The instruction is the thirteenth, and is one step of four bytes.
    cpu.run(12);
    let pc = cpu.pc();
    assert!(cpu.step().is_none());
    assert_eq!(cpu.pc(), pc + 4);
    assert_eq!(cpu.run(30), Stop::InstructionLimit);
    cpu
}

fn f64_pair(x: f64) -> [u32; 2] {
    [x.to_bits() as u32, (x.to_bits() >> 32) as u32]
}

fn d0(cpu: &Cpu) -> f64 {
    f64::from_bits(u64::from(cpu.reg(3)) << 32 | u64::from(cpu.reg(2)))
}

fn operands64(d0: f64, d1: f64, d2: f64) -> [u32; 6] {
    let [a, b, c, d, e, f] = [d0, d1, d2].map(f64_pair).concat().try_into().unwrap();
    [a, b, c, d, e, f]
}

const IXC: u32 = 1 << 4;

#[test]
fn vrint_in_every_rounding_runs_from_flash() {
    // vrinta.f64, vrintn.f64, vrintp.f64 and vrintm.f64 of d1 into d0, on 2.5 and -2.5.
    let cases = [
        ([0xFEB8, 0x0B41], [3.0, -3.0]),
        ([0xFEB9, 0x0B41], [2.0, -2.0]),
        ([0xFEBA, 0x0B41], [3.0, -2.0]),
        ([0xFEBB, 0x0B41], [2.0, -3.0]),
    ];
    for (instruction, results) in cases {
        for (x, expected) in [2.5, -2.5].into_iter().zip(results) {
            let cpu = run_vfp(instruction, operands64(9.0, x, 0.0));
            assert_eq!(d0(&cpu), expected, "{instruction:04x?} {x}");
            assert_eq!(cpu.reg(7) & IXC, 0);
        }
    }
}

#[test]
fn vrint_in_single_precision_runs_from_flash() {
    // vrintp.f32 s0, s1 on 2.5, which is s1: the high word of d0.
    let operands = [0, 2.5f32.to_bits(), 0, 0, 0, 0];
    let cpu = run_vfp([0xFEBA, 0x0A60], operands);
    assert_eq!(f32::from_bits(cpu.reg(6)), 3.0);
}

#[test]
fn vrintx_signals_inexact_and_vrintr_does_not() {
    // vrintx.f64 d0, d1 and vrintr.f32 s0, s1; the FPSCR rounding is to nearest.
    let cpu = run_vfp([0xEEB7, 0x0B41], operands64(9.0, 2.5, 0.0));
    assert_eq!(d0(&cpu), 2.0);
    assert_eq!(cpu.reg(7) & IXC, IXC);
    let cpu = run_vfp([0xEEB6, 0x0A60], [0, 3.5f32.to_bits(), 0, 0, 0, 0]);
    assert_eq!(f32::from_bits(cpu.reg(6)), 4.0);
    assert_eq!(cpu.reg(7) & IXC, 0);
}

#[test]
fn vmaxnm_and_vminnm_run_from_flash() {
    // vmaxnm.f64 d0, d1, d2 and vminnm.f32 s0, s1, s2.
    let cpu = run_vfp([0xFE81, 0x0B02], operands64(9.0, -1.5, 4.5));
    assert_eq!(d0(&cpu), 4.5);
    let cpu = run_vfp([0xFE81, 0x0B02], operands64(9.0, f64::NAN, -7.0));
    assert_eq!(d0(&cpu), -7.0);
    let operands = [0, 1.5f32.to_bits(), (-2.5f32).to_bits(), 0, 0, 0];
    let cpu = run_vfp([0xFE80, 0x0AC1], operands);
    assert_eq!(f32::from_bits(cpu.reg(6)), -2.5);
}

#[test]
fn vfnma_runs_from_flash() {
    // vfnma.f64 d0, d1, d2: d0 = -d0 + (-d1) * d2 = -10 + (-2) * 3. And the single
    // precision one, vfnma.f32 s0, s1, s2, the one the firmware has.
    let cpu = run_vfp([0xEE91, 0x0B42], operands64(10.0, 2.0, 3.0));
    assert_eq!(d0(&cpu), -16.0);
    let operands = [
        10.0f32.to_bits(),
        2.0f32.to_bits(),
        3.0f32.to_bits(),
        0,
        0,
        0,
    ];
    let cpu = run_vfp([0xEE90, 0x0AC1], operands);
    assert_eq!(f32::from_bits(cpu.reg(6)), -16.0);
}

#[test]
fn vcvta_and_vcvtn_run_from_flash() {
    // vcvta.s32.f64 s0, d1 and vcvtn.u32.f32 s0, s1.
    let cpu = run_vfp([0xFEBC, 0x0BC1], operands64(0.0, 2.5, 0.0));
    assert_eq!(cpu.reg(6), 3);
    let cpu = run_vfp([0xFEBC, 0x0BC1], operands64(0.0, -2.5, 0.0));
    assert_eq!(cpu.reg(6) as i32, -3);
    let cpu = run_vfp([0xFEBD, 0x0A60], [0, 2.5f32.to_bits(), 0, 0, 0, 0]);
    assert_eq!(cpu.reg(6), 2);
}

#[test]
fn vcvt_with_fraction_bits_runs_from_flash() {
    // vcvt.s32.f32 s0, s0, #16: 1.5 is 0x18000 with 16 fraction bits.
    let cpu = run_vfp([0xEEBE, 0x0AC8], [1.5f32.to_bits(), 0, 0, 0, 0, 0]);
    assert_eq!(cpu.reg(6), 0x1_8000);
    // vcvt.f32.s32 s0, s0, #13: the integer -0x6000 is -3 with 13 fraction bits.
    let cpu = run_vfp([0xEEBA, 0x0AE9], [(-0x6000i32) as u32, 0, 0, 0, 0, 0]);
    assert_eq!(f32::from_bits(cpu.reg(6)), -3.0);
    // vcvt.s16.f64 d0, d0, #5: 100.3 * 32 is 3209.6, truncated to 3209.
    let cpu = run_vfp([0xEEBE, 0x0B65], operands64(100.3, 0.0, 0.0));
    assert_eq!(cpu.reg(2), 3209);
    // vcvt.f64.u32 d0, d0, #32: the low word, as a number of 32 fraction bits.
    let cpu = run_vfp([0xEEBB, 0x0BC0], [0x8000_0000, 0xDEAD, 0, 0, 0, 0]);
    assert_eq!(d0(&cpu), 0.5);
}

// Runs `instruction` with r2 = 0x1234_8765 and r3 = 0xCAFE_F00D, and returns r4 and r2.
fn run_packing(instruction: [u16; 2]) -> (u32, u32) {
    let code = assemble(
        &[
            Load(2, 0),
            Load(3, 1),
            Raw(instruction[0]),
            Raw(instruction[1]),
            Raw(SPIN_HERE),
        ],
        &[0x1234_8765, 0xCAFE_F00D],
    );
    let mut cpu = cpu(&code);
    cpu.run(2);
    let pc = cpu.pc();
    assert!(cpu.step().is_none());
    assert_eq!(cpu.pc(), pc + 4);
    (cpu.reg(4), cpu.reg(2))
}

#[test]
fn the_extend_and_add_instructions_run_from_flash() {
    // uxtah r2, r2, r3; sxtah r2, r2, r3, ror #8; the sums are of r2 = 0x1234_8765 and the
    // halfword of r3 (0xF00D, or 0xFEF0 after the rotate, which is negative).
    assert_eq!(run_packing([0xFA12, 0xF283]).1, 0x1234_8765 + 0xF00D);
    assert_eq!(
        run_packing([0xFA02, 0xF293]).1,
        0x1234_8765u32.wrapping_add(0xFFFF_FEF0)
    );
    // sxtab r4, r2, r3: r2 plus the sign-extended byte 0x0D of r3. With ror #8 the byte is
    // 0xF0, which is negative, and uxtab r4, r2, r3 gives r2 plus the byte 0x0D.
    assert_eq!(run_packing([0xFA42, 0xF483]).0, 0x1234_8765 + 0x0D);
    assert_eq!(
        run_packing([0xFA42, 0xF493]).0,
        0x1234_8765u32.wrapping_add(0xFFFF_FFF0)
    );
    assert_eq!(run_packing([0xFA52, 0xF483]).0, 0x1234_8765 + 0x0D);
    // uxtab r4, r2, r3, ror #8: the byte 0xF0 is not extended by its sign.
    assert_eq!(run_packing([0xFA52, 0xF493]).0, 0x1234_8765 + 0xF0);
}

#[test]
fn the_pack_halfword_instructions_run_from_flash() {
    // pkhbt r2, r2, r3, lsl #16: the bottom of r2 and the top of r3 << 16, which is
    // the bottom of r3.
    assert_eq!(run_packing([0xEAC2, 0x4203]).1, 0xF00D_8765);
    // pkhtb r4, r2, r3, asr #16: the top of r2 and the bottom of r3 >> 16.
    assert_eq!(run_packing([0xEAC2, 0x4423]).0, 0x1234_CAFE);
}

#[test]
fn the_clock_is_the_core_cycle_count_at_the_start_of_the_instruction() {
    let mut cpu = cpu(&SPIN);
    cpu.run(10);
    let before = cpu.cycle_count();
    cpu.step();
    assert_eq!(cpu.memory().clock().now(), before);
    assert!(before > 0);
}

// Counts its ticks.
struct Ticking(Rc<std::cell::Cell<u32>>);

impl crate::Peripheral for Ticking {
    fn read(&mut self, _offset: u32, _size: u8) -> u32 {
        0
    }

    fn write(&mut self, _offset: u32, _size: u8, _value: u32) {}

    fn tick(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

// The change counter, which the JIT's block cache compares: it must move when a marked granule
// is written, in RAM through the map or in the core's own flash.

// —— Block enter/exit hand-off (M1): the JIT copies the registers and flags out with
// `block_enter`, runs its block over that context, and puts them back with `block_exit`, which
// adds the counts and charges the cycles. The round-trip must leave the machine where
// per-instruction stepping leaves it; these tests pin the transport, and the encoding sweep of
// the plan pins what a real block computes into the context.

#[test]
fn block_enter_reads_the_machine_a_stepping_machine_shows() {
    let mut stepped = cpu(&ARITH);
    let mut entered = cpu(&ARITH);
    let context = entered.block_enter();
    assert_eq!(context.pc, stepped.pc());
    assert_eq!(context.sp, stepped.sp());
    assert_eq!(context.lr, 0);
    assert_eq!(context.r, [0; 13]);
    // The flags as the stepping machine's own xPSR shows them.
    let psr = stepped.processor.psr.value;
    assert_eq!(context.n, psr >> 31 & 1 == 1);
    assert_eq!(context.z, psr >> 30 & 1 == 1);
    assert_eq!(context.c, psr >> 29 & 1 == 1);
    assert_eq!(context.v, psr >> 28 & 1 == 1);
    // The guard facts are the same reads the individual views give.
    assert_eq!(context.guard.it_state, entered.it_state());
    assert_eq!(
        context.guard.pending_exception_count,
        entered.pending_exception_count()
    );
    assert_eq!(context.guard.irq_line_waiting, entered.irq_line_waiting());
    assert_eq!(context.guard.sleeping, entered.is_sleeping());
    assert_eq!(context.guard.locked_up, entered.is_locked_up());
    assert_eq!(
        context.guard.handler_mode,
        entered.mask_state().handler_mode
    );
    assert_eq!(
        context.guard.cycles_to_systick_expiry,
        entered.cycles_to_systick_expiry()
    );
    assert_eq!(context.guard.next_wake, entered.next_wake());
    assert_eq!(context.guard.generation, entered.code_generation());
}

#[test]
fn a_block_that_did_the_work_of_stepping_leaves_the_state_stepping_leaves() {
    // The machine under "translated code": run `CARRY` as a block — the work of the two
    // instructions done in the context, the outcome written back in one `block_exit`.
    let mut reference = cpu(&CARRY);
    let mut translated = cpu(&CARRY);
    let mut context = translated.block_enter();
    reference.run(2); // movs r0,#0xff; adds r0,#1
    let cycles = reference.cycle_count();
    context.r[0] = 0x100;
    context.pc += 4;
    let psr = reference.processor.psr.value;
    context.n = psr >> 31 & 1 == 1;
    context.z = psr >> 30 & 1 == 1;
    context.c = psr >> 29 & 1 == 1;
    context.v = psr >> 28 & 1 == 1;
    translated.block_exit(context, 2, cycles as u32);

    for n in 0..15 {
        assert_eq!(translated.reg(n), reference.reg(n), "r{n}");
    }
    assert_eq!(translated.pc(), reference.pc());
    assert_eq!(translated.sp(), reference.sp());
    assert_eq!(
        translated.processor.psr.value, reference.processor.psr.value,
        "xPSR"
    );
    assert_eq!(
        translated.instruction_count(),
        reference.instruction_count()
    );
    assert_eq!(translated.cycle_count(), reference.cycle_count());
    // The hand-off leaves the pc cell at the block's next instruction and the clock at the
    // cycle the block ended on: one instruction fresher than a finished run leaves it,
    // because `step` sets the clock before each instruction it is about to run.
    assert_eq!(translated.pc.get(), CODE + 4);
    assert_eq!(translated.memory().clock().now(), translated.cycle_count());
}

#[test]
fn block_exit_writes_the_context_back_over_what_ran_after_it() {
    let mut cpu = cpu(&ARITH);
    let context = cpu.block_enter();
    cpu.run(2);
    assert_eq!(cpu.reg(0), 7);
    // Writing the entry context back with no counts restores what the block fields held at
    // entry. It is not a rewind: the counters it already added stay, exactly as they would
    // stay for a block that exits after them.
    cpu.block_exit(context, 0, 0);
    assert_eq!(cpu.reg(0), 0);
    assert_eq!(cpu.pc(), CODE);
    assert_eq!(cpu.instruction_count(), 2);
    assert_eq!(cpu.processor.psr.value & 0xF000_0000, 0);
}

#[test]
fn block_exit_raises_the_flags_the_machine_did_not_have() {
    // Flag transport in the set direction, with a machine whose flags are verifiably zero:
    // CARRY leaves none behind, because 255+1 carries out of no bit 31. N and C arrive on
    // the context alone, through `block_exit`, with no instruction setting them.
    let mut cpu = cpu(&CARRY);
    cpu.run(2);
    assert_eq!(cpu.processor.psr.value & 0xF000_0000, 0);
    let mut context = cpu.block_enter();
    context.n = true;
    context.c = true;
    cpu.block_exit(context, 0, 0);
    assert_eq!(cpu.processor.psr.value & 0xF000_0000, 0xA000_0000);
}

#[test]
fn block_exit_clears_the_flags_a_block_leaves_behind() {
    // And in the clear direction, which only a machine with a flag already up can show:
    // `movs r0,#0` sets Z. The context drops Z and raises N and V; the write-back must
    // clear the machine's Z, which is what masking the old bits before the packing is for.
    let mut cpu = cpu(&[0x2000, 0xE7FE]); // movs r0,#0; b .
    cpu.run(1);
    assert_eq!(cpu.processor.psr.value & 0xF000_0000, 0x4000_0000);
    let mut context = cpu.block_enter();
    context.n = true;
    context.z = false;
    context.v = true;
    cpu.block_exit(context, 0, 0);
    assert_eq!(
        cpu.processor.psr.value & 0xF000_0000,
        0x9000_0000, // N=1, Z=0, C=0, V=1
        "the machine's Z survived the write-back"
    );
}

#[test]
fn block_exit_writes_the_stack_pointer_to_the_bank_now_in_use() {
    // `movs r1,#2; msr control,r1` switches the active stack pointer bank to the PSP, which
    // reset left at zero (this fork's `cps` moves PRIMASK and FAULTMASK, never the SP bank;
    // the encoding is the one zmu's own decoder test names). The hand-off reads and writes
    // the bank in use, not one bank fixed.
    let mut cpu = cpu(&[0x2102, 0xF381, 0x8814, 0xE7FE]);
    let context = cpu.block_enter();
    assert_eq!(context.sp, SP); // the MSP, which reset made the active bank
    cpu.run(2);
    assert_eq!(cpu.reg(13), 0); // the PSP, active now
    cpu.block_exit(context, 0, 0);
    assert_eq!(cpu.reg(13), SP); // written back into the bank now in use
}

#[test]
fn the_cpu_reads_the_map_generation() {
    let cpu = cpu(&SPIN);
    assert_eq!(cpu.code_generation(), 0);
    cpu.memory().write32(0x2400_0000, 1);
    assert_eq!(cpu.code_generation(), 0, "nothing was marked");
    cpu.memory().mark_code(0x2400_0000, 2);
    cpu.memory().write32(0x2400_0000, 2);
    assert_eq!(cpu.code_generation(), 1);
}

#[test]
fn instructions_that_store_nothing_do_not_move_the_generation() {
    // A run of the spin loop: many blocks, no writes, so a cached block stays cached.
    let mut cpu = cpu(&SPIN);
    cpu.run(100);
    assert_eq!(cpu.instruction_count(), 100);
    assert_eq!(cpu.code_generation(), 0);
}

#[test]
fn guest_stores_to_marked_granules_move_the_generation_as_seen_from_the_cpu() {
    let code: Vec<u16> = [&STORES[..], &STORES_POOL[..]].concat();
    let mut unmarked = cpu(&code);
    unmarked.run(20);
    assert_eq!(unmarked.code_generation(), 0);

    let mut marked = cpu(&code);
    marked.memory().mark_code(0x2400_0000, 4);
    marked.memory().mark_code(0xD000_0000, 4);
    marked.run(20);
    // Second route: the stores landed.
    assert_eq!(marked.memory().read32(0x2400_0000), 0xCAFE_F00D);
    // The two stores into `MemoryMap` regions move it. The store into DTCM does not: the core
    // keeps that window itself, and no block is cached from it.
    assert_eq!(marked.code_generation(), 2);
    assert_eq!(
        marked.memory().take_changed_granules(),
        vec![0x2400_0000, 0xD000_0000]
    );
}

/// Marks the granule at each address.
fn mark_each(cpu: &Cpu, granules: &[u32]) {
    for &granule in granules {
        cpu.memory().mark_code(granule, 1);
    }
}

#[test]
fn a_guest_store_to_a_marked_flash_granule_of_each_width_is_listed() {
    // movw r1,#0; movt r1,#0x081e; movs r0,#0x5a; strb r0,[r1]; strh r0,[r1,#2];
    // str r0,[r1,#4]; b .
    let code = [
        0xF240, 0x0100, 0xF6C0, 0x011E, 0x205A, 0x7008, 0x8048, 0x6048, 0xE7FE,
    ];
    let mut unmarked = cpu(&code);
    unmarked.run(6);
    assert_eq!(unmarked.code_generation(), 0);

    let mut cpu = cpu(&code);
    cpu.run(3);
    for count in 1..=3 {
        mark_each(&cpu, &[FLASH_WORD]);
        assert_eq!(cpu.code_generation(), count - 1);
        cpu.run(1);
        assert_eq!(cpu.code_generation(), count, "store {count}");
        assert_eq!(cpu.memory().take_changed_granules(), vec![FLASH_WORD]);
    }
    assert_eq!(cpu.read32(FLASH_WORD), 0x005A_FF5A);
    assert_eq!(cpu.read32(FLASH_WORD + 4), 0x5A);
}

// The store's width has to reach the map, or the second granule's mark is missed.
#[test]
fn a_guest_word_stored_over_a_flash_granule_boundary_is_listed_in_the_second() {
    // movw r1,#0xfe; movt r1,#0x081e; str r0,[r1]; b .
    let code = [0xF240, 0x01FE, 0xF6C0, 0x011E, 0x6008, 0xE7FE];
    let second = FLASH_WORD + GRANULE_BYTES;
    let mut cpu = cpu(&code);
    mark_each(&cpu, &[second]);
    cpu.run(3);
    assert_eq!(cpu.memory().take_changed_granules(), vec![second]);
}

#[test]
fn an_applied_flash_erase_lists_the_marked_granules_it_covers() {
    let mut cpu = cpu(&SPIN);
    cpu.processor
        .write32(FLASH_WORD, 0)
        .expect("flash takes a word");
    let inside = [FLASH_WORD, FLASH_WORD + 0x2_0000 - GRANULE_BYTES];
    mark_each(&cpu, &inside);
    mark_each(&cpu, &[FLASH_WORD - GRANULE_BYTES]);
    cpu.memory().flash_ops().erase(FLASH_WORD, 0x2_0000);
    cpu.step();
    // Second route: the erase landed in the core's own array.
    assert_eq!(cpu.read32(FLASH_WORD), 0xFFFF_FFFF);
    assert_eq!(cpu.memory().take_changed_granules(), inside);
}

#[test]
fn a_reset_leaves_the_generation_where_it_was() {
    let mut cpu = cpu(&SPIN);
    mark_each(&cpu, &[FLASH_WORD]);
    cpu.processor
        .write32(FLASH_WORD, 0)
        .expect("flash takes a word");
    mark_each(&cpu, &[0x2400_0000, FLASH_WORD]);
    assert_eq!(cpu.code_generation(), 1);
    cpu.reset();
    assert_eq!(cpu.code_generation(), 1);
}

#[test]
fn loading_saved_flash_and_settings_lists_the_marked_granules_written() {
    let mut cpu = Cpu::new(
        &image(&SPIN, &[]).with_profile(&crate::B5),
        MemoryMap::new(),
        Irqs::new(),
    )
    .unwrap();
    let region = crate::B5.regions[1];
    let last = region.addr + region.len - GRANULE_BYTES;
    let outside = [FLASH_BASE, region.addr - GRANULE_BYTES];
    let saved = cpu.persistent().unwrap();
    mark_each(&cpu, &[region.addr, last]);
    mark_each(&cpu, &outside);
    cpu.load_persistent(&saved).unwrap();
    assert_eq!(cpu.memory().take_changed_granules(), [region.addr, last]);

    let settings = crate::Settings {
        entries: vec![(region.addr, vec![0; 32])],
        clock: [0, 0x0000_2101],
        ds3231: None,
    };
    mark_each(&cpu, &[region.addr, region.addr + GRANULE_BYTES]);
    mark_each(&cpu, &outside);
    cpu.load_settings(&settings).unwrap();
    assert_eq!(cpu.memory().take_changed_granules(), [region.addr]);
}

#[test]
fn a_plan_says_where_it_ended() {
    // movw r5,#0; movs r0,#1; b .
    let mut c = cpu(&[0xF240, 0x0500, 0x2001, 0xE7FE]);
    let plan = c.plan_block(2);
    assert_eq!(plan.code.len(), 2);
    assert_eq!(plan.next, CODE + 6);
    assert_eq!(c.plan_block(1).next, CODE + 4);
    // A walk refused at once ends where it started.
    c.processor_mut().set_pc(crate::DTCM_BASE);
    assert_eq!(c.plan_block(4).next, crate::DTCM_BASE);
}

// —— Guard views (M1): the facts section 4 of the M1 plan reads at block entry. Each is
// pinned against a second route: the state the fact decides, read by the machinery that acts
// on it, not through the view itself.

const NOPS: [u16; 9] = [
    0xBF00, 0xBF00, 0xBF00, 0xBF00, 0xBF00, 0xBF00, 0xBF00, 0xBF00, 0xE7FE,
];

#[test]
fn the_it_state_view_is_nonzero_only_while_an_it_block_runs() {
    // Second route: the conditional effects the IT state gives, from the existing `ite eq`
    // program — `movs r4,#1` runs and `movs r5,#2` is skipped, and the state drains itself.
    let mut cpu = it_block_cpu();
    assert_eq!(cpu.it_state(), 0);
    for _ in 0..6 {
        cpu.step(); // ...up to and including the `ite eq`
    }
    assert_ne!(
        cpu.it_state(),
        0,
        "the guard must refuse a block under an IT block"
    );
    cpu.step();
    cpu.step();
    assert_eq!(cpu.reg(4), 1);
    assert_eq!(cpu.reg(5), 0);
    assert_eq!(cpu.it_state(), 0);
}

#[test]
fn the_pending_count_view_counts_the_exception_the_core_is_about_to_take() {
    let mut cpu = with_handler(&ENABLE_AND_COUNT);
    cpu.run(20);
    assert_eq!(cpu.pending_exception_count(), 0);
    cpu.irqs().raise(5);
    cpu.step(); // the line goes to the NVIC, and the exception pends
    assert_eq!(cpu.pending_exception_count(), 1);
    // Second route: the pending bit in the NVIC itself.
    assert_ne!(cpu.processor.nvic_read_ispr(0) & (1 << 5), 0);
    cpu.step(); // the exception is taken
    assert_eq!(cpu.pending_exception_count(), 0);
    cpu.run(50);
    assert_eq!(cpu.memory().read32(0x2400_0000), 1); // the handler ran
}

#[test]
fn the_irq_view_says_waiting_until_the_line_reaches_the_nvic() {
    let mut cpu = with_handler(&SPIN);
    assert!(!cpu.irq_line_waiting());
    cpu.irqs().raise(5);
    assert!(cpu.irq_line_waiting());
    cpu.step(); // the line is taken and handed on
    assert!(!cpu.irq_line_waiting());
    // Second route: the line reached the NVIC's pending bits...
    assert_ne!(cpu.processor.nvic_read_ispr(0) & (1 << 5), 0);
    // ...and this machine has not enabled it, so it stays there and the handler never runs.
    cpu.run(50);
    assert_eq!(cpu.memory().read32(0x2400_0000), 0);
}

#[test]
fn the_sleeping_view_follows_wfi_and_the_wake_into_the_handler() {
    // Enables IRQ 5, enables interrupts, waits for an interrupt, then spins.
    let main = assemble(
        &[
            Load(0, 0),
            Raw(0x2120), // movs r1,#0x20
            Raw(0x6001), // str r1,[r0]
            Raw(0xB662), // cpsie i
            Raw(0xBF30), // wfi
            Raw(SPIN_HERE),
        ],
        &[0xE000_E100],
    );
    let mut cpu = with_handler(&main);
    cpu.run(4);
    assert!(!cpu.is_sleeping());
    cpu.step(); // wfi
    assert!(cpu.is_sleeping());
    cpu.irqs().raise(5);
    cpu.step(); // the line reaches the NVIC
    assert!(cpu.is_sleeping()); // the core wakes when it sees the pended exception, not before
    cpu.step(); // the core wakes to take it
    assert!(!cpu.is_sleeping());
    cpu.run(50);
    assert_eq!(cpu.memory().read32(0x2400_0000), 1); // second route: the handler ran
}

/// A program that loads `target` into r0 and branches to it with `bx r0`, with an `svc #0` at
/// the offset `0x20` and a `b .` for the SVC handler after it.
fn bx_then_svc(target: u32) -> Cpu {
    let mut ops: Vec<Op> = vec![Load(0, 0), Raw(0x4700)];
    ops.extend((0..14).map(|_| Raw(0xBF00)));
    ops.extend([Raw(0xDF00), Raw(SPIN_HERE)]);
    let code = assemble(&ops, &[target]);
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    words[11] = (CODE + 0x22) | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(code.iter().flat_map(|h| h.to_le_bytes()));
    let firmware = Firmware::from_bytes(bytes).unwrap().with_profile(&B5);
    Cpu::new(&firmware, MemoryMap::new(), Irqs::new()).unwrap()
}

/// The xPSR the exception entry of the `svc` pushed, read from the stack.
fn stacked_xpsr(cpu: &mut Cpu) -> u32 {
    let sp = cpu.sp();
    cpu.read32(sp + 28)
}

#[test]
fn the_thumb_state_view_follows_the_bx_and_agrees_with_the_stacked_xpsr() {
    for (target, thumb) in [(CODE + 0x20 + 1, true), (CODE + 0x20, false)] {
        let mut cpu = bx_then_svc(target);
        assert!(cpu.epsr_t(), "the core starts in Thumb state");
        cpu.step(); // ldr r0
        assert!(cpu.epsr_t());
        cpu.step(); // bx r0: an odd target sets T, an even one clears it
        assert_eq!(cpu.pc(), CODE + 0x20);
        assert_eq!(cpu.epsr_t(), thumb, "target {target:#x}");
        // Second route: the exception entry of the svc pushes the xPSR as it was, T included.
        cpu.step(); // svc #0
        assert_eq!(
            stacked_xpsr(&mut cpu) >> 24 & 1 == 1,
            thumb,
            "the stacked xPSR of target {target:#x}"
        );
        assert_eq!(cpu.pc(), CODE + 0x22, "the handler ran");
    }
}

#[test]
fn the_systick_expiry_view_agrees_with_the_per_cycle_loop() {
    let mut cpu = cpu(&NOPS);
    // The registers are set directly, as in `zmu_cortex_m`'s exports test: this is about the
    // counter, not about the way the guest reaches the state.
    cpu.processor.syst_rvr = 9;
    cpu.processor.syst_cvr = 4;
    cpu.processor.syst_csr = 1; // ENABLE, no TICKINT: expiry is what counts here
    assert_eq!(cpu.cycles_to_systick_expiry(), Some(4));
    // Second route: the interpreter's own per-cycle loop. Reaching zero raises COUNTFLAG —
    // on the fourth cycle, no earlier and no later. A nop costs one cycle, so one step
    // charges one cycle. The field is read directly, because a bus read of CSR clears the flag.
    let start = cpu.cycle_count();
    for charged in 1..=4u64 {
        cpu.step();
        assert_eq!(cpu.cycle_count() - start, charged, "one nop is one cycle");
        assert_eq!(cpu.processor.syst_csr >> 16 & 1, u32::from(charged == 4));
    }
}

#[test]
fn the_systick_view_holds_while_the_counter_is_stopped() {
    let mut cpu = cpu(&NOPS);
    assert_eq!(cpu.cycles_to_systick_expiry(), None);
    cpu.processor.syst_rvr = 9;
    cpu.processor.syst_csr = 0b0010; // TICKINT without ENABLE: the counter runs nowhere
    assert_eq!(cpu.cycles_to_systick_expiry(), None);
}

#[test]
fn the_systick_view_refuses_a_counter_at_or_past_its_first_zero() {
    let mut cpu = cpu(&NOPS);
    // A counter at zero with a nonzero reload: the per-cycle loop's next zero is `reload + 1`
    // cycles away, but section 4 of the M1 plan reads this as at expiry now, and the guard
    // refuses. The refusal only costs an interpreter step; the direction that may never
    // happen is permitting a block across an expiry.
    cpu.processor.syst_rvr = 9;
    cpu.processor.syst_cvr = 0;
    cpu.processor.syst_csr = 1;
    assert_eq!(cpu.cycles_to_systick_expiry(), Some(0));
    // A reload of zero counts down to zero once and stays there, so once it is reached no
    // native block runs while SysTick runs with that reload.
    cpu.processor.syst_rvr = 0;
    assert_eq!(cpu.cycles_to_systick_expiry(), Some(0));
    // Above zero with that reload: still counting to its one zero.
    cpu.processor.syst_cvr = 3;
    assert_eq!(cpu.cycles_to_systick_expiry(), Some(3));
}

#[test]
fn the_wake_view_shows_the_earliest_wake_until_the_tick_takes_it() {
    let ticks = Rc::new(std::cell::Cell::new(0));
    let mut memory = MemoryMap::new();
    memory
        .map_peripheral(0x5000_0000, 0x100, Box::new(Ticking(ticks.clone())))
        .unwrap();
    memory.clock().wake_at(50);
    let mut cpu = Cpu::new(&image(&SPIN, &[]), memory, Irqs::new()).unwrap();
    while cpu.cycle_count() < 50 {
        assert_eq!(cpu.next_wake(), Some(50));
        assert_eq!(ticks.get(), 0);
        cpu.step();
    }
    cpu.step(); // the wake comes due, and the CPU ticks the memory
    // Second route: the tick `take_due` triggered, and the wake is consumed with it.
    assert_eq!(ticks.get(), 1);
    assert_eq!(cpu.next_wake(), None);
}

// —— Cpu::plan_block (M1): the fetch-and-classify walk the block builder reads. It decodes
// without executing, and refuses before the read: a halfword outside flash and outside a
// `MemoryMap` RAM region — a device window, unmapped space, or the DTCM the core owns — ends
// the walk with no read issued at or past its address, so the device and unmapped logs stay
// byte-unchanged.

/// A machine with a `Ticking` window at `window_at` (which may abut a region's end) and a
/// sink for the peripheral trace.
fn windowed_cpu(window_at: u32) -> (Cpu, Rc<RefCell<Vec<PeripheralAccess>>>) {
    let mut memory = MemoryMap::new();
    memory
        .map_peripheral(
            window_at,
            0x100,
            Box::new(Ticking(Rc::new(std::cell::Cell::new(0)))),
        )
        .unwrap();
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = log.clone();
    memory.set_peripheral_trace(Some(Box::new(move |access| {
        sink.borrow_mut().push(*access)
    })));
    let cpu = Cpu::new(&image(&SPIN, &[]), memory, Irqs::new()).unwrap();
    (cpu, log)
}

#[test]
fn the_plan_walk_agrees_with_the_disassembly_walk() {
    // Second route: `run_traced`'s disassembly walk over the same bytes, with its own fetch
    // and decode per instruction. The program mixes 32-bit and 16-bit forms, so the walk's
    // addresses pin the widths too.
    let code: Vec<u16> = [&STORES[..], &STORES_POOL[..]].concat();
    let mut planned = cpu(&code);
    let plan = planned.plan_block(9);
    assert!(matches!(plan.stop, PlanStop::Cap), "{:?}", plan.stop);
    let mut traced = cpu(&code);
    let mut seen = Vec::new();
    traced.run_traced(9, None, |pc, text| seen.push((pc, text.to_string())));
    let walked: Vec<(u32, String)> = plan
        .code
        .iter()
        .map(|(addr, instruction)| (*addr, instruction.to_string()))
        .collect();
    assert_eq!(walked, seen);
    // The walk fetched and decoded; it executed nothing and charged nothing.
    assert_eq!(planned.instruction_count(), 0);
    assert_eq!(planned.cycle_count(), 0);
    assert_eq!(planned.pc(), CODE);
}

#[test]
fn the_cap_ends_a_plan_and_zero_asks_for_nothing() {
    let mut cpu = cpu(&THREE);
    let plan = cpu.plan_block(2);
    assert_eq!(plan.code.len(), 2);
    assert!(matches!(plan.stop, PlanStop::Cap));
    let empty = cpu.plan_block(0);
    assert!(empty.code.is_empty());
    assert!(matches!(empty.stop, PlanStop::Cap));
    assert_eq!(cpu.instruction_count(), 0);
}

#[test]
fn a_plan_refuses_a_pc_inside_a_device_window_without_reading_it() {
    let (mut cpu, log) = windowed_cpu(0x5000_0000);
    cpu.processor_mut().set_pc(0x5000_0000);
    let plan = cpu.plan_block(8);
    assert!(plan.code.is_empty());
    assert_eq!(
        plan.stop,
        PlanStop::Refused {
            addr: 0x5000_0000,
            window: PlanWindow::Device
        }
    );
    // Second route: the two logs a fetch there would have written. A describing fetch at the
    // same address does trace the device, which shows the sink is live and the plan's refusal
    // was a refusal before the read.
    assert!(log.borrow().is_empty(), "{:?}", log.borrow());
    assert!(cpu.memory().take_unmapped().is_empty());
    cpu.describe_next();
    assert_eq!(log.borrow().len(), 1);
}

#[test]
fn a_plan_refuses_unmapped_space_without_logging_it() {
    let mut cpu = cpu(&SPIN);
    cpu.processor_mut().set_pc(0x6000_0000);
    let plan = cpu.plan_block(8);
    assert!(plan.code.is_empty());
    assert_eq!(
        plan.stop,
        PlanStop::Refused {
            addr: 0x6000_0000,
            window: PlanWindow::Unmapped
        }
    );
    // Second route: the unmapped log a fetch there would have written, taken from
    // `describe_next` at the same address once the plan has left the log byte-unchanged.
    assert!(cpu.memory().take_unmapped().is_empty());
    cpu.describe_next();
    assert_eq!(
        cpu.memory().take_unmapped(),
        [UnmappedAccess {
            addr: 0x6000_0000,
            size: 2,
            kind: AccessKind::Read,
            pc: 0,
        }]
    );
}

#[test]
fn a_plan_walks_a_ram_region_and_refuses_at_the_window_its_end_runs_into() {
    let window_at = 0x2408_0000; // the end of AXI SRAM
    let (mut cpu, log) = windowed_cpu(window_at);
    // Two nops, then the first halfword of a 32-bit instruction at the region's last
    // halfword: its second halfword would sit in the window.
    let load_at = window_at - 6;
    cpu.memory()
        .load(load_at, &[0x00, 0xBF, 0x00, 0xBF, 0x4F, 0xF0])
        .unwrap();
    cpu.processor_mut().set_pc(load_at);
    let plan = cpu.plan_block(10);
    let addrs: Vec<u32> = plan.code.iter().map(|(addr, _)| *addr).collect();
    assert_eq!(addrs, [load_at, load_at + 2]);
    // The halfword of the third instruction is refused, and the instruction itself is not in
    // the plan: a block is refused, never half-fetched.
    assert_eq!(
        plan.stop,
        PlanStop::Refused {
            addr: window_at,
            window: PlanWindow::Device
        }
    );
    // The device saw nothing, and the unmapped log stayed empty.
    assert!(log.borrow().is_empty(), "{:?}", log.borrow());
    assert!(cpu.memory().take_unmapped().is_empty());
}

#[test]
fn a_plan_refuses_the_dtcm_window() {
    // The DTCM is the core's own window: a guest fetch there reads cleanly, so the refusal
    // is not about the read — section 8 of the M1 plan keeps DTCM blocks out of any cache
    // because no generation counter witnesses stores to it.
    let mut cpu = cpu(&SPIN);
    cpu.processor_mut().set_pc(crate::DTCM_BASE);
    let plan = cpu.plan_block(8);
    assert!(plan.code.is_empty());
    assert_eq!(
        plan.stop,
        PlanStop::Refused {
            addr: crate::DTCM_BASE,
            window: PlanWindow::Dtcm
        }
    );
}

#[test]
fn a_plan_refuses_a_core_register_before_its_read_side_effect() {
    // SysTick's CSR clears COUNTFLAG when the bus reads it. The plan must refuse the address
    // without issuing that read, and the flag still standing is the proof.
    let mut cpu = cpu(&SPIN);
    cpu.processor.syst_csr |= 1 << 16;
    cpu.processor_mut().set_pc(0xE000_E010);
    let plan = cpu.plan_block(8);
    assert_eq!(
        plan.stop,
        PlanStop::Refused {
            addr: 0xE000_E010,
            window: PlanWindow::Device
        }
    );
    assert_ne!(
        cpu.processor.syst_csr & (1 << 16),
        0,
        "the plan read the CSR"
    );
}

#[test]
fn the_memory_is_ticked_once_when_a_wake_comes_due() {
    let ticks = Rc::new(std::cell::Cell::new(0));
    let mut memory = MemoryMap::new();
    memory
        .map_peripheral(0x5000_0000, 0x100, Box::new(Ticking(ticks.clone())))
        .unwrap();
    memory.clock().wake_at(50);
    let mut cpu = Cpu::new(&image(&SPIN, &[]), memory, Irqs::new()).unwrap();
    while cpu.cycle_count() < 50 {
        assert_eq!(ticks.get(), 0);
        cpu.step();
    }
    cpu.step();
    assert_eq!(ticks.get(), 1);
    cpu.run(100);
    assert_eq!(ticks.get(), 1);
}

#[test]
fn a_timer_counter_advances_with_the_instructions_between_two_reads() {
    // Reads TIM16_CNT into r1, runs 10 nops, reads it into r2.
    let mut ops = vec![Load(0, 0), Raw(0x6801)]; // ldr r1,[r0]
    ops.extend((0..10).map(|_| Raw(0xBF00)));
    ops.extend([Raw(0x6802), Raw(SPIN_HERE)]); // ldr r2,[r0]
    let code = assemble(&ops, &[TIM16_BASE + 0x24]);
    let mut memory = MemoryMap::new();
    let timer = Timer::new(TIM16_BASE, 16, memory.clock());
    memory
        .map_peripheral(TIM16_BASE, TIMER_SIZE, Box::new(timer))
        .unwrap();
    memory.write32(TIM16_BASE, 1); // CEN
    let mut cpu = Cpu::new(&image(&code, &[]), memory, Irqs::new()).unwrap();
    cpu.run(14);
    // Each instruction takes at least a cycle and a tick is two.
    assert!(
        cpu.reg(2) - cpu.reg(1) >= 5,
        "{} {}",
        cpu.reg(1),
        cpu.reg(2)
    );
}

#[test]
fn core_register_matches_zmu() {
    // The core has to be reset before its exception registers can be written.
    let mut processor = Processor::new();
    processor.flash_memory_at(FLASH_BASE, 8, &[0; 8]);
    processor.boot_address = FLASH_BASE;
    processor.reset().unwrap();
    let mut wrong = Vec::new();
    for addr in (0xE000_0000..0xE010_0000).step_by(4) {
        // Both sides are expected, except where zmu has only one of them.
        let read_only = matches!(addr,
            0xE000_E004 | 0xE000_E008 | 0xE000_E01C | 0xE000_E300..=0xE000_E33C
            | 0xE000_ED00 | 0xE000_EF40..=0xE000_EF48);
        let write_only = matches!(addr, 0xE000_0004..=0xE000_007C | 0xE000_1FB0 | 0xE000_EF00);
        let claimed = core_register(addr);
        let want = (claimed && !write_only, claimed && !read_only);
        let got = catch_unwind(AssertUnwindSafe(|| {
            (
                processor.read32(addr).is_ok(),
                processor.write32(addr, 0).is_ok(),
            )
        }))
        // zmu panics on a few of its own registers (NVIC active bits past its last
        // exception). For a claimed address that is expected; for any other it means
        // zmu's own register code ran, so it counts as a mismatch.
        .unwrap_or(if claimed { want } else { (true, true) });
        if got != want {
            wrong.push(addr);
        }
    }
    let shown: Vec<String> = wrong
        .iter()
        .take(20)
        .map(|a| format!("{a:#010X}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "core_register is out of step with zmu at {shown:?}"
    );
}

const AIRCR: u32 = 0xE000_ED0C;
const SYSRESETREQ: u32 = 0x05FA_0004;
const FLASH_WORD: u32 = 0x081E_0000;
const BOOTS: u32 = 0x2400_0100;
// Where the AIRCR store and the spin loop are in `boot_program`.
const RESET_REQUEST: u32 = CODE + 26;
const BOOT_SPIN: u32 = CODE + 30;

/// Counts its boots in AXI SRAM and stores the count of the first boot in flash. While the
/// count is below `limit` it asks for a system reset, then it enables interrupts and spins.
/// Until then they are masked.
fn boot_program(limit: u16) -> Vec<u16> {
    assemble(
        &[
            Raw(0xB672), // cpsid i
            Load(0, 0),
            Raw(0x6801), // ldr r1,[r0]
            Raw(0x3101), // adds r1,#1
            Raw(0x6001), // str r1,[r0]
            Raw(0x2901), // cmp r1,#1
            Raw(0xD101), // bne +2
            Load(4, 1),
            Raw(0x6021), // str r1,[r4]
            Raw(0x2900 | limit),
            Raw(0xDA02), // bge spin
            Load(2, 2),
            Load(3, 3),
            Raw(0x6013), // str r3,[r2]
            Raw(0xB662), // cpsie i
            Raw(SPIN_HERE),
        ],
        &[BOOTS, FLASH_WORD, AIRCR, SYSRESETREQ],
    )
}

fn boot_cpu(limit: u16) -> Cpu {
    let code = [boot_program(limit), COUNT_IN_AXI.to_vec()].concat();
    let handler = 2 * boot_program(limit).len() as u32;
    let image = image(&code, &[(5, handler)]);
    Cpu::new(&image, MemoryMap::new(), Irqs::new()).unwrap()
}

#[test]
fn a_program_that_resets_itself_boots_again() {
    let mut cpu = boot_cpu(3);
    cpu.run(200);
    assert_eq!(cpu.memory().read32(BOOTS), 3);
    assert_eq!(cpu.resets(), 2);
    assert_eq!(cpu.pc(), BOOT_SPIN);
}

#[test]
fn a_reset_keeps_time_and_counts_going() {
    let mut cpu = boot_cpu(2);
    cpu.run_until(100, Some(RESET_REQUEST));
    let (instructions, cycles) = (cpu.instruction_count(), cpu.cycle_count());
    cpu.step();
    assert_eq!(cpu.resets(), 1);
    assert_eq!(cpu.instruction_count(), instructions + 1);
    assert!(cpu.cycle_count() > cycles);
    assert_eq!(cpu.sp(), SP);
    assert_eq!(cpu.pc(), CODE);
}

#[test]
fn flash_survives_a_reset() {
    let mut cpu = boot_cpu(3);
    assert_eq!(cpu.read32(FLASH_WORD), 0xFFFF_FFFF);
    cpu.run(200);
    assert_eq!(cpu.resets(), 2);
    // Only the first boot stores it.
    assert_eq!(cpu.read32(FLASH_WORD), 1);
}

#[test]
fn the_host_can_reset_the_machine() {
    let mut cpu = cpu(&SPIN);
    cpu.run(10);
    cpu.reset();
    assert_eq!(cpu.resets(), 1);
    assert_eq!(cpu.pc(), CODE);
    assert_eq!(cpu.reg(4), 0);
}

#[test]
fn peripherals_reset_but_the_backup_domain_does_not() {
    const GPIOB_MODER: u32 = 0x5802_0400;
    const RCC_CR: u32 = 0x5802_4400;
    const RCC_BDCR: u32 = 0x5802_4470;
    const RCC_RSR: u32 = 0x5802_44D0;
    const RTC_PRER: u32 = 0x5800_4010;
    let code = assemble(
        &[
            Load(0, 0),
            Load(1, 1),
            Raw(STR_R1_R0),
            Load(0, 2),
            Load(1, 3),
            Raw(STR_R1_R0),
            Load(0, 4),
            Load(1, 5),
            Raw(STR_R1_R0),
            Load(0, 6),
            Load(1, 7),
            Raw(STR_R1_R0),
            Load(2, 8),
            Load(3, 9),
            Raw(0x6013), // str r3,[r2]
            Raw(SPIN_HERE),
        ],
        &[
            GPIOB_MODER,
            0x1234_5678,
            RCC_CR,
            0x0001_0083,
            RCC_BDCR,
            0x0000_8111,
            RTC_PRER,
            0x007F_00FF,
            AIRCR,
            SYSRESETREQ,
        ],
    );
    let mut memory = MemoryMap::new();
    memory
        .map_peripheral(
            GPIOB_MODER,
            GPIO_PORT_SIZE,
            Box::new(Gpio::new(1, SdSlot::new(), Ds3231Slot::default())),
        )
        .unwrap();
    memory
        .map_peripheral(RCC_BASE, RCC_SIZE, Box::new(Rcc::new(memory.clock())))
        .unwrap();
    memory
        .map_peripheral(RTC_BASE, RTC_SIZE, Box::new(Rtc::new(memory.clock())))
        .unwrap();
    let mut cpu = Cpu::new(&image(&code, &[]), memory, Irqs::new()).unwrap();
    while cpu.resets() == 0 {
        assert!(cpu.instruction_count() < 100);
        cpu.step();
    }
    let mut memory = cpu.memory();
    assert_eq!(memory.read32(GPIOB_MODER), 0xFFFF_FEBF);
    assert_eq!(memory.read32(RCC_CR), 0x0000_C1A7);
    assert_eq!(memory.read32(RCC_BDCR), 0x0000_8113);
    assert_eq!(memory.read32(RTC_PRER), 0x007F_00FF);
    assert_eq!(memory.read32(RCC_RSR), 0x0140_0000);
}

#[test]
fn the_interrupt_controller_starts_clean_after_a_reset() {
    let mut cpu = boot_cpu(2);
    cpu.run_until(100, Some(RESET_REQUEST));
    cpu.processor.nvic_write_iser(0, 1 << 5);
    cpu.processor.nvic_write_ispr(0, 1 << 5);
    cpu.step();
    assert_eq!(cpu.resets(), 1);
    assert_eq!(cpu.processor.nvic_read_iser(0), 0);
    assert_eq!(cpu.processor.nvic_read_ispr(0), 0);

    // Not enabled, so the handler does not run.
    cpu.irqs().raise(5);
    cpu.run(100);
    assert_eq!(cpu.memory().read32(0x2400_0000), 0);

    cpu.processor.nvic_write_iser(0, 1 << 5);
    cpu.run(100);
    assert_eq!(cpu.memory().read32(0x2400_0000), 1);
}

#[test]
fn systick_is_off_after_a_reset() {
    const SYST_CSR: u32 = 0xE000_E010;
    const SYST_RVR: u32 = 0xE000_E014;
    let mut cpu = boot_cpu(2);
    cpu.run_until(100, Some(RESET_REQUEST));
    cpu.processor.write32(SYST_RVR, 50).unwrap();
    cpu.processor.write32(SYST_CSR, 0b111).unwrap();
    cpu.step();
    assert_eq!(cpu.resets(), 1);
    assert_eq!(cpu.read32(SYST_CSR), 0);
    assert_eq!(cpu.read32(SYST_RVR), 0);
    // The vector table has no SysTick handler: one taken would fault.
    assert_eq!(cpu.run(1000), Stop::InstructionLimit);
    assert_eq!(cpu.pc(), BOOT_SPIN);
}

#[test]
fn queued_flash_ops_and_raised_interrupts_are_dropped_by_a_reset() {
    let mut cpu = boot_cpu(2);
    cpu.run_until(100, Some(RESET_REQUEST));
    cpu.irqs().raise(5);
    cpu.memory().flash_ops().erase(FLASH_WORD, 0x2_0000);
    cpu.step();
    assert_eq!(cpu.resets(), 1);
    assert_eq!(cpu.read32(FLASH_WORD), 1);
    assert_eq!(cpu.processor.nvic_read_ispr(0), 0);
}

// The core locks up when the HardFault handler itself faults (B1.5.15). Once it has, a run must
// return and say so, not spin: a locked step executes nothing, so the instruction count stands
// still. The Cpu is built inside the thread (it is not Send) and the test waits with a timeout.
#[test]
fn a_run_after_a_lockup_returns_and_reports_it() {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // udf at the reset handler, and udf as the HardFault handler (vector 3)
        let mut words = vec![0u32; 64];
        words[0] = SP;
        words[1] = CODE | 1;
        words[3] = (CODE + 2) | 1;
        let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        bytes.extend([0xDE00_u16, 0xDE00].iter().flat_map(|h| h.to_le_bytes()));
        let image = Firmware::from_bytes(bytes).unwrap();
        let mut cpu = Cpu::new(&image, MemoryMap::new(), Irqs::new()).unwrap();
        let mut stops = Vec::new();
        for _ in 0..4 {
            stops.push(cpu.run(1_000_000));
        }
        let locked = cpu.is_locked_up();
        let _ = sender.send((stops, locked));
    });
    let (stops, locked) = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("a run after a lockup must return");
    assert!(locked);
    let descriptions: Vec<&str> = stops
        .iter()
        .map(|stop| match stop {
            Stop::Fault(fault) => fault.description.as_str(),
            other => panic!("expected a fault, got {other:?}"),
        })
        .collect();
    // 1: the UDF, escalated to HardFault; 2: the UDF in the handler, the lockup trap, once; then
    // the locked core is reported, not stepped
    assert!(descriptions[0].contains("UndefInstr"), "{descriptions:?}");
    assert!(
        descriptions[1].starts_with("lockup trap"),
        "{descriptions:?}"
    );
    assert!(
        descriptions[2].contains("core locked up"),
        "{descriptions:?}"
    );
    assert!(
        descriptions[3].contains("core locked up"),
        "{descriptions:?}"
    );
}

// An NMI pended at a lockup of priority -1 (the HardFault handler faulted) leaves it (B1-555) and
// a run steps it in: the NMI handler runs. Nothing in the machine pends an NMI today; this is the
// core's rule.
#[test]
fn a_run_takes_an_nmi_out_of_a_lockup() {
    use zmu_cortex_m::core::exception::{Exception, ExceptionHandling};
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    words[2] = (CODE + 4) | 1; // NMI
    words[3] = (CODE + 2) | 1; // HardFault
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    // udf; udf (the HardFault handler); movs r4,#7; b . (the NMI handler)
    bytes.extend(
        [0xDE00_u16, 0xDE00, 0x2407, 0xE7FE]
            .iter()
            .flat_map(|h| h.to_le_bytes()),
    );
    let image = Firmware::from_bytes(bytes).unwrap();
    let mut cpu = Cpu::new(&image, MemoryMap::new(), Irqs::new()).unwrap();
    assert!(matches!(cpu.run(100), Stop::Fault(_)));
    assert!(matches!(cpu.run(100), Stop::Fault(_)));
    assert!(cpu.is_locked_up());
    cpu.processor.set_exception_pending(Exception::NMI);
    let stop = cpu.run(100);
    assert!(!cpu.is_locked_up(), "{stop:?}");
    assert_eq!(cpu.reg(4), 7);
}

// A reset, the guest's included, loads VTOR from the boot address: the flash base.
#[test]
fn a_reset_puts_vtor_back_at_the_flash_base() {
    let mut cpu = cpu(&ARITH);
    cpu.processor.vtor = 0x2000_0000;
    cpu.reset();
    assert_eq!(cpu.processor.vtor, FLASH_BASE);
}

// A machine with the clock mapped and the profile's flash the guest wrote to.
fn machine_for(profile: &'static Profile) -> Cpu {
    let firmware = image(&THREE, &[]).with_profile(profile);
    Cpu::new(&firmware, cmm2_memory(&Irqs::new()), Irqs::new()).unwrap()
}

// A distinctive word for an address, so that a byte that lands in the wrong place shows.
fn tag(addr: u32) -> u32 {
    addr.rotate_left(7) ^ 0x5A5A_C3C3
}

fn write_tags(cpu: &mut Cpu, addrs: &[u32]) {
    for &addr in addrs {
        cpu.processor.write32(addr, tag(addr)).unwrap();
    }
}

// The first and last word of each region of the profile.
fn region_edges(profile: &Profile) -> Vec<u32> {
    let edges = |r: &Region| [r.addr, r.addr + r.len - 4];
    profile.regions.iter().flat_map(edges).collect()
}

#[test]
fn every_region_of_each_profile_is_saved_and_loaded_in_a_new_machine() {
    for profile in [&B5, &RC6] {
        let mut first = machine_for(profile);
        let edges = region_edges(profile);
        write_tags(&mut first, &edges);
        let state = first.persistent().unwrap();
        assert_eq!(state.len(), profile.persistent_size(), "{}", profile.name);

        let mut second = machine_for(profile);
        second.load_persistent(&state).unwrap();
        for &addr in &edges {
            assert_eq!(second.read32(addr), tag(addr), "{} {addr:#X}", profile.name);
        }
        assert_eq!(second.persistent().unwrap(), state);
    }
}

#[test]
fn the_32_byte_block_inside_the_image_is_saved_first_and_survives_a_load() {
    for (profile, block) in [(&B5, 0x080F_8540u32), (&RC6, 0x080F_6F00)] {
        let mut first = machine_for(profile);
        first.processor.write32(block, 0x1111_2222).unwrap();
        first.processor.write32(block + 28, 0x3333_4444).unwrap();
        let state = first.persistent().unwrap();
        assert_eq!(state[..4], 0x1111_2222u32.to_le_bytes());
        assert_eq!(state[28..32], 0x3333_4444u32.to_le_bytes());

        let mut second = machine_for(profile);
        second.load_persistent(&state).unwrap();
        assert_eq!(second.read32(block), 0x1111_2222);
        assert_eq!(second.read32(block + 28), 0x3333_4444);
        // And not a word past it.
        assert_eq!(second.read32(block + 32), 0xFFFF_FFFF);
    }
}

#[test]
fn rc6_leaves_the_firmware_code_beside_its_options_out_of_the_file_and_alone_on_a_load() {
    // Code in the same sector as the options, and in the sector before the program flash.
    let code = [0x0814_1000, 0x0815_8000, 0x0815_FFFC];
    let mut first = machine_for(&RC6);
    write_tags(&mut first, &code);
    write_tags(&mut first, &region_edges(&RC6));
    let state = first.persistent().unwrap();
    for &addr in &code {
        let word = tag(addr).to_le_bytes();
        assert!(
            !state.windows(4).any(|w| w == word),
            "{addr:#X} is in the file"
        );
    }

    // A machine with newer code in those places keeps it.
    let mut second = machine_for(&RC6);
    for &addr in &code {
        second.processor.write32(addr, !tag(addr)).unwrap();
    }
    second.load_persistent(&state).unwrap();
    for &addr in &code {
        assert_eq!(second.read32(addr), !tag(addr), "{addr:#X}");
    }
    assert_eq!(second.read32(0x0814_0000), tag(0x0814_0000));
}

// A b5 file from before the 32-byte block was kept: the user flash, then the clock.
fn old_b5_file(tail: usize) -> Vec<u8> {
    let mut bytes = vec![0xFF; FLASH_PART - BLOCK + tail];
    bytes[..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    bytes[FLASH_PART - BLOCK..FLASH_PART - BLOCK + 8].fill(0);
    bytes
}

#[test]
fn old_b5_files_without_the_block_still_load_and_get_a_block_of_zeros() {
    // 917,512 (no DS3231), 917,520 (the first DS3231 version) and 917,522 bytes.
    for (len, tail) in [(917_512, 8), (917_520, 16), (917_522, 18)] {
        let mut file = old_b5_file(tail);
        assert_eq!(file.len(), len);
        if tail == 18 {
            file[len - 2..].copy_from_slice(&[1, 0x88]);
        }
        let mut cpu = machine_for(&B5);
        // Whatever was there, the firmware must not find FF, or it takes its first-start path.
        cpu.processor.write32(0x080F_8540, 0xABCD_EF01).unwrap();
        cpu.processor
            .write32(0x080F_8540 + 28, 0xABCD_EF01)
            .unwrap();

        cpu.load_persistent(&file).unwrap();

        assert_eq!(cpu.read32(USER_FLASH_BASE), 0x1234_5678, "{len}");
        for word in 0..8 {
            assert_eq!(cpu.read32(0x080F_8540 + word * 4), 0, "{len} word {word}");
        }
        // Saved again, it is the new form, with the block first.
        let saved = cpu.persistent().unwrap();
        assert_eq!(saved[..BLOCK], [0; BLOCK], "{len}");
        assert_eq!(
            saved[BLOCK..BLOCK + 4],
            0x1234_5678u32.to_le_bytes(),
            "{len}"
        );
    }
}

#[test]
fn rc6_has_no_files_from_before_its_block() {
    let mut cpu = machine_for(&RC6);
    let old = vec![0xFF; RC6.persistent_size() - BLOCK];
    assert!(matches!(
        cpu.load_persistent(&old),
        Err(PersistentError::Size(_))
    ));
}

#[test]
fn a_file_of_any_other_size_for_the_profile_is_refused_and_nothing_is_loaded() {
    // Each profile's own sizes load; the other's does not, nor does one a word off.
    let cases = [
        (&B5, RC6.persistent_size()),
        (&B5, B5.persistent_size() + 4),
        (&B5, 0),
        (&RC6, B5.persistent_size()),
        (&RC6, RC6.persistent_size() + 4),
        (&RC6, RC6.persistent_size() - 4),
    ];
    for (profile, len) in cases {
        let mut cpu = machine_for(profile);
        let mut file = vec![0; len];
        if len >= 4 {
            file[..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        }
        let error = cpu.load_persistent(&file).unwrap_err();
        assert_eq!(
            error,
            PersistentError::Size(PersistentSizeError { got: len, profile })
        );
        assert!(error.to_string().contains(profile.name), "{error}");
        assert_eq!(cpu.read32(profile.regions[0].addr), 0xFFFF_FFFF);
    }
}

#[test]
fn an_image_with_no_profile_has_no_settings_layout() {
    let mut cpu = Cpu::new(
        &Firmware::from_bytes(image(&THREE, &[]).image().to_vec()).unwrap(),
        cmm2_memory(&Irqs::new()),
        Irqs::new(),
    )
    .unwrap();
    assert_eq!(cpu.profile(), None);
    assert_eq!(cpu.persistent(), Err(NoLayout));
    let error = cpu.load_persistent(&[0; 100]).unwrap_err();
    assert_eq!(error, PersistentError::NoLayout(NoLayout));
    let message = error.to_string();
    assert!(message.contains("no settings layout"), "{message}");
    assert!(message.contains("issue 82"), "{message}");
}

#[test]
fn the_size_error_says_when_the_file_is_the_size_of_another_releases() {
    let b5_file = B5.persistent_size();
    let message = PersistentSizeError {
        got: b5_file,
        profile: &RC6,
    }
    .to_string();
    assert!(message.contains("another release"), "{message}");
    assert!(message.contains("7.00.00b5"), "{message}");
    let rc6_file = RC6.persistent_size() + STATE_SIZE;
    let message = PersistentSizeError {
        got: rc6_file,
        profile: &B5,
    }
    .to_string();
    assert!(message.contains("7.00.00RC6"), "{message}");
    // A size that is nobody's says nothing of the kind.
    let message = PersistentSizeError {
        got: 3,
        profile: &B5,
    }
    .to_string();
    assert!(!message.contains("another release"), "{message}");
}

// —— GuestInstr::shape: the operation vocabulary the block builder classifies
// against, and the SP/PC operand fact. These build the core's decoded forms directly — the
// second route — so the mapping is pinned independently of any fetch.

fn shape_of(instruction: Instruction) -> InstrShape {
    GuestInstr(instruction).shape()
}

#[test]
fn the_shape_map_names_every_operation_of_the_builders_vocabulary() {
    use zmu_cortex_m::core::instruction::*;
    let cases = [
        (
            Instruction::MOV_reg {
                params: Reg2Params {
                    rd: Reg::R0,
                    rm: Reg::R1,
                    setflags: SetFlags::False,
                },
                thumb32: false,
            },
            InstrOp::Mov,
        ),
        (
            Instruction::MVN_imm {
                params: RegImmCarryParams {
                    rd: Reg::R2,
                    imm32: Imm32Carry::NoCarry { imm32: 7 },
                    setflags: SetFlags::False,
                },
            },
            InstrOp::Mvn,
        ),
        (
            Instruction::ADD_sp_reg {
                params: Reg2ShiftParams {
                    rd: Reg::R8,
                    rm: Reg::R1,
                    shift_t: SRType::LSL,
                    shift_n: 0,
                    setflags: SetFlags::NotInITBlock,
                },
                thumb32: false,
            },
            InstrOp::Add,
        ),
        (
            Instruction::SUB_imm {
                params: Reg2ImmParams {
                    rd: Reg::SP,
                    rn: Reg::SP,
                    imm32: 8,
                    setflags: SetFlags::False,
                },
                thumb32: false,
            },
            InstrOp::Sub,
        ),
        (
            Instruction::RSB_imm {
                params: Reg2ImmParams {
                    rd: Reg::R0,
                    rn: Reg::R0,
                    imm32: 0,
                    setflags: SetFlags::True,
                },
                thumb32: false,
            },
            InstrOp::Rsb,
        ),
        (
            Instruction::ADC_imm {
                params: Reg2ImmParams {
                    rd: Reg::R1,
                    rn: Reg::R2,
                    imm32: 1,
                    setflags: SetFlags::False,
                },
            },
            InstrOp::Adc,
        ),
        (
            Instruction::SBC_reg {
                params: Reg3ShiftParams {
                    rd: Reg::R10,
                    rn: Reg::R10,
                    rm: Reg::R10,
                    shift_t: SRType::LSL,
                    shift_n: 1,
                    setflags: SetFlags::False,
                },
                thumb32: true,
            },
            InstrOp::Sbc,
        ),
        (
            Instruction::AND_imm {
                params: Reg2ImmCarryParams {
                    rd: Reg::R0,
                    rn: Reg::R1,
                    imm32: Imm32Carry::Carry {
                        imm32_c0: (1, false),
                        imm32_c1: (1, true),
                    },
                    setflags: false,
                },
            },
            InstrOp::And,
        ),
        (
            Instruction::ORR_reg {
                params: Reg3ShiftParams {
                    rd: Reg::R0,
                    rn: Reg::R1,
                    rm: Reg::R2,
                    shift_t: SRType::LSL,
                    shift_n: 0,
                    setflags: SetFlags::False,
                },
                thumb32: false,
            },
            InstrOp::Orr,
        ),
        (
            Instruction::EOR_imm {
                params: Reg2ImmCarryParams {
                    rd: Reg::R0,
                    rn: Reg::R1,
                    imm32: Imm32Carry::NoCarry { imm32: 2 },
                    setflags: false,
                },
            },
            InstrOp::Eor,
        ),
        (
            Instruction::BIC_reg {
                params: Reg3ShiftParams {
                    rd: Reg::R3,
                    rn: Reg::R4,
                    rm: Reg::R5,
                    shift_t: SRType::LSL,
                    shift_n: 0,
                    setflags: SetFlags::False,
                },
                thumb32: false,
            },
            InstrOp::Bic,
        ),
        (
            Instruction::ORN_imm {
                params: Reg2ImmCarryParams {
                    rd: Reg::R1,
                    rn: Reg::R2,
                    imm32: Imm32Carry::NoCarry { imm32: 1 },
                    setflags: false,
                },
            },
            InstrOp::Orn,
        ),
        (
            Instruction::TST_imm {
                params: RegImmCarryNoSetFlagsParams {
                    rn: Reg::R0,
                    imm32: Imm32Carry::NoCarry { imm32: 3 },
                },
            },
            InstrOp::Tst,
        ),
        (
            Instruction::TEQ_reg {
                params: Reg2ShiftNoSetFlagsParams {
                    rn: Reg::R1,
                    rm: Reg::R3,
                    shift_t: SRType::LSL,
                    shift_n: 0,
                },
            },
            InstrOp::Teq,
        ),
        (
            Instruction::CMP_imm {
                params: RegImmParams {
                    r: Reg::R0,
                    imm32: 3,
                },
                thumb32: false,
            },
            InstrOp::Cmp,
        ),
        (
            Instruction::CMN_reg {
                params: Reg2ShiftNoSetFlagsParams {
                    rn: Reg::R12,
                    rm: Reg::R1,
                    shift_t: SRType::LSL,
                    shift_n: 1,
                },
                thumb32: true,
            },
            InstrOp::Cmn,
        ),
        (
            Instruction::LSR_imm {
                params: Reg2ShiftNParams {
                    rd: Reg::R0,
                    rm: Reg::R4,
                    shift_n: 1,
                    setflags: SetFlags::NotInITBlock,
                },
                thumb32: false,
            },
            InstrOp::Shift,
        ),
        (
            Instruction::ROR_reg {
                params: Reg3Params {
                    rd: Reg::R1,
                    rn: Reg::R2,
                    rm: Reg::R3,
                    setflags: SetFlags::False,
                },
                thumb32: true,
            },
            InstrOp::Shift,
        ),
        (
            Instruction::MOVT {
                params: MovtParams {
                    rd: Reg::R1,
                    imm16: 1234,
                },
            },
            InstrOp::Movt,
        ),
        (Instruction::NOP { thumb32: false }, InstrOp::Nop),
        (
            Instruction::B_t24 {
                imm32: -4,
                thumb32: false,
            },
            InstrOp::Branch,
        ),
        (
            Instruction::B_t13 {
                params: CondBranchParams {
                    cond: zmu_cortex_m::core::condition::Condition::EQ,
                    imm32: 0,
                },
                thumb32: false,
            },
            InstrOp::BranchCond,
        ),
        (Instruction::BL { imm32: 8 }, InstrOp::BranchLink),
        (Instruction::BX { rm: Reg::LR }, InstrOp::BranchExchange),
        (
            Instruction::BLX { rm: Reg::R0 },
            InstrOp::BranchLinkRegister,
        ),
        (
            Instruction::CBZ {
                params: ParamsRegImm32 {
                    rn: Reg::R0,
                    imm32: 0,
                },
            },
            InstrOp::CompareZero,
        ),
        (
            Instruction::CBNZ {
                params: ParamsRegImm32 {
                    rn: Reg::R0,
                    imm32: 4,
                },
            },
            InstrOp::CompareNonZero,
        ),
    ];
    for (index, (instruction, want)) in cases.into_iter().enumerate() {
        let shape = shape_of(instruction);
        assert_eq!(
            shape.op, want,
            "case {index} ({instruction}) must read as {want:?}, got {:?}",
            shape.op
        );
    }
}

#[test]
fn the_shape_reports_naming_operands_of_data_forms_and_branch_targets() {
    use zmu_cortex_m::core::instruction::*;
    // Mov naming SP as a source, and as a destination.
    let mov_rm_sp = Instruction::MOV_reg {
        params: Reg2Params {
            rd: Reg::R0,
            rm: Reg::SP,
            setflags: SetFlags::False,
        },
        thumb32: false,
    };
    assert!(shape_of(mov_rm_sp).names_sp_or_pc, "mov r0, sp names SP");
    let mov_rd_sp = Instruction::MOV_imm {
        params: RegImmCarryParams {
            rd: Reg::SP,
            imm32: Imm32Carry::NoCarry { imm32: 0 },
            setflags: SetFlags::False,
        },
        thumb32: false,
    };
    assert!(shape_of(mov_rd_sp).names_sp_or_pc, "mov imm to SP names SP");
    // A compare whose shifted second operand is PC.
    let cmp_rm_pc = Instruction::CMP_reg {
        params: Reg2ShiftNoSetFlagsParams {
            rn: Reg::R11,
            rm: Reg::PC,
            shift_t: SRType::LSL,
            shift_n: 0,
        },
        thumb32: false,
    };
    assert!(shape_of(cmp_rm_pc).names_sp_or_pc, "cmp r11, pc names PC");
    // The plain forms say no.
    let plain = Instruction::ADD_reg {
        params: Reg3ShiftParams {
            rd: Reg::R1,
            rn: Reg::R2,
            rm: Reg::R3,
            shift_t: SRType::LSL,
            shift_n: 0,
            setflags: SetFlags::False,
        },
        thumb32: false,
    };
    assert!(!shape_of(plain).names_sp_or_pc, "r1-r3 name neither");
    // The SP-named add form (`add rd, SP, rm`) names SP by construction, whatever its
    // rd and rm are.
    let add_sp_form = Instruction::ADD_sp_reg {
        params: Reg2ShiftParams {
            rd: Reg::R8,
            rm: Reg::R1,
            shift_t: SRType::LSL,
            shift_n: 0,
            setflags: SetFlags::NotInITBlock,
        },
        thumb32: false,
    };
    assert!(
        shape_of(add_sp_form).names_sp_or_pc,
        "add rd, SP, rm names SP by construction"
    );
    // MOVT writing SP names SP: section 5 keeps every form writing SP out.
    let movt_sp = Instruction::MOVT {
        params: MovtParams {
            rd: Reg::SP,
            imm16: 0,
        },
    };
    assert!(shape_of(movt_sp).names_sp_or_pc, "movt to SP names SP");
    // BX and BLX report the register they branch to: the fact is the same operand fact,
    // and the builder — not the shape — decides what a naming branch means (refused, for
    // the PC-read and context reasons recorded on the builder's branch arm). A plain
    // target register says no; NOP names no register.
    assert!(
        shape_of(Instruction::BX { rm: Reg::SP }).names_sp_or_pc,
        "bx sp names SP as its target register"
    );
    assert!(
        shape_of(Instruction::BX { rm: Reg::PC }).names_sp_or_pc,
        "bx pc names PC as its target register"
    );
    assert!(
        shape_of(Instruction::BLX { rm: Reg::SP }).names_sp_or_pc,
        "blx sp names SP as its target register"
    );
    assert!(
        !shape_of(Instruction::BX { rm: Reg::LR }).names_sp_or_pc,
        "bx lr names neither"
    );
    assert!(
        !shape_of(Instruction::NOP { thumb32: false }).names_sp_or_pc,
        "NOP names no register"
    );
}

#[test]
fn operations_outside_the_vocabulary_read_as_other() {
    use zmu_cortex_m::core::instruction::*;
    let cases: [Instruction; 8] = [
        Instruction::LDR_lit {
            params: RegImm32AddParams {
                rt: Reg::R0,
                imm32: 4,
                add: true,
            },
            thumb32: false,
        },
        Instruction::PUSH {
            registers: Default::default(),
            thumb32: false,
        },
        Instruction::MUL {
            params: Reg3Params {
                rd: Reg::R1,
                rn: Reg::R2,
                rm: Reg::R3,
                setflags: SetFlags::False,
            },
            thumb32: true,
        },
        Instruction::RRX {
            params: Reg2Params {
                rd: Reg::R1,
                rm: Reg::R2,
                setflags: SetFlags::False,
            },
        },
        Instruction::ADR {
            params: RegImmParams {
                r: Reg::R0,
                imm32: 4,
            },
            thumb32: false,
        },
        Instruction::SVC { imm32: 0 },
        Instruction::CPS {
            im: false,
            affect_pri: true,
            affect_fault: false,
        },
        Instruction::UDF {
            imm32: 0,
            opcode: zmu_cortex_m::core::thumb::ThumbCode::Thumb16 { opcode: 0xde00 },
            thumb32: false,
        },
    ];
    for (index, instruction) in cases.into_iter().enumerate() {
        assert_eq!(
            shape_of(instruction).op,
            InstrOp::Other,
            "case {index} ({instruction}) must read as Other"
        );
    }
}

/// The cycles of each instruction of `code` in turn.
fn step_cycles(code: &[u16], instructions: usize) -> Vec<u64> {
    let mut cpu = cpu(code);
    (0..instructions)
        .map(|_| {
            let before = cpu.cycle_count();
            assert!(cpu.step().is_none());
            cpu.cycle_count() - before
        })
        .collect()
}

#[test]
fn a_load_costs_what_the_data_side_says() {
    // mov.w r1, #0x24000000; ldr r0, [r1]; ldr r0, [r1]: AXI RAM with the data cache off
    let off = step_cycles(&[0xF04F, 0x5110, 0x6808, 0x6808], 3);
    assert_eq!(off[1], 2 + 5);
    assert_eq!(off[2], 2 + 5);
}

#[test]
fn a_write_of_ccr_turns_the_data_cache_on() {
    // movw r2, #0xed14; movt r2, #0xe000; mov.w r3, #0x10000; str r3, [r2]; then as above
    let on = step_cycles(
        &[
            0xF64E, 0x5214, 0xF2CE, 0x0200, 0xF44F, 0x3380, 0x6013, 0xF04F, 0x5110, 0x6808, 0x6808,
        ],
        7,
    );
    // the first load fetches the line and waits for its first part (7.3), the second finds it
    assert_eq!(on[5], 2 + 7);
    assert_eq!(on[6], 2);
}

#[test]
fn a_system_reset_turns_the_data_cache_off_again() {
    // as above, up to the write of CCR
    let mut cpu = cpu(&[0xF64E, 0x5214, 0xF2CE, 0x0200, 0xF44F, 0x3380, 0x6013]);
    for _ in 0..4 {
        assert!(cpu.step().is_none());
    }
    // a load of AXI RAM: 7 for the line's first part with the cache on, 5 for the word with it off
    let load = |cpu: &Cpu, now| {
        let data = cpu.memory().data_side();
        data.access(0x2400_0000, 4, false, now, 0)
    };
    assert_eq!(load(&cpu, 1000), 7);
    cpu.reset();
    assert_eq!(load(&cpu, 2000), 5);
}
