//! The lockstep harness on small Thumb programs assembled by hand, as the core's own tests
//! assemble them: two machines from the same image, one under the interpreter and one under a
//! JIT strategy, either the stub, which steps everything, or the real `Jit`.
//!
//! Each planted mutation must be caught at the boundary it was planted at, and the report must
//! name the field. The offsets and opcodes were checked with the core's tests.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cmm2_core::oracle::{Config, Difference, FaultRegister, Lockstep, Mutation};
use cmm2_core::{
    Clock, Cpu, ExecutionStrategy, FLASH_BASE, FLASH_REGS_BASE, FLASH_REGS_SIZE, Fault, Firmware,
    FlashController, Irqs, MemoryMap, Peripheral, Stop,
};
use cmm2_jit::{Counters, Jit, Stub};

#[path = "lockstep/programs.rs"]
mod programs;

const CODE: u32 = FLASH_BASE + 0x100;
const SP: u32 = 0x2000_8000;

// movs r0,#5; adds r0,#2; b .
const ARITH: [u16; 3] = [0x2005, 0x3002, 0xE7FE];
// movs r0,#0xff; adds r0,#1; b . leaves the carry set.
const CARRY: [u16; 3] = [0x20FF, 0x3001, 0xE7FE];
// Stores 0xCAFE_F00D to AXI SRAM, SDRAM and DTCM, then loads it back from DTCM into r4.
const STORES: [u16; 12] = [
    0xF04F, 0x5110, 0xF04F, 0x4250, 0xF04F, 0x5300, 0x4802, 0x6008, 0x6010, 0x6018, 0x681C, 0xE7FE,
];
const STORES_POOL: [u16; 2] = [0xF00D, 0xCAFE];
// Writes 42 to 0x5802_4400 (at +4), then reads it back (at +6).
const PERIPHERAL: [u16; 8] = [
    0x4902, 0x202A, 0x6008, 0x680A, 0xE7FE, 0x0000, 0x4400, 0x5802,
];
const UNDEFINED: [u16; 1] = [0xDE00];

/// A vector table (initial SP, reset into `CODE`) followed by the code.
fn image(code: &[u16]) -> Firmware {
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    bytes.extend(code.iter().flat_map(|half| half.to_le_bytes()));
    Firmware::from_bytes(bytes).unwrap()
}

/// A machine laid out like every other: the core's own memory and the register stubs over the
/// peripheral space, so a device access is recorded.
fn machine(firmware: &Firmware) -> Cpu {
    let irqs = Irqs::new();
    let mut memory = MemoryMap::new();
    memory.map_unmodelled_peripherals().unwrap();
    Cpu::new(firmware, memory, irqs).unwrap()
}

/// The interpreter's machine and the JIT's, built from the same image.
fn lockstep(code: &[u16]) -> Lockstep<Stub> {
    let firmware = image(code);
    Lockstep::new(
        machine(&firmware),
        machine(&firmware),
        Stub,
        Config::default(),
    )
}

#[test]
fn the_two_machines_agree_on_a_short_program() {
    let mut pair = lockstep(&ARITH);
    let report = pair.run(9).expect("no difference");
    assert_eq!(report.instructions, 9);
    assert_eq!(report.blocks, 9);
    assert_eq!(report.stop, Stop::InstructionLimit);
    assert_eq!(pair.interpreter().reg(0), 7);
    assert_eq!(pair.jit().reg(0), 7);
    assert_eq!(pair.interpreter().cycle_count(), pair.jit().cycle_count());
}

#[test]
fn the_two_machines_agree_on_ram_stores() {
    let mut code = STORES.to_vec();
    code.extend(STORES_POOL);
    let mut pair = lockstep(&code);
    pair.run(20).expect("no difference");
    assert_eq!(pair.jit().reg(4), 0xCAFE_F00D);
}

#[test]
fn the_two_machines_agree_on_device_accesses() {
    let mut pair = lockstep(&PERIPHERAL);
    let report = pair.run(10).expect("no difference");
    assert_eq!(report.device_accesses, 2);
}

#[test]
fn the_two_machines_agree_on_the_flags() {
    let mut pair = lockstep(&CARRY);
    pair.run(6).expect("no difference");
}

#[test]
fn the_two_machines_fault_in_the_same_way() {
    let mut pair = lockstep(&UNDEFINED);
    let report = pair.run(10).expect("no difference");
    assert!(matches!(report.stop, Stop::Fault(_)), "{:?}", report.stop);
}

/// Runs one instruction with `mutation` planted in the JIT-side machine after it, and returns
/// the difference the harness reports at that boundary. One instruction, so that a state change
/// cannot reach the next block and be caught for the wrong reason.
fn planted(mutation: Mutation) -> Difference {
    let mut pair = lockstep(&ARITH);
    pair.mutate_after_blocks(1, mutation);
    let difference = pair.run(1).unwrap_err();
    assert_eq!(difference.at_instruction, 1);
    difference
}

#[test]
fn a_flipped_register_bit_is_caught_at_its_boundary() {
    let text = planted(Mutation::Register { index: 9, bit: 5 }).to_string();
    assert!(text.contains("r9"), "{text}");
    assert!(text.contains("0x00000020"), "{text}");
}

#[test]
fn a_flipped_flag_is_caught_and_named() {
    let text = planted(Mutation::Flag { bit: 30 }).to_string();
    assert!(text.contains("xPSR.Z"), "{text}");
}

#[test]
fn a_changed_it_state_is_caught() {
    let text = planted(Mutation::ItState(0b0000_1000)).to_string();
    assert!(text.contains("IT state"), "{text}");
}

#[test]
fn a_changed_cycle_count_is_caught() {
    let text = planted(Mutation::CycleCount).to_string();
    assert!(text.contains("cycle count"), "{text}");
}

#[test]
fn a_changed_ram_byte_is_caught_with_its_address() {
    let text = planted(Mutation::Ram { addr: 0x2000_0001 }).to_string();
    assert!(text.contains("RAM byte at 0x20000001"), "{text}");
}

// The byte above is in DTCM, which has a comparison of its own; this one is in a `MemoryMap`
// region (AXI SRAM), which only the comparison of the regions can see, and at an offset, so the
// reported address has to be the base plus the offset.
#[test]
fn a_changed_ram_byte_in_a_memory_region_is_caught() {
    let text = planted(Mutation::Ram { addr: 0x2400_0040 }).to_string();
    assert!(text.contains("RAM byte at 0x24000040"), "{text}");
}

#[test]
fn one_extra_device_access_is_caught() {
    let text = planted(Mutation::DeviceAccess).to_string();
    assert!(text.contains("device access 0"), "{text}");
}

// A device access with the same address, size and pc but a different value. The two logs have
// the same length, so only the comparison of the entries can see it.
#[test]
fn a_changed_device_access_value_is_caught() {
    let mut pair = lockstep(&PERIPHERAL);
    pair.mutate_after_blocks(3, Mutation::DeviceAccessValue);
    let difference = pair.run(3).unwrap_err();
    assert_eq!(difference.at_instruction, 3);
    let text = difference.to_string();
    assert!(text.contains("device access 0"), "{text}");
    assert!(text.contains("value 0x2a"), "{text}");
    assert!(text.contains("value 0x2b"), "{text}");
}

#[test]
fn a_changed_program_counter_is_caught() {
    let text = planted(Mutation::Pc).to_string();
    assert!(text.contains("pc is"), "{text}");
}

#[test]
fn a_changed_link_register_is_caught() {
    let text = planted(Mutation::Lr { bit: 3 }).to_string();
    assert!(text.contains("lr is"), "{text}");
}

#[test]
fn a_changed_main_stack_pointer_is_caught() {
    let text = planted(Mutation::Msp { bit: 4 }).to_string();
    assert!(text.contains("msp is"), "{text}");
}

#[test]
fn a_changed_process_stack_pointer_is_caught() {
    let text = planted(Mutation::Psp { bit: 4 }).to_string();
    assert!(text.contains("psp is"), "{text}");
}

#[test]
fn a_changed_fp_register_is_caught() {
    let text = planted(Mutation::FpRegister { index: 3, bit: 2 }).to_string();
    assert!(text.contains("s3 is"), "{text}");
}

#[test]
fn a_changed_fpscr_is_caught() {
    let text = planted(Mutation::Fpscr { bit: 26 }).to_string();
    assert!(text.contains("FPSCR is"), "{text}");
}

#[test]
fn a_changed_systick_current_value_is_caught() {
    let text = planted(Mutation::SystCvr { bit: 5 }).to_string();
    assert!(text.contains("SysTick current value is"), "{text}");
}

#[test]
fn a_changed_systick_control_is_caught() {
    let text = planted(Mutation::SystCsr { bit: 2 }).to_string();
    assert!(text.contains("SysTick control is"), "{text}");
}

#[test]
fn a_changed_dwt_counter_is_caught() {
    let text = planted(Mutation::DwtCycleCounter { bit: 7 }).to_string();
    assert!(text.contains("DWT cycle counter is"), "{text}");
}

#[test]
fn a_changed_pending_exception_count_is_caught() {
    let text = planted(Mutation::PendingCount).to_string();
    assert!(text.contains("pending-exception count is"), "{text}");
}

#[test]
fn a_changed_fault_register_is_caught() {
    for (register, name) in [
        (FaultRegister::Cfsr, "CFSR"),
        (FaultRegister::Hfsr, "HFSR"),
        (FaultRegister::Dfsr, "DFSR"),
        (FaultRegister::Mmfar, "MMFAR"),
        (FaultRegister::Bfar, "BFAR"),
        (FaultRegister::Afsr, "AFSR"),
    ] {
        let text = planted(Mutation::FaultRegister { register, bit: 9 }).to_string();
        assert!(text.contains(name), "{text}");
    }
}

#[test]
fn a_change_to_sleeping_is_caught() {
    let text = planted(Mutation::Sleeping).to_string();
    assert!(text.contains("sleeping is"), "{text}");
}

#[test]
fn a_change_to_running_is_caught() {
    let text = planted(Mutation::Running).to_string();
    assert!(text.contains("running is"), "{text}");
}

#[test]
fn a_change_to_the_reset_request_is_caught() {
    let text = planted(Mutation::SystemResetRequested).to_string();
    assert!(text.contains("system reset requested is"), "{text}");
}

#[test]
fn a_change_to_the_execution_priority_is_caught() {
    let text = planted(Mutation::ExecutionPriority).to_string();
    assert!(text.contains("execution priority is"), "{text}");
}

// The core exposes the masks, CONTROL and the mode read-only, so these five plants record the
// value the comparison reads for the JIT side instead of changing the machine; the comparison
// that catches them is the shipped one.
#[test]
fn a_changed_primask_is_caught() {
    let text = planted(Mutation::Primask).to_string();
    assert!(text.contains("PRIMASK is"), "{text}");
}

#[test]
fn a_changed_faultmask_is_caught() {
    let text = planted(Mutation::Faultmask).to_string();
    assert!(text.contains("FAULTMASK is"), "{text}");
}

#[test]
fn a_changed_basepri_is_caught() {
    let text = planted(Mutation::Basepri).to_string();
    assert!(text.contains("BASEPRI is"), "{text}");
}

#[test]
fn a_changed_control_is_caught() {
    let text = planted(Mutation::Control).to_string();
    assert!(text.contains("CONTROL is"), "{text}");
}

#[test]
fn a_changed_mode_is_caught() {
    let text = planted(Mutation::HandlerMode).to_string();
    assert!(text.contains("handler mode is"), "{text}");
}

#[test]
fn a_changed_instruction_count_is_caught() {
    let text = planted(Mutation::InstructionCount).to_string();
    assert!(text.contains("instruction count is"), "{text}");
}

#[test]
fn a_changed_pending_exception_is_caught() {
    let text = planted(Mutation::PendingException { number: 15 }).to_string();
    assert!(text.contains("exception 15 is pending"), "{text}");
}

// A strategy that steps one instruction and then reports a fault, so that the JIT side's run
// stops for a different reason from the interpreter's.
struct StopsWithFault {
    stopped: bool,
}

impl ExecutionStrategy for StopsWithFault {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        cpu.step();
        if self.stopped {
            None
        } else {
            self.stopped = true;
            Some(Fault {
                pc: cpu.pc(),
                description: "a planted stop".to_string(),
            })
        }
    }
}

#[test]
fn two_runs_that_stop_differently_are_caught() {
    let firmware = image(&ARITH);
    let mut pair = Lockstep::new(
        machine(&firmware),
        machine(&firmware),
        StopsWithFault { stopped: false },
        Config::default(),
    );
    let difference = pair.run(3).unwrap_err();
    let text = difference.to_string();
    assert!(text.contains("stopped differently"), "{text}");
}

// ---------------------------------------------------------------------------------------------
// The real strategy, against the interpreter.
// ---------------------------------------------------------------------------------------------

/// AXI SRAM, where the programs that run from RAM are loaded and where `Cpu` is made to reset.
const AXI: u32 = 0x2400_0000;
/// DTCM, which the core owns and the strategy never caches.
const DTCM: u32 = 0x2000_0000;
/// Where the device that records its tick is mapped.
const TICKER: u32 = 0x5801_0000;
/// Bank 2 sector 7 of the flash, as an offset into the image.
const FAR_SECTOR: usize = 0x1E_0000;

/// The strategy behind a handle, so that a test can read its counters after the run.
struct Shared(Rc<RefCell<Jit>>);

impl ExecutionStrategy for Shared {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault> {
        self.0.borrow_mut().run_block(cpu, budget, stop_at)
    }
}

/// A device that notes the cycle it was ticked at, and returns it when read.
struct Ticker {
    clock: Clock,
    ticked_at: Rc<Cell<u64>>,
}

impl Peripheral for Ticker {
    fn read(&mut self, _offset: u32, _size: u8) -> u32 {
        self.ticked_at.get() as u32
    }

    fn write(&mut self, _offset: u32, _size: u8, _value: u32) {}

    fn tick(&mut self) {
        self.ticked_at.set(self.clock.now());
    }
}

/// What a program needs around it: where it starts, the vectors it fills in, code to load into
/// AXI SRAM, and a device to arm.
#[derive(Clone, Default)]
struct Setup {
    /// The code at `CODE` in flash.
    flash: Vec<u16>,
    /// Code loaded into AXI SRAM on both machines.
    ram: Vec<u16>,
    /// Vector table entries as (index, address).
    vectors: Vec<(usize, u32)>,
    /// Code placed at the start of bank 2 sector 7 of the flash.
    far: Vec<u16>,
    /// Maps the flash controller, so the guest can erase.
    controller: bool,
    /// Maps the ticker and asks for a wake this many cycles after the machine is made.
    wake_after: Option<u64>,
}

impl Setup {
    fn flash(code: &[u16]) -> Setup {
        Setup {
            flash: code.to_vec(),
            ..Setup::default()
        }
    }

    /// Code in AXI SRAM, reached from flash by `ldr r0,[pc,#4]; bx r0`: the reset vector must
    /// point into the image.
    fn ram(code: &[u16]) -> Setup {
        Setup::ram_at(code, 0)
    }

    /// The same, entering the code `offset` bytes in.
    fn ram_at(code: &[u16], offset: u32) -> Setup {
        let entry = (AXI + offset) | 1;
        Setup {
            flash: vec![
                0x4801,
                0x4700,
                0xE7FE,
                0x0000,
                entry as u16,
                (entry >> 16) as u16,
            ],
            ram: code.to_vec(),
            ..Setup::default()
        }
    }

    fn vector(mut self, index: usize, address: u32) -> Setup {
        self.vectors.push((index, address));
        self
    }

    fn firmware(&self) -> Firmware {
        let mut words = vec![0u32; 64];
        words[0] = SP;
        words[1] = CODE | 1;
        for &(index, address) in &self.vectors {
            words[index] = address | 1;
        }
        let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        bytes.extend(self.flash.iter().flat_map(|half| half.to_le_bytes()));
        if !self.far.is_empty() {
            bytes.resize(FAR_SECTOR, 0xFF);
            bytes.extend(self.far.iter().flat_map(|half| half.to_le_bytes()));
        }
        Firmware::from_bytes(bytes).unwrap()
    }

    /// One machine, and the cell its ticker writes.
    fn machine(&self, firmware: &Firmware) -> (Cpu, Rc<Cell<u64>>) {
        let ticked_at = Rc::new(Cell::new(0));
        let mut memory = MemoryMap::new();
        memory.map_unmodelled_peripherals().unwrap();
        let clock = memory.clock();
        let irqs = Irqs::new();
        if self.controller {
            let controller = FlashController::new(irqs.clone(), memory.flash_ops());
            memory
                .map_peripheral(FLASH_REGS_BASE, FLASH_REGS_SIZE, Box::new(controller))
                .unwrap();
        }
        if self.wake_after.is_some() {
            let ticker = Ticker {
                clock: clock.clone(),
                ticked_at: ticked_at.clone(),
            };
            memory
                .map_peripheral(TICKER, 0x100, Box::new(ticker))
                .unwrap();
        }
        let cpu = Cpu::new(firmware, memory, irqs).unwrap();
        if !self.ram.is_empty() {
            let bytes: Vec<u8> = self
                .ram
                .iter()
                .flat_map(|half| half.to_le_bytes())
                .collect();
            cpu.memory().load(AXI, &bytes).unwrap();
        }
        if let Some(after) = self.wake_after {
            clock.wake_at(cpu.cycle_count() + after);
        }
        (cpu, ticked_at)
    }
}

/// The interpreter's machine against the real strategy's, and the strategy to read afterwards.
struct Pair {
    lockstep: Lockstep<Shared>,
    jit: Rc<RefCell<Jit>>,
    interpreter_ticked: Rc<Cell<u64>>,
    jit_ticked: Rc<Cell<u64>>,
}

impl Pair {
    fn new(setup: &Setup, block: u64) -> Pair {
        Pair::with(setup, block, Jit::new())
    }

    fn with(setup: &Setup, block: u64, jit: Jit) -> Pair {
        let config = Config {
            block,
            ram_every: 16,
        };
        Pair::configured(setup, config, jit)
    }

    fn configured(setup: &Setup, config: Config, jit: Jit) -> Pair {
        let firmware = setup.firmware();
        let (interpreter, interpreter_ticked) = setup.machine(&firmware);
        let (machine, jit_ticked) = setup.machine(&firmware);
        let jit = Rc::new(RefCell::new(jit));
        Pair {
            lockstep: Lockstep::new(interpreter, machine, Shared(jit.clone()), config),
            jit,
            interpreter_ticked,
            jit_ticked,
        }
    }

    /// Runs `instructions` more with no difference, and checks what must hold of every run:
    /// every instruction was a native one or a step, and nothing went wrong inside.
    fn run(&mut self, instructions: u64) -> cmm2_core::oracle::Report {
        let report = self.lockstep.run(instructions).expect("no difference");
        let counters = self.counters();
        assert_eq!(
            counters.native_instructions + counters.steps(),
            self.lockstep.jit().instruction_count(),
            "{counters:?}"
        );
        assert_eq!(counters.internal_errors, 0, "{counters:?}");
        assert_eq!(
            self.lockstep.interpreter().instruction_count(),
            self.lockstep.jit().instruction_count()
        );
        report
    }

    fn counters(&self) -> Counters {
        self.jit.borrow().counters()
    }

    fn reg(&self, n: usize) -> u32 {
        assert_eq!(
            self.lockstep.interpreter().reg(n),
            self.lockstep.jit().reg(n)
        );
        self.lockstep.jit().reg(n)
    }
}

const BLOCK_SIZES: [u64; 7] = [1, 2, 3, 5, 8, 16, 32];

#[test]
fn the_small_programs_agree_at_every_block_size() {
    let mut stores = STORES.to_vec();
    stores.extend(STORES_POOL);
    let programs: [(&[u16], u64); 5] = [
        (&ARITH, 9),
        (&CARRY, 6),
        (&stores, 20),
        (&PERIPHERAL, 10),
        (&UNDEFINED, 10),
    ];
    for (code, instructions) in programs {
        for block in BLOCK_SIZES {
            let mut pair = Pair::new(&Setup::flash(code), block);
            pair.run(instructions);
        }
    }
}

#[test]
fn a_short_program_runs_natively_once_it_is_translated_and_the_counts_say_so() {
    let mut pair = Pair::new(&Setup::flash(&ARITH), 32);
    let report = pair.run(9);
    assert_eq!(report.instructions, 9);
    let counters = pair.counters();
    // The three instructions are one block, and `b .` alone is another that runs six times.
    if cmm2_jit::available() {
        assert_eq!(counters.translations, 2, "{counters:?}");
        assert_eq!(counters.native_blocks, 7, "{counters:?}");
        assert_eq!(counters.native_instructions, 9, "{counters:?}");
        assert_eq!(counters.steps(), 0, "{counters:?}");
    }
    assert_eq!(pair.reg(0), 7);
}

#[test]
fn a_block_that_does_not_fit_what_the_run_has_left_is_stepped_and_never_overruns() {
    // With one instruction a block, the block of three and the block of two that follows it
    // are both longer than the budget and are stepped; the one-instruction `b .` runs natively.
    let mut pair = Pair::new(&Setup::flash(&ARITH), 1);
    pair.run(9);
    let counters = pair.counters();
    if cmm2_jit::available() {
        assert_eq!(counters.steps_budget, 2, "{counters:?}");
        assert_eq!(counters.native_instructions, 7, "{counters:?}");
    }
    // Odd sizes put a boundary in the middle of the long loops below.
    for block in [2, 5, 7] {
        let mut pair = Pair::new(&Setup::flash(&programs::MIXED), block);
        pair.run(150);
        assert_eq!(pair.counters().internal_errors, 0);
    }
}

#[test]
fn a_program_that_hands_back_and_resumes_agrees_with_the_interpreter() {
    let mut pair = Pair::new(&Setup::flash(&programs::MIXED), 32);
    pair.run(300);
    assert_eq!(pair.reg(4), 20);
    let counters = pair.counters();
    // One store in each of the twenty turns, each of them the interpreter's, to AXI SRAM, where
    // no block was built from: the blocks are built once and kept.
    if cmm2_jit::available() {
        assert_eq!(counters.steps_uncovered, 20, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
        assert_eq!(counters.blocks_dropped, 0, "{counters:?}");
        assert!(counters.translations <= 12, "{counters:?}");
        assert!(counters.native_blocks >= 40, "{counters:?}");
        assert_eq!(counters.guard.total(), 0, "{counters:?}");
    }
}

#[test]
fn a_loop_that_branches_and_falls_through_agrees_and_runs_without_a_step() {
    let mut pair = Pair::new(&Setup::flash(&programs::CONDLOOP), 1000);
    pair.run(80);
    assert_eq!(pair.reg(0), 10);
    assert_eq!(pair.reg(1), 9);
    let counters = pair.counters();
    // Five blocks, each translated once: the start, the two halves of the loop, the skip and the
    // spin. Nothing stores, so nothing is built again.
    if cmm2_jit::available() {
        assert_eq!(counters.translations, 5, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
        assert_eq!(counters.steps(), 0, "{counters:?}");
        assert_eq!(counters.native_instructions, 80, "{counters:?}");
    }
}

#[test]
fn an_it_block_is_stepped_by_the_interpreter_until_its_state_is_zero() {
    let mut pair = Pair::new(&Setup::flash(&programs::IT_BLOCK), 32);
    pair.run(14);
    assert_eq!(pair.reg(4), 6);
    assert_eq!(pair.reg(5), 6);
    let counters = pair.counters();
    // `moveq` and `movne` each run with the state not zero; `ite` itself is not on the list.
    if cmm2_jit::available() {
        assert_eq!(counters.guard.it_state, 2, "{counters:?}");
        assert_eq!(counters.steps_uncovered, 1, "{counters:?}");
        // The cache remembers that the instruction at `ite` is the interpreter's, and the four
        // instructions in front of it are a block.
        assert!(pair.jit.borrow().cached(CODE + 8));
        assert!(pair.jit.borrow().cached(CODE));
    }
}

#[test]
fn a_loop_in_axi_sram_agrees_and_translating_it_logs_nothing() {
    let mut pair = Pair::new(&Setup::ram(&programs::AXI_LOOP), 32);
    let report = pair.run(300);
    assert_eq!(report.device_accesses, 0);
    let counters = pair.counters();
    if cmm2_jit::available() {
        assert!(counters.native_blocks > 40, "{counters:?}");
        // The only instruction the interpreter ran is the `ldr` that reaches the RAM.
        assert_eq!(counters.steps_uncovered, 1, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
    }
}

#[test]
fn a_loop_in_axi_sram_that_touches_a_device_logs_the_same_accesses() {
    let mut pair = Pair::new(&Setup::ram(&programs::AXI_DEVICE), 32);
    let report = pair.run(400);
    assert_eq!(report.device_accesses, 50);
    if cmm2_jit::available() {
        assert!(pair.counters().native_blocks > 40, "{:?}", pair.counters());
    }
}

#[test]
fn code_that_patches_itself_in_axi_sram_is_translated_again() {
    let mut pair = Pair::new(&Setup::ram(&programs::AXI_PATCH), 32);
    pair.run(150);
    // Five turns of one, then seven of three: a block kept across the patch would add one.
    assert_eq!(pair.reg(0), 26);
    if cmm2_jit::available() {
        let counters = pair.counters();
        assert!(counters.granule_changes >= 1, "{counters:?}");
        assert!(counters.blocks_dropped >= 1, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
    }
}

#[test]
fn code_in_dtcm_is_never_cached_and_the_run_still_matches() {
    let mut pair = Pair::new(&Setup::flash(&programs::DTCM_COPY), 32);
    pair.run(200);
    assert_eq!(pair.reg(0), 26, "the patched loop in DTCM");
    let first = pair.counters();
    for address in (DTCM + 0x100..DTCM + 0x120).step_by(2) {
        assert!(!pair.jit.borrow().cached(address), "{address:#x}");
    }
    pair.run(200);
    let second = pair.counters();
    for address in (DTCM + 0x100..DTCM + 0x120).step_by(2) {
        assert!(!pair.jit.borrow().cached(address), "{address:#x}");
    }
    // Nothing of DTCM was translated or run natively, however long it ran there.
    if cmm2_jit::available() {
        assert_eq!(second.translations, first.translations, "{second:?}");
        assert_eq!(second.native_blocks, first.native_blocks, "{second:?}");
        assert!(
            second.steps_uncovered >= first.steps_uncovered + 200,
            "{second:?}"
        );
    }
}

#[test]
fn a_handler_round_trip_through_a_software_trigger_agrees() {
    let setup = Setup::flash(&programs::HANDLER).vector(16 + 5, programs::HANDLER_HANDLER);
    let mut pair = Pair::new(&setup, 32);
    pair.run(150);
    assert_eq!(pair.reg(8), 6, "the handler ran six times");
    let counters = pair.counters();
    // Each return is a `bx lr` in handler mode, which is the interpreter's exception return.
    if cmm2_jit::available() {
        assert_eq!(counters.guard.handler_mode, 6, "{counters:?}");
    }
    assert!(!pair.lockstep.jit().mask_state().handler_mode);
}

#[test]
fn a_device_that_wakes_inside_a_native_block_is_ticked_when_the_interpreter_ticks_it() {
    let mut setup = Setup::flash(&programs::WAKE);
    setup.wake_after = Some(12);
    let mut pair = Pair::new(&setup, 32);
    pair.run(40);
    assert_ne!(pair.interpreter_ticked.get(), 0, "the device was ticked");
    assert_eq!(pair.jit_ticked.get(), pair.interpreter_ticked.get());
    assert_eq!(pair.reg(7), pair.interpreter_ticked.get() as u32);
    if cmm2_jit::available() {
        assert!(pair.counters().guard.wake > 0, "{:?}", pair.counters());
    }
}

#[test]
fn a_systick_that_expires_inside_a_native_block_is_taken_where_the_interpreter_takes_it() {
    // With TICKINT the expiry pends the handler, which counts in r8; without it, COUNTFLAG is
    // the only thing that changes, and the harness compares it.
    for (program, handler, interrupts) in [
        (
            &programs::SYSTICK_INT[..],
            programs::SYSTICK_INT_HANDLER,
            true,
        ),
        (
            &programs::SYSTICK_FLAG[..],
            programs::SYSTICK_FLAG_HANDLER,
            false,
        ),
    ] {
        let setup = Setup::flash(program).vector(15, handler);
        let mut pair = Pair::new(&setup, 32);
        pair.run(560);
        let counters = pair.counters();
        if cmm2_jit::available() {
            assert!(counters.guard.systick > 10, "{counters:?}");
            assert!(counters.native_blocks > 10, "{counters:?}");
        }
        assert_eq!(
            pair.reg(8) > 5,
            interrupts,
            "the handler ran {} times",
            pair.reg(8)
        );
    }
}

#[test]
fn a_run_with_a_stop_address_steps_and_both_machines_stop_at_the_same_place() {
    let stop = CODE + 0x0a;
    let firmware = image(&programs::STOP_AT);
    let (mut interpreter, mut jit_machine) = (machine(&firmware), machine(&firmware));
    let mut jit = Jit::new();
    let a = interpreter.run_until(100, Some(stop));
    let b = jit_machine.run_until_with(100, Some(stop), &mut jit);
    assert_eq!(a, Stop::Address(stop));
    assert_eq!(b, Stop::Address(stop));
    assert_eq!(interpreter.reg(0), jit_machine.reg(0));
    assert_eq!(
        interpreter.instruction_count(),
        jit_machine.instruction_count()
    );
    assert_eq!(interpreter.cycle_count(), jit_machine.cycle_count());
    let counters = jit.counters();
    assert_eq!(counters.native_blocks, 0, "{counters:?}");
    if cmm2_jit::available() {
        assert_eq!(counters.guard.stop_at, 5, "{counters:?}");
    }
    // The same run with no stop address does run natively.
    let mut free = machine(&firmware);
    let mut jit = Jit::new();
    free.run_until_with(100, None, &mut jit);
    assert_eq!(jit.counters().native_blocks > 0, cmm2_jit::available());
}

#[test]
fn a_branch_to_an_even_address_is_followed_by_steps_until_thumb_state_is_back() {
    let mut pair = Pair::new(&Setup::flash(&programs::T_CLEAR), 32);
    pair.run(30);
    assert_eq!(pair.reg(4), 9);
    let counters = pair.counters();
    // `movs`, `movs`, `adds`, `ldr` and `bx` at the even address, each stepped with T clear.
    if cmm2_jit::available() {
        assert_eq!(counters.guard.thumb_clear, 5, "{counters:?}");
        // The first `bx` left the block in front of its own instruction, for the interpreter.
        assert_eq!(counters.steps_bail, 1, "{counters:?}");
    }
}

#[test]
fn a_pool_too_small_for_the_run_rotates_and_the_result_is_the_same() {
    let mut pair = Pair::with(
        &Setup::flash(&programs::CHAIN),
        32,
        Jit::with_pool_bytes(16 * 1024),
    );
    pair.run(400);
    assert_eq!(pair.reg(0), 200);
    let counters = pair.counters();
    if cmm2_jit::available() {
        assert!(counters.pool_rotations > 10, "{counters:?}");
        assert!(
            counters.cache_flushes >= counters.pool_rotations,
            "{counters:?}"
        );
        assert!(counters.native_blocks > 150, "{counters:?}");
    }
}

#[test]
fn a_line_raised_in_the_middle_of_a_run_is_taken_by_steps_and_the_run_agrees() {
    let setup = Setup::flash(&programs::HANDLER).vector(16 + 5, programs::HANDLER_HANDLER);
    let mut pair = Pair::new(&setup, 32);
    pair.run(10);
    let before = pair.counters().guard.interrupt;
    pair.lockstep.interpreter().irqs().raise(5);
    pair.lockstep.jit().irqs().raise(5);
    pair.run(140);
    // One step hands the line to the interrupt controller, and the exception it pends cannot
    // be taken until the handler that is running returns: every step meanwhile is refused.
    if cmm2_jit::available() {
        assert!(
            pair.counters().guard.interrupt - before >= 2,
            "{:?}",
            pair.counters()
        );
    }
    assert_eq!(
        pair.reg(8),
        7,
        "six triggers of the program's own and the line"
    );
}

#[test]
fn a_core_that_sleeps_in_wfi_is_stepped_until_it_wakes_and_the_run_agrees() {
    let setup = Setup::flash(&programs::WFI_SYSTICK).vector(15, programs::WFI_SYSTICK_HANDLER);
    let mut pair = Pair::new(&setup, 32);
    pair.run(120);
    assert_eq!(pair.reg(4), 5);
    // One SysTick handler for each wfi, and more where the counter expired between them.
    assert!(pair.reg(8) >= 5, "the handler ran {} times", pair.reg(8));
    let counters = pair.counters();
    if cmm2_jit::available() {
        assert!(counters.guard.interrupt >= 5, "{counters:?}");
        assert!(counters.steps_uncovered >= 5, "{counters:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// The edge of the two timed terms: a block whose most cycles end exactly on the event.
// ---------------------------------------------------------------------------------------------

/// Instructions that set SysTick going, in front of the block the legs below look at.
const BOUNDARY_SETUP: u64 = 7;
/// Instructions of that block: ten adds and the spin.
const BOUNDARY_BLOCK: u64 = 11;

fn boundary_setup(reload: u32) -> Setup {
    let mut code = programs::BOUNDARY.to_vec();
    code[20] = reload as u16;
    code[21] = (reload >> 16) as u16;
    Setup::flash(&code)
}

/// The interpreter's machine at the block, with what the block takes (the spin is taken).
fn at_boundary_block(setup: &Setup) -> (Cpu, u64) {
    let firmware = setup.firmware();
    let (mut cpu, _) = setup.machine(&firmware);
    let created = cpu.cycle_count();
    for _ in 0..BOUNDARY_SETUP {
        assert_eq!(cpu.step(), None);
    }
    assert_eq!(cpu.pc(), CODE + 0x0e);
    let entry = cpu.cycle_count() - created;
    (cpu, entry)
}

/// The cycles the block takes from its first instruction to the end of the spin.
fn boundary_block_cycles(setup: &Setup) -> u64 {
    let (mut cpu, _) = at_boundary_block(setup);
    let start = cpu.cycle_count();
    for _ in 0..BOUNDARY_BLOCK {
        assert_eq!(cpu.step(), None);
    }
    cpu.cycle_count() - start
}

/// Runs the block once under the strategy and the same instructions under the interpreter, and
/// says what the strategy's counters moved by. The two machines must end alike either way.
fn run_boundary_block(setup: &Setup) -> (Counters, Counters) {
    let firmware = setup.firmware();
    let (mut interpreter, _) = setup.machine(&firmware);
    let (mut machine, _) = setup.machine(&firmware);
    let mut jit = Jit::new();
    assert_eq!(
        machine.run_until_with(BOUNDARY_SETUP, None, &mut jit),
        Stop::InstructionLimit
    );
    assert_eq!(machine.pc(), CODE + 0x0e);
    let before = jit.counters();
    assert_eq!(jit.run_block(&mut machine, 100, None), None);
    let after = jit.counters();
    let rest = BOUNDARY_SETUP + BOUNDARY_BLOCK - machine.instruction_count();
    machine.run_until_with(rest, None, &mut jit);
    interpreter.run_until(BOUNDARY_SETUP + BOUNDARY_BLOCK, None);
    assert_eq!(machine.reg(2), interpreter.reg(2));
    assert_eq!(machine.cycle_count(), interpreter.cycle_count());
    assert_eq!(machine.instruction_count(), interpreter.instruction_count());
    (before, after)
}

#[test]
fn a_block_that_ends_on_the_systick_expiry_is_refused_and_one_cycle_later_it_runs() {
    let probe = boundary_setup(0x0012_3456);
    let cycles = boundary_block_cycles(&probe);
    let (cpu, _) = at_boundary_block(&probe);
    let counted = cpu.cycles_to_systick_expiry().expect("SysTick runs");
    for (edge, refused) in [(0, true), (1, false)] {
        // The counter falls one a cycle, so the reload moves the expiry by what it moves by.
        let reload = (0x0012_3456 + cycles + edge - counted) as u32;
        let setup = boundary_setup(reload);
        let (cpu, _) = at_boundary_block(&setup);
        assert_eq!(cpu.cycles_to_systick_expiry(), Some(cycles + edge));
        let (before, after) = run_boundary_block(&setup);
        if cmm2_jit::available() {
            assert_eq!(
                after.guard.systick - before.guard.systick,
                u64::from(refused)
            );
            assert_eq!(
                after.native_blocks - before.native_blocks,
                u64::from(!refused)
            );
        }
    }
}

#[test]
fn a_block_that_ends_on_the_next_wake_is_refused_and_one_cycle_later_it_runs() {
    let base = boundary_setup(0x0012_3456);
    let cycles = boundary_block_cycles(&base);
    let (_, entry) = at_boundary_block(&base);
    for (edge, refused) in [(0, true), (1, false)] {
        let mut setup = base.clone();
        setup.wake_after = Some(entry + cycles + edge);
        let (before, after) = run_boundary_block(&setup);
        if cmm2_jit::available() {
            assert_eq!(after.guard.wake - before.guard.wake, u64::from(refused));
            assert_eq!(
                after.native_blocks - before.native_blocks,
                u64::from(!refused)
            );
        }
    }
}

#[test]
fn a_region_rewritten_through_the_map_load_runs_as_the_new_code() {
    // `adds r0,#1; b .-2` in AXI SRAM, run long enough to be cached, then the same two
    // halfwords rewritten with `adds r0,#5` between two runs.
    let mut pair = Pair::new(&Setup::ram(&[0x3001, 0xE7FD]), 32);
    pair.run(20);
    // r0 starts as the address the prelude branched to.
    assert_eq!(pair.reg(0) - (AXI | 1), 9);
    let changes = pair.counters().granule_changes;
    let bytes: Vec<u8> = [0x3005u16, 0xE7FD]
        .iter()
        .flat_map(|half| half.to_le_bytes())
        .collect();
    for cpu in [pair.lockstep.interpreter(), pair.lockstep.jit()] {
        cpu.memory().load(AXI, &bytes).unwrap();
    }
    pair.run(20);
    // Ten turns of five: the old block run again would add one.
    assert_eq!(pair.reg(0) - (AXI | 1), 59);
    if cmm2_jit::available() {
        assert!(
            pair.counters().granule_changes > changes,
            "{:?}",
            pair.counters()
        );
        assert_eq!(pair.counters().cache_flushes, 0);
    }
}

#[test]
fn flash_the_controller_erases_is_not_run_from_a_block_cached_before() {
    let mut setup = Setup::flash(&programs::FLASH_ERASE);
    setup.far = programs::FLASH_SUBROUTINE.to_vec();
    setup.controller = true;
    let mut pair = Pair::new(&setup, 32);
    // The first call adds seven; the erase turns the subroutine into 0xFFFF halfwords, and the
    // second call faults where a block kept from the first would add seven again.
    let report = pair.run(60);
    assert!(matches!(report.stop, Stop::Fault(_)), "{:?}", report.stop);
    assert_eq!(pair.reg(6), 7);
    if cmm2_jit::available() {
        assert!(
            pair.counters().granule_changes >= 1,
            "{:?}",
            pair.counters()
        );
        assert_eq!(pair.counters().cache_flushes, 0, "{:?}", pair.counters());
        assert!(pair.counters().native_blocks >= 2, "{:?}", pair.counters());
    }
}

#[test]
fn flash_changed_by_an_operation_the_core_applies_is_not_run_from_a_cached_block() {
    // No write to the map brings the erase: it is queued from outside, as the controller
    // queues it, and the core applies it at the end of the next step.
    let mut setup = Setup::flash(&programs::FLASH_LOOP);
    setup.far = programs::FLASH_SUBROUTINE.to_vec();
    let firmware = setup.firmware();
    let (mut interpreter, _) = setup.machine(&firmware);
    let (mut machine, _) = setup.machine(&firmware);
    let mut jit = Jit::new();
    assert_eq!(interpreter.run_until(30, None), Stop::InstructionLimit);
    assert_eq!(
        machine.run_until_with(30, None, &mut jit),
        Stop::InstructionLimit
    );
    assert_eq!(machine.reg(6), 7 * 7);
    let changes = jit.counters().granule_changes;
    for cpu in [&mut interpreter, &mut machine] {
        cpu.memory().flash_ops().erase(0x081E_0000, 0x2_0000);
        // The step that applies it.
        assert_eq!(cpu.step(), None);
    }
    let a = interpreter.run_until(30, None);
    let b = machine.run_until_with(30, None, &mut jit);
    assert!(matches!(a, Stop::Fault(_)), "{a:?}");
    assert_eq!(a, b);
    assert_eq!(interpreter.pc(), machine.pc());
    assert_eq!(interpreter.reg(6), machine.reg(6));
    assert_eq!(interpreter.cycle_count(), machine.cycle_count());
    assert_eq!(interpreter.instruction_count(), machine.instruction_count());
    if cmm2_jit::available() {
        assert!(
            jit.counters().granule_changes > changes,
            "{:?}",
            jit.counters()
        );
        assert_eq!(jit.counters().cache_flushes, 0, "{:?}", jit.counters());
    }
}

/// What `r4` holds after `instructions` instructions of the store loop: three set the loop up
/// (`movw`, `movt`, `movs`), and each turn is eleven instructions whose first one adds to `r4`,
/// so a turn that has begun counts.
fn store_loop_turns(instructions: u64) -> u64 {
    instructions.saturating_sub(3).div_ceil(11)
}

/// Runs the store loop, which writes to AXI SRAM three times a turn. No block is built from
/// what it writes, so its blocks are built once. Returns the counters.
fn run_store_loop(instructions: u64, config: Config) -> (cmm2_core::oracle::Report, Counters) {
    let mut pair = Pair::configured(&Setup::flash(&programs::STORE_LOOP), config, Jit::new());
    let report = pair.run(instructions);
    let turns = store_loop_turns(instructions);
    assert_eq!(u64::from(pair.reg(4)), turns);
    assert_eq!(pair.reg(5), AXI);
    let counters = pair.counters();
    if cmm2_jit::available() {
        // Three stores a turn, each stepped by the interpreter.
        assert!(counters.steps_uncovered + 3 >= 3 * turns, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
        assert_eq!(counters.blocks_dropped, 0, "{counters:?}");
        assert!(counters.translations <= 12, "{counters:?}");
        assert_eq!(counters.guard.total(), 0, "{counters:?}");
    }
    (report, counters)
}

#[test]
fn the_turn_count_of_the_store_loop_is_what_the_interpreter_reads_from_the_counter() {
    let turns = |pair: &Pair, instructions: u64, block: u64| {
        assert_eq!(
            u64::from(pair.reg(4)),
            store_loop_turns(instructions),
            "{instructions} instructions at block {block}"
        );
    };
    // Every count from 0 to 80, one instruction at a time on one pair.
    let mut pair = Pair::new(&Setup::flash(&programs::STORE_LOOP), 1);
    turns(&pair, 0, 1);
    for instructions in 1..=80 {
        pair.run(1);
        turns(&pair, instructions, 1);
    }
    // The counts either side of each turn's start, run whole at larger blocks.
    for block in [3, 32] {
        for instructions in [0, 1, 3, 4, 5, 14, 15, 16, 25, 26, 80] {
            let mut pair = Pair::new(&Setup::flash(&programs::STORE_LOOP), block);
            pair.run(instructions);
            turns(&pair, instructions, block);
        }
    }
}

#[test]
fn a_loop_in_flash_that_stores_in_every_turn_keeps_its_blocks() {
    let run = |instructions| {
        run_store_loop(
            instructions,
            Config {
                block: 32,
                ram_every: 64,
            },
        )
        .1
    };
    let (short, long) = (run(2_000), run(20_000));
    if cmm2_jit::available() {
        assert!(long.native_blocks > 5 * short.native_blocks, "{long:?}");
        assert_eq!(long.translations, short.translations, "{long:?}");
        assert_eq!(long.pool_rotations, 0, "{long:?}");
    }
}

// A measurement, not a check: the same loop for twenty million instructions. It needs no
// firmware.
#[test]
#[ignore = "a measurement: cargo test -p cmm2-jit --release --test lockstep -- --ignored"]
fn a_loop_that_stores_in_every_turn_for_twenty_million_instructions_costs_this_much_pool_time() {
    let instructions = 20_000_000;
    let started = std::time::Instant::now();
    let (report, counters) = run_store_loop(
        instructions,
        Config {
            block: 32,
            ram_every: 100_000,
        },
    );
    let host_time = started.elapsed();
    let per = |time: std::time::Duration| time.as_secs_f64() * 1e6 / counters.translations as f64;
    println!(
        "store loop: {} instructions in {} blocks, {} cycles, {:.1} s of host time; native {} \
         instructions ({:.1}%) in {} native blocks; {} translations, {} cache flushes, {} pool \
         rotations; steps {} (uncovered {}, guard {}); pool time {:.3} s ({:.2}% of host time, \
         {:.2} us a translation), emit time {:.3} s ({:.2} us a translation)",
        report.instructions,
        report.blocks,
        report.cycles,
        host_time.as_secs_f64(),
        counters.native_instructions,
        100.0 * counters.native_instructions as f64 / report.instructions as f64,
        counters.native_blocks,
        counters.translations,
        counters.cache_flushes,
        counters.pool_rotations,
        counters.steps(),
        counters.steps_uncovered,
        counters.guard.total(),
        counters.pool_time.as_secs_f64(),
        100.0 * counters.pool_time.as_secs_f64() / host_time.as_secs_f64(),
        per(counters.pool_time),
        counters.emit_time.as_secs_f64(),
        per(counters.emit_time),
    );
}

// ---------------------------------------------------------------------------------------------
// Only the blocks built from written bytes are dropped.
// ---------------------------------------------------------------------------------------------

/// The `b.n` at offset `at` to offset `target`.
fn branch(at: u32, target: u32) -> u16 {
    let offset = (target as i32 - (at as i32 + 4)) >> 1;
    0xE000 | (offset & 0x7FF) as u16
}

/// Code for AXI SRAM with each run of halfwords at its offset, and `udf` in between.
fn sparse(parts: &[(u32, &[u16])]) -> Vec<u16> {
    let mut code = Vec::new();
    for &(offset, halves) in parts {
        let at = offset as usize / 2;
        code.resize(code.len().max(at + halves.len()), 0xDE00);
        code[at..at + halves.len()].copy_from_slice(halves);
    }
    code
}

/// Writes `halves` at `offset` in AXI SRAM of both machines, between two runs.
fn patch(pair: &mut Pair, offset: u32, halves: &[u16]) {
    let bytes: Vec<u8> = halves.iter().flat_map(|half| half.to_le_bytes()).collect();
    for cpu in [pair.lockstep.interpreter(), pair.lockstep.jit()] {
        cpu.memory().load(AXI + offset, &bytes).unwrap();
    }
}

/// The counters that say what was thrown away and built: granule changes, blocks dropped,
/// whole flushes and translations.
fn drops(counters: Counters) -> [u64; 4] {
    [
        counters.granule_changes,
        counters.blocks_dropped,
        counters.cache_flushes,
        counters.translations,
    ]
}

/// How much each of `drops` grew from `before`.
fn since(pair: &Pair, before: [u64; 4]) -> [u64; 4] {
    let now = drops(pair.counters());
    std::array::from_fn(|i| now[i] - before[i])
}

#[test]
fn a_loop_in_ram_that_stores_to_another_granule_keeps_its_blocks() {
    let mut pair = Pair::new(&Setup::ram(&programs::AXI_STORE), 32);
    pair.run(2 + 3 + 5 * 20);
    let before = drops(pair.counters());
    pair.run(5 * 200);
    assert_eq!(pair.reg(0), 220);
    if cmm2_jit::available() {
        assert_eq!(since(&pair, before), [0, 0, 0, 0], "{:?}", pair.counters());
    }
}

#[test]
fn a_loop_in_ram_that_stores_into_its_own_granule_builds_its_blocks_again() {
    let mut code = programs::AXI_STORE;
    // The counter goes 0x40 bytes in, past the code and in its granule.
    code[10] = 0x0040;
    let mut pair = Pair::new(&Setup::ram(&code), 32);
    pair.run(2 + 3 + 5 * 20);
    let before = drops(pair.counters());
    pair.run(5 * 200);
    assert_eq!(pair.reg(0), 220);
    if cmm2_jit::available() {
        let [changes, dropped, flushes, translations] = since(&pair, before);
        assert!(changes >= 199, "{:?}", pair.counters());
        assert!(dropped >= 199, "{:?}", pair.counters());
        assert_eq!(flushes, 0, "{:?}", pair.counters());
        assert!(translations >= 199, "{:?}", pair.counters());
    }
}

#[test]
fn a_block_over_a_granule_boundary_is_built_again_when_either_half_is_patched() {
    // Four adds to r1 from 0xFC, so that two are on each side of 0x100, and a branch back.
    let code = sparse(&[(0xFC, &[0x3101, 0x3102, 0x3103, 0x3104, branch(0x104, 0xFC)])]);
    let mut pair = Pair::new(&Setup::ram_at(&code, 0xFC), 32);
    pair.run(2 + 50);
    assert_eq!(pair.reg(1), 100);
    for (offset, half, expected) in [(0xFE, 0x310A, 280), (0x102, 0x3114, 620)] {
        let before = drops(pair.counters());
        patch(&mut pair, offset, &[half]);
        pair.run(50);
        assert_eq!(pair.reg(1), expected, "patched at {offset:#x}");
        if cmm2_jit::available() {
            let [changes, dropped, flushes, translations] = since(&pair, before);
            assert_eq!([changes, flushes], [1, 0], "patched at {offset:#x}");
            assert!(dropped >= 1 && translations >= 1, "patched at {offset:#x}");
        }
    }
}

#[test]
fn a_blocks_last_instruction_alone_in_the_next_granule_is_seen_when_patched() {
    // Two adds to r1 end a granule and the branch back to them starts the next one. The other
    // loop, at 0x40, is where the patched branch goes.
    let code = sparse(&[
        (0x40, &[0x3201, branch(0x42, 0x40)]),
        (0xFC, &[0x3101, 0x3102, branch(0x100, 0xFC)]),
    ]);
    let setup = Setup::ram_at(&code, 0xFC);
    // The block's shape: three instructions, of which only the last is past the boundary.
    let (mut cpu, _) = setup.machine(&setup.firmware());
    assert_eq!(cpu.run(2), Stop::InstructionLimit);
    let plan = cpu.plan_block(3);
    let addresses: Vec<u32> = plan.code.iter().map(|&(address, _)| address).collect();
    assert_eq!(addresses, [AXI + 0xFC, AXI + 0xFE, AXI + 0x100]);
    let mut pair = Pair::new(&setup, 32);
    pair.run(2);
    let native = pair.counters().native_instructions;
    pair.run(30);
    assert_eq!(pair.reg(1), 30);
    if cmm2_jit::available() {
        assert_eq!(pair.counters().native_instructions, native + 30);
    }
    let before = drops(pair.counters());
    patch(&mut pair, 0x100, &[branch(0x100, 0x40)]);
    pair.run(30);
    assert_eq!(pair.reg(1), 33);
    if cmm2_jit::available() {
        let [changes, dropped, flushes, _] = since(&pair, before);
        assert_eq!(changes, 1);
        assert!(dropped >= 1);
        assert_eq!(flushes, 0);
    }
}

#[test]
fn a_32_bit_instruction_over_a_granule_boundary_is_built_again_when_either_half_is_patched() {
    // movw r1,#5 with a halfword on each side of 0x100; adds r2,r2,r1; a branch back.
    let code = sparse(&[(0xFE, &[0xF240, 0x0105, 0x1852, branch(0x104, 0xFE)])]);
    let mut pair = Pair::new(&Setup::ram_at(&code, 0xFE), 32);
    pair.run(2 + 30);
    assert_eq!(pair.reg(1), 5);
    // The second half: movw r1,#7. Then the first: movw r1,#0x1007.
    for (offset, half, expected) in [(0x100, 0x0107, 7), (0xFE, 0xF241, 0x1007)] {
        let before = drops(pair.counters());
        patch(&mut pair, offset, &[half]);
        pair.run(30);
        assert_eq!(pair.reg(1), expected, "patched at {offset:#x}");
        if cmm2_jit::available() {
            let [changes, dropped, flushes, translations] = since(&pair, before);
            assert_eq!(
                [changes, dropped, flushes],
                [1, 1, 0],
                "patched at {offset:#x}"
            );
            assert!(translations >= 1, "patched at {offset:#x}");
        }
    }
}

#[test]
fn an_interpreted_32_bit_instruction_patched_in_its_second_half_is_translated() {
    // mov.w r1,sp, which names SP and so is the interpreter's, with a halfword on each side of
    // 0x100; adds r2,#1; a branch back.
    let code = sparse(&[(0xFE, &[0xEA4F, 0x010D, 0x3201, branch(0x104, 0xFE)])]);
    let mut pair = Pair::new(&Setup::ram_at(&code, 0xFE), 32);
    pair.run(2);
    let steps = pair.counters().steps_uncovered;
    pair.run(30);
    assert_eq!(pair.reg(1), SP);
    if cmm2_jit::available() {
        assert_eq!(pair.counters().steps_uncovered, steps + 10);
    }
    // Only the second half changes: mov.w r1,r2, which runs natively.
    let steps = pair.counters().steps_uncovered;
    let before = drops(pair.counters());
    patch(&mut pair, 0x100, &[0x0102]);
    pair.run(30);
    assert_eq!(pair.reg(1), pair.reg(2) - 1);
    if cmm2_jit::available() {
        assert_eq!(
            pair.counters().steps_uncovered,
            steps,
            "{:?}",
            pair.counters()
        );
        let [changes, _, flushes, translations] = since(&pair, before);
        assert_eq!([changes, flushes], [1, 0]);
        assert!(translations >= 1);
    }
}

#[test]
fn a_patch_between_the_interpreters_instruction_and_a_translated_one_is_seen_each_way() {
    // At 0x1FE, alone in the second granule, `muls r0,r1,r0`, which the interpreter runs.
    let code = sparse(&[
        (0, &[0x3101, branch(2, 0x1FE)]),
        (0x1FE, &[0x4348, branch(0x200, 0)]),
    ]);
    let mut pair = Pair::new(&Setup::ram(&code), 32);
    pair.run(2 + 40);
    // `adds r0,#1` takes its place and runs natively, ten turns with no step.
    let steps = pair.counters().steps_uncovered;
    let before = drops(pair.counters());
    patch(&mut pair, 0x1FE, &[0x3001]);
    pair.run(40);
    if cmm2_jit::available() {
        assert_eq!(
            pair.counters().steps_uncovered,
            steps,
            "{:?}",
            pair.counters()
        );
        assert_eq!(since(&pair, before), [1, 1, 0, 1], "{:?}", pair.counters());
    }
    // And back: the block built from the add must not run again.
    let before = drops(pair.counters());
    patch(&mut pair, 0x1FE, &[0x4348]);
    pair.run(40);
    if cmm2_jit::available() {
        assert_eq!(
            pair.counters().steps_uncovered,
            steps + 10,
            "{:?}",
            pair.counters()
        );
        let [changes, dropped, flushes, _] = since(&pair, before);
        assert_eq!(
            [changes, dropped, flushes],
            [1, 1, 0],
            "{:?}",
            pair.counters()
        );
    }
}

#[test]
fn every_block_in_a_written_granule_is_dropped_and_no_block_outside_it() {
    // Two blocks in the first granule and one in the second, each leading to the next.
    let code = sparse(&[
        (0, &[0x3101, branch(2, 0x10)]),
        (0x10, &[0x3201, branch(0x12, 0x100)]),
        (0x100, &[0x3301, branch(0x102, 0)]),
    ]);
    let mut pair = Pair::new(&Setup::ram(&code), 32);
    // Five turns and two blocks more, so the next block is the one in the second granule.
    pair.run(2 + 5 * 6 + 4);
    let before = drops(pair.counters());
    patch(&mut pair, 0x10, &[0x3205]);
    pair.run(1);
    if cmm2_jit::available() {
        let jit = pair.jit.borrow();
        assert!(!jit.cached(AXI));
        assert!(!jit.cached(AXI + 0x10));
        assert!(jit.cached(AXI + 0x100));
        drop(jit);
        assert_eq!(since(&pair, before), [1, 2, 0, 0], "{:?}", pair.counters());
    }
    pair.run(1 + 6);
    assert_eq!(pair.reg(2), 6 + 5);
}

#[test]
fn a_flash_subroutine_rewritten_with_plain_stores_runs_as_the_new_code() {
    let mut setup = Setup::flash(&programs::FLASH_PATCH);
    setup.far = programs::FLASH_SUBROUTINE.to_vec();
    let mut pair = Pair::new(&setup, 32);
    pair.run(20);
    assert_eq!(pair.reg(6), 7 + 9);
    if cmm2_jit::available() {
        assert!(
            pair.counters().granule_changes >= 1,
            "{:?}",
            pair.counters()
        );
        assert_eq!(pair.counters().cache_flushes, 0, "{:?}", pair.counters());
        assert!(pair.counters().native_blocks >= 4, "{:?}", pair.counters());
    }
}

#[test]
fn a_loop_in_flash_that_programs_another_granule_every_turn_keeps_its_blocks() {
    // Three instructions set the loop up and each turn is five.
    let run = |turns: u64| {
        let mut pair = Pair::new(&Setup::flash(&programs::FLASH_PROGRAM), 32);
        pair.run(3 + 5 * turns);
        assert_eq!(u64::from(pair.reg(4)), turns);
        assert_eq!(u64::from(pair.reg(5) - 0x081E_0000), 256 * turns);
        pair.counters()
    };
    let (short, long) = (run(20), run(400));
    if cmm2_jit::available() {
        assert!(long.native_blocks > 5 * short.native_blocks, "{long:?}");
        assert_eq!(long.translations, short.translations, "{long:?}");
        assert_eq!(long.cache_flushes, 0, "{long:?}");
    }
}

#[test]
fn a_loop_in_flash_that_patches_itself_is_translated_again() {
    // `AXI_PATCH` in flash: the address it writes is its own first instruction there.
    let mut code = programs::AXI_PATCH;
    code[..4].copy_from_slice(&[0xF240, 0x1510, 0xF6C0, 0x0500]);
    let mut pair = Pair::new(&Setup::flash(&code), 32);
    pair.run(150);
    // Five turns of one, then seven of three: a block kept across the patch would add one.
    assert_eq!(pair.reg(0), 26);
    if cmm2_jit::available() {
        let counters = pair.counters();
        assert!(counters.granule_changes >= 1, "{counters:?}");
        assert!(counters.blocks_dropped >= 1, "{counters:?}");
        assert_eq!(counters.cache_flushes, 0, "{counters:?}");
    }
}

#[test]
fn a_block_over_a_flash_granule_boundary_is_built_again_when_either_half_is_patched() {
    let mut setup = Setup::flash(&programs::FLASH_PATCH_HALVES);
    setup.far = vec![0xDE00; 0xFC / 2];
    setup.far.extend(programs::FLASH_ADDS);
    let mut pair = Pair::new(&setup, 32);
    // Five instructions of set-up, the call and the subroutine.
    pair.run(11);
    assert_eq!(pair.reg(6), 10);
    // The store, the call and the subroutine again, for each half.
    for (patched, expected) in [("the first", 28), ("the second", 62)] {
        let before = drops(pair.counters());
        pair.run(7);
        assert_eq!(pair.reg(6), expected, "{patched} half");
        if cmm2_jit::available() {
            let [changes, dropped, flushes, translations] = since(&pair, before);
            assert_eq!([changes, flushes], [1, 0], "{patched} half");
            assert!(dropped >= 1 && translations >= 1, "{patched} half");
        }
    }
}

#[test]
fn a_ram_patch_and_a_flash_patch_between_the_same_two_blocks_are_both_seen() {
    let mut setup = Setup::flash(&programs::BOTH_PATCH);
    setup.ram = vec![0x3601, 0x4770]; // adds r6,#1; bx lr
    setup.far = programs::FLASH_SUBROUTINE.to_vec();
    let firmware = setup.firmware();
    let (mut interpreter, _) = setup.machine(&firmware);
    let (mut machine, _) = setup.machine(&firmware);
    let mut jit = Jit::new();
    // Set-up and both subroutines once.
    assert_eq!(interpreter.run_until(13, None), Stop::InstructionLimit);
    assert_eq!(
        machine.run_until_with(13, None, &mut jit),
        Stop::InstructionLimit
    );
    assert_eq!(machine.reg(6), 1 + 7);
    let before = drops(jit.counters());
    // The two stores by plain steps, so no block is entered between them.
    for cpu in [&mut interpreter, &mut machine] {
        assert_eq!(cpu.step(), None);
        assert_eq!(cpu.step(), None);
    }
    assert_eq!(interpreter.run_until(6, None), Stop::InstructionLimit);
    assert_eq!(
        machine.run_until_with(6, None, &mut jit),
        Stop::InstructionLimit
    );
    assert_eq!(machine.reg(6), 1 + 7 + 2 + 9);
    assert_eq!(interpreter.reg(6), machine.reg(6));
    assert_eq!(interpreter.pc(), machine.pc());
    assert_eq!(interpreter.cycle_count(), machine.cycle_count());
    if cmm2_jit::available() {
        let [changes, dropped, flushes, _] = drops(jit.counters());
        assert_eq!(
            [changes - before[0], flushes - before[2]],
            [2, 0],
            "{:?}",
            jit.counters()
        );
        assert!(dropped - before[1] >= 2, "{:?}", jit.counters());
    }
}

#[test]
fn patches_to_code_in_ram_are_seen_while_a_small_pool_rotates() {
    let mut pair = Pair::with(
        &Setup::ram(&programs::CHAIN),
        32,
        Jit::with_pool_bytes(16 * 1024),
    );
    pair.run(2 + 100);
    for (turn, offset) in [0x28u32, 0x9C, 0x00, 0x4C].into_iter().enumerate() {
        patch(&mut pair, offset, &[0x3002 + turn as u16]);
        pair.run(100 + 7 * turn as u64);
    }
    if cmm2_jit::available() {
        let counters = pair.counters();
        assert!(counters.pool_rotations > 10, "{counters:?}");
        assert_eq!(counters.granule_changes, 4, "{counters:?}");
    }
}

// A measurement, not a check: what a loop costs when it stores into the granule that holds its
// own code, so that its two blocks are built again in every turn. It needs no firmware.
#[test]
#[ignore = "a measurement: cargo test -p cmm2-jit --release --test lockstep -- --ignored"]
fn a_loop_that_stores_into_its_own_granule_for_two_million_instructions_costs_this_much() {
    let mut code = programs::AXI_STORE;
    code[10] = 0x0040;
    let mut pair = Pair::configured(
        &Setup::ram(&code),
        Config {
            block: 32,
            ram_every: 100_000,
        },
        Jit::new(),
    );
    let started = std::time::Instant::now();
    let report = pair.run(2_000_000);
    let host_time = started.elapsed();
    let counters = pair.counters();
    let per = |time: std::time::Duration| time.as_secs_f64() * 1e6 / counters.translations as f64;
    println!(
        "own-granule loop: {} instructions, {:.1} s of host time; native {} instructions \
         ({:.1}%); {} translations, {} granule changes, {} blocks dropped, {} cache flushes, {} \
         pool rotations; pool time {:.3} s ({:.2} us a translation), emit time {:.3} s ({:.2} us \
         a translation)",
        report.instructions,
        host_time.as_secs_f64(),
        counters.native_instructions,
        100.0 * counters.native_instructions as f64 / report.instructions as f64,
        counters.translations,
        counters.granule_changes,
        counters.blocks_dropped,
        counters.cache_flushes,
        counters.pool_rotations,
        counters.pool_time.as_secs_f64(),
        per(counters.pool_time),
        counters.emit_time.as_secs_f64(),
        per(counters.emit_time),
    );
}

#[test]
fn a_list_of_written_granules_taken_by_someone_else_is_not_trusted() {
    let code = sparse(&[(0, &[0x3101, branch(2, 0)])]);
    let mut pair = Pair::new(&Setup::ram(&code), 32);
    pair.run(2 + 20);
    patch(&mut pair, 0, &[0x3105]);
    // Another reader of the same memory takes the list before the strategy does.
    pair.lockstep.jit().memory().take_changed_granules();
    pair.run(20);
    assert_eq!(pair.reg(1), 10 + 50);
}

#[test]
fn a_list_of_written_granules_partly_taken_by_someone_else_drops_the_whole_cache() {
    // Two blocks in two granules, each leading to the other.
    let code = sparse(&[
        (0, &[0x3101, branch(2, 0x200)]),
        (0x200, &[0x3201, branch(0x202, 0)]),
    ]);
    let mut pair = Pair::new(&Setup::ram(&code), 32);
    pair.run(2 + 40);
    patch(&mut pair, 0, &[0x3105]);
    // Another reader takes the list with the first patch on it, and not the second.
    pair.lockstep.jit().memory().take_changed_granules();
    patch(&mut pair, 0x200, &[0x3205]);
    let flushes = pair.counters().cache_flushes;
    pair.run(40);
    assert_eq!((pair.reg(1), pair.reg(2)), (60, 60));
    if cmm2_jit::available() {
        assert_eq!(
            pair.counters().cache_flushes,
            flushes + 1,
            "{:?}",
            pair.counters()
        );
    }
}

#[test]
fn two_strategies_that_take_turns_on_one_machine_both_see_a_patch() {
    let code = sparse(&[(0, &[0x3101, branch(2, 0)])]);
    let setup = Setup::ram(&code);
    let firmware = setup.firmware();
    let (mut cpu, _) = setup.machine(&firmware);
    let (mut first, mut second) = (Jit::new(), Jit::new());
    assert_eq!(
        cpu.run_until_with(2 + 20, None, &mut first),
        Stop::InstructionLimit
    );
    let bytes: Vec<u8> = [0x3105u16]
        .iter()
        .flat_map(|half| half.to_le_bytes())
        .collect();
    cpu.memory().load(AXI, &bytes).unwrap();
    for jit in [&mut second, &mut first] {
        assert_eq!(cpu.run_until_with(20, None, jit), Stop::InstructionLimit);
    }
    assert_eq!(cpu.reg(1), 10 + 50 + 50);
}

#[test]
fn a_strategy_taken_to_a_machine_with_a_smaller_count_of_writes_does_not_panic() {
    let code = sparse(&[(0, &[0x3101, branch(2, 0)])]);
    let setup = Setup::ram(&code);
    let firmware = setup.firmware();
    let mut jit = Jit::new();
    let (mut old, _) = setup.machine(&firmware);
    assert_eq!(
        old.run_until_with(2 + 20, None, &mut jit),
        Stop::InstructionLimit
    );
    old.memory().load(AXI, &[0x05, 0x31]).unwrap();
    assert_eq!(
        old.run_until_with(20, None, &mut jit),
        Stop::InstructionLimit
    );
    let (mut new, _) = setup.machine(&firmware);
    assert_eq!(
        new.run_until_with(2 + 20, None, &mut jit),
        Stop::InstructionLimit
    );
}
