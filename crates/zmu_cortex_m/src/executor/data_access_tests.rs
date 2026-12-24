//! The hook that tells the embedder's bus of each data access of an instruction, and charges
//! what it says the access waited.

use std::cell::RefCell;
use std::rc::Rc;

use crate::Processor;
use crate::bus::Bus;
use crate::core::fault::{Fault, FaultTrapMode};
use crate::core::instruction::instruction_size;
use crate::core::register::{BaseReg, Reg};
use crate::core::reset::Reset;
use crate::decoder::{decode_16, decode_32};
use crate::executor::Executor;

/// What the bus was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Call {
    addr: u32,
    bytes: u32,
    write: bool,
    now: u64,
    nth: u32,
}

#[derive(Default)]
struct Record {
    calls: Vec<Call>,
    ccr: Vec<u32>,
}

/// A bus that says every access waited `WAIT` cycles, with a memory of its own.
struct Recorder(Rc<RefCell<Record>>);

const WAIT: u32 = 10;
const MEMORY: u32 = 0x3000_0000;
const MEMORY_BYTES: u32 = 4096;
const BASE: u32 = MEMORY + 0x100;
/// The same place in the core's own RAM.
const OWN: u32 = 0x2000_0100;

/// Whether `address` is in the bus's memory.
fn mine(address: u32) -> bool {
    address.wrapping_sub(MEMORY) < MEMORY_BYTES
}

/// What an access of the bus's memory, which reads as 0 and keeps nothing, gives.
fn at<T: Default>(address: u32) -> Result<T, Fault> {
    mine(address).then(T::default).ok_or(Fault::Preciserr)
}

impl Bus for Recorder {
    fn read32(&mut self, address: u32) -> Result<u32, Fault> {
        at(address)
    }
    fn read16(&self, address: u32) -> Result<u16, Fault> {
        at(address)
    }
    fn read8(&self, address: u32) -> Result<u8, Fault> {
        at(address)
    }
    fn write32(&mut self, address: u32, _: u32) -> Result<(), Fault> {
        at(address)
    }
    fn write16(&mut self, address: u32, _: u16) -> Result<(), Fault> {
        at(address)
    }
    fn write8(&mut self, address: u32, _: u8) -> Result<(), Fault> {
        at(address)
    }
    fn in_range(&self, address: u32) -> bool {
        mine(address)
    }
    fn data_access(&mut self, addr: u32, bytes: u32, write: bool, now: u64, nth: u32) -> u32 {
        self.0.borrow_mut().calls.push(Call {
            addr,
            bytes,
            write,
            now,
            nth,
        });
        WAIT
    }
    fn ccr_written(&mut self, ccr: u32) {
        self.0.borrow_mut().ccr.push(ccr);
    }
}

/// A core with the recording bus, its registers set for the forms below.
fn core() -> (Processor, Rc<RefCell<Record>>) {
    let record = Rc::new(RefCell::new(Record::default()));
    let mut core = Processor::new();
    core.device(Some(Box::new(Recorder(record.clone()))));
    core.cpacr = 0x00f0_0000;
    core.set_r(Reg::R1, BASE);
    core.set_r(Reg::R2, 0);
    core.set_r(Reg::SP, BASE + 0x80);
    core.cycle_count = 1000;
    (core, record)
}

/// Runs one instruction and gives the cycles it returns.
fn run(core: &mut Processor, opcode: u32) -> u32 {
    let instruction = if opcode > 0xFFFF {
        decode_32(opcode)
    } else {
        decode_16(opcode as u16)
    };
    core.execute(&instruction, instruction_size(&instruction))
}

/// The cycles the same instruction takes with a bus that makes it wait for nothing.
fn base_cycles(opcode: u32, setup: impl Fn(&mut Processor)) -> u32 {
    let mut core = core().0;
    core.device(None);
    core.set_r(Reg::R1, OWN);
    core.set_r(Reg::SP, OWN + 0x80);
    setup(&mut core);
    run(&mut core, opcode)
}

/// The offset from `BASE`, the bytes and whether it is a write.
type Access = (u32, u32, bool);
/// A name, an opcode and the accesses it makes.
type Form = (&'static str, u32, &'static [Access]);

/// Each load and store form and the accesses it makes, in order: the offset from `BASE`, the
/// bytes and whether it is a write.
const FORMS: &[Form] = &[
    ("ldr", 0x6808, &[(0, 4, false)]),
    ("str", 0x6008, &[(0, 4, true)]),
    ("ldrb", 0x7808, &[(0, 1, false)]),
    ("strb", 0x7008, &[(0, 1, true)]),
    ("ldrh", 0x8808, &[(0, 2, false)]),
    ("strh", 0x8008, &[(0, 2, true)]),
    ("ldrsb", 0x5688, &[(0, 1, false)]),
    ("ldrsh", 0x5E88, &[(0, 2, false)]),
    ("ldr reg", 0x5888, &[(0, 4, false)]),
    ("str reg", 0x5088, &[(0, 4, true)]),
    (
        "ldm",
        0xC90D,
        &[(0, 4, false), (4, 4, false), (8, 4, false)],
    ),
    ("stm", 0xC10D, &[(0, 4, true), (4, 4, true), (8, 4, true)]),
    ("push", 0xB403, &[(0x78, 4, true), (0x7C, 4, true)]),
    ("pop", 0xBC03, &[(0x80, 4, false), (0x84, 4, false)]),
    (
        "ldmdb",
        0xE911_000C,
        &[(0xFFFF_FFF8, 4, false), (0xFFFF_FFFC, 4, false)],
    ),
    (
        "stmdb",
        0xE901_000C,
        &[(0xFFFF_FFF8, 4, true), (0xFFFF_FFFC, 4, true)],
    ),
    ("ldrd", 0xE9D1_2300, &[(0, 4, false), (4, 4, false)]),
    ("strd", 0xE9C1_2300, &[(0, 4, true), (4, 4, true)]),
    ("ldrex", 0xE851_0F00, &[(0, 4, false)]),
    ("ldrexb", 0xE8D1_0F4F, &[(0, 1, false)]),
    ("ldrexh", 0xE8D1_0F5F, &[(0, 2, false)]),
    ("ldrt", 0xF851_0E00, &[(0, 4, false)]),
    ("strt", 0xF841_0E00, &[(0, 4, true)]),
    ("tbb", 0xE8D1_F002, &[(0, 1, false)]),
    ("tbh", 0xE8D1_F012, &[(0, 2, false)]),
    ("vldr s", 0xED91_0A00, &[(0, 4, false)]),
    ("vstr s", 0xED81_0A00, &[(0, 4, true)]),
    ("vldr d", 0xED91_0B00, &[(0, 4, false), (4, 4, false)]),
    ("vstr d", 0xED81_0B00, &[(0, 4, true), (4, 4, true)]),
    (
        "vldm d",
        0xECB1_0B04,
        &[(0, 4, false), (4, 4, false), (8, 4, false), (12, 4, false)],
    ),
    (
        "vstm d",
        0xECA1_0B04,
        &[(0, 4, true), (4, 4, true), (8, 4, true), (12, 4, true)],
    ),
    ("vpush", 0xED2D_8B02, &[(0x78, 4, true), (0x7C, 4, true)]),
    ("vpop", 0xECBD_8B02, &[(0x80, 4, false), (0x84, 4, false)]),
];

#[test]
fn every_load_and_store_form_tells_the_bus_of_each_access_and_is_charged_its_waits() {
    for &(name, opcode, accesses) in FORMS {
        let (mut core, record) = core();
        let cycles = run(&mut core, opcode);
        let calls = record.borrow().calls.clone();
        let expected: Vec<Call> = accesses
            .iter()
            .enumerate()
            .map(|(i, &(offset, bytes, write))| Call {
                addr: BASE.wrapping_add(offset),
                bytes,
                write,
                // each at its own time: a cycle a register, and the waits of those before
                now: 1000 + i as u64 * u64::from(WAIT + 1),
                nth: i as u32,
            })
            .collect();
        assert_eq!(calls, expected, "{name}");
        assert_eq!(
            cycles,
            base_cycles(opcode, |_| {}) + WAIT * accesses.len() as u32,
            "{name}"
        );
    }
}

#[test]
fn a_literal_load_from_the_cores_own_code_is_told_too() {
    let (mut core, record) = core();
    core.set_pc(0x40);
    run(&mut core, 0x4801); // ldr r0, [pc, #4]
    let calls = record.borrow().calls.clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].addr < 0x100, "{:?}", calls[0]);
}

// The DTCM is the core's own, at the core's own speed: there is nothing to ask.
#[test]
fn an_access_of_the_cores_own_ram_is_not_told() {
    let (mut core, record) = core();
    core.set_r(Reg::R1, OWN);
    for opcode in [0x6808, 0x6008, 0xC90D] {
        let cycles = run(&mut core, opcode);
        assert_eq!(cycles, base_cycles(opcode, |_| {}), "{opcode:#010x}");
        core.set_r(Reg::R1, OWN);
    }
    assert_eq!(record.borrow().calls, []);
}

#[test]
fn a_store_exclusive_that_fails_makes_no_access() {
    for opcode in [0xE841_0200, 0xE8C1_0F42, 0xE8C1_0F52] {
        let (mut core, record) = core();
        let cycles = run(&mut core, opcode);
        assert!(record.borrow().calls.is_empty(), "{opcode:#010x}");
        assert_eq!(cycles, base_cycles(opcode, |_| {}), "{opcode:#010x}");
    }
}

#[test]
fn a_store_exclusive_that_passes_is_told() {
    let (mut core, record) = core();
    run(&mut core, 0xE851_0F00); // ldrex r0, [r1]
    record.borrow_mut().calls.clear();
    run(&mut core, 0xE841_0200); // strex r2, r0, [r1]
    assert_eq!(record.borrow().calls.len(), 1);
    assert!(record.borrow().calls[0].write);
}

#[test]
fn a_faulting_instruction_is_charged_its_entry_and_the_waits_of_the_accesses_it_completed() {
    let (mut core, record) = core();
    core.fault_trap_mode(FaultTrapMode::none());
    // the third word of the load is past the end of the bus's memory
    let end = MEMORY + MEMORY_BYTES;
    core.set_r(Reg::R1, end - 8);
    core.set_msp(BASE + 0x200);
    let cycles = run(&mut core, 0xC90D);
    assert_eq!(
        record.borrow().calls.len(),
        2,
        "the faulting access is not told"
    );
    assert_eq!(cycles, 12 + 2 * WAIT);
}

#[test]
fn the_waits_of_an_instruction_are_charged_once() {
    let (mut core, record) = core();
    let first = run(&mut core, 0x6808);
    core.set_r(Reg::R1, BASE);
    let second = run(&mut core, 0x2000); // movs r0, #0
    assert_eq!(record.borrow().calls.len(), 1);
    core.cycle_count = 2000;
    core.set_r(Reg::R1, BASE);
    run(&mut core, 0x6808);
    let again = record.borrow().calls[1];
    assert_eq!((again.now, again.nth), (2000, 0), "the count starts again");
    assert_eq!(first, base_cycles(0x6808, |_| {}) + WAIT);
    assert_eq!(second, 1);
}

#[test]
fn a_write_of_ccr_and_a_reset_tell_the_bus() {
    let (mut core, record) = core();
    core.write32(0xE000_ED14, 0x0007_0200).unwrap();
    assert_eq!(record.borrow().ccr, [0x0007_0200]);
    let _ = core.reset();
    assert_eq!(record.borrow().ccr, [0x0007_0200, crate::CCR_RESET]);
}
