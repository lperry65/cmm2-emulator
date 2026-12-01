//! The lockstep harness on small Thumb programs assembled by hand, as the core's own tests
//! assemble them: two machines from the same image, one under the interpreter and one under the
//! stub JIT.
//!
//! Each planted mutation must be caught at the boundary it was planted at, and the report must
//! name the field. The offsets and opcodes were checked with the core's tests.

use cmm2_core::oracle::{Config, Difference, FaultRegister, Lockstep, Mutation};
use cmm2_core::{Cpu, ExecutionStrategy, FLASH_BASE, Fault, Firmware, Irqs, MemoryMap, Stop};
use cmm2_jit::Stub;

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
