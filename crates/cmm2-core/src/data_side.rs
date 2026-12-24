//! The data side of the core: what a load or a store waits for. The values are the memory map's
//! business; here there is only time.
//!
//! The protection table says which addresses are cached (`attributes`), the data cache's tags
//! which loads hit (`cache`), and `costs` what the memory and the one bus to it take. The core's
//! own memories (ITCM, DTCM) and the peripherals cost nothing.
//!
//! The SDRAM has a second user, the display (`display_bursts`). It is busy until a time of its
//! own, apart from the core's bus, so a burst of the display is not on that bus. But the bus
//! does the core's work in order: what comes after an access to the SDRAM that waits for a burst
//! waits with it, whatever memory it is for. The bursts that can start before an access of the
//! core's go first, and when the two both wait for the memory, the one that had it less recently
//! goes first (RM0433, AXI interconnect, "Quality of service": equal priorities, least recently
//! used; the firmware leaves them alone). The bursts are worked out only when the core comes to
//! the SDRAM or the LTDC changes what it reads.

mod attributes;
mod cache;
mod costs;
mod display_bursts;
mod registers;

use std::cell::RefCell;
use std::rc::Rc;

use crate::clock::Clock;
use crate::firmware::{FLASH_BASE, FLASH_SIZE};
use crate::ltdc::Reads;
use crate::rcc::FmcClock;
use attributes::{Memory, Mpu};
use cache::{Cache, LINE};
use costs::{Bus, Fetch, MILLI, Sdram, SdramRegisters};
pub(crate) use display_bursts::DisplayReads;
use display_bursts::{Burst, Bursts};
pub(crate) use registers::{SdramController, SystemControl};

/// The FMC's SDRAM controller registers, SDCR1 to SDRTR (RM0433 22.9.6).
pub(crate) const FMC_SDRAM_BASE: u32 = 0x5200_4140;
pub(crate) const FMC_SDRAM_SIZE: u32 = 0x18;
/// The part of the system control space with the cache identification and the MPU, and the part
/// with the cache maintenance operations.
pub(crate) const SYSTEM_ID_BASE: u32 = CLIDR;
pub(crate) const SYSTEM_ID_SIZE: u32 = attributes::MPU_LAST + 4 - CLIDR;
pub(crate) const MAINTENANCE_BASE: u32 = 0xE000_EF50;
pub(crate) const MAINTENANCE_SIZE: u32 = 0x30;

const CLIDR: u32 = 0xE000_ED78;
const CTR: u32 = 0xE000_ED7C;
const CCSIDR: u32 = 0xE000_ED80;
// What the board reads in them. CCSIDR is read with CSSELR 0, the data cache, which is the only
// selection the firmware makes; CSSELR is not modelled.
const CLIDR_VALUE: u32 = 0x0900_0003;
const CTR_VALUE: u32 = 0x8303_C003;
const CCSIDR_VALUE: u32 = 0xF00F_E019;
// The data cache maintenance operations (ARMv7-M ARM B2.2.7).
const DCIMVAC: u32 = 0xE000_EF5C;
const DCISW: u32 = 0xE000_EF60;
const DCCMVAU: u32 = 0xE000_EF64;
const DCCMVAC: u32 = 0xE000_EF68;
const DCCSW: u32 = 0xE000_EF6C;
const DCCIMVAC: u32 = 0xE000_EF70;
const DCCISW: u32 = 0xE000_EF74;
/// `CCR.DC`, which turns the data cache on.
const CCR_DC: u32 = 1 << 16;

// What the board measured for what ST and ARM do not publish, in thousandths of a core cycle.
// The figures of a line fetch are from `tm_mem` on 7.00.00RC6 (the first of its two runs of 22
// December 2026). A block of 64 KB settles with three ways of each set keeping their lines and
// the fourth taking every miss, so 13 lines of 16 miss, and a missed line costs
//
//     (the row - the DTCM's row) a line / (13/16) + the DTCM's row a line
//
// cycles. A load in order asks for the next line after the last part of the one before, so its
// line is `first`, three parts, and the loads of the last part. A chase asks as soon as its word
// is in, so its line is the longer of the memory's time for one (its service) and `first` with
// its own load (0.75: the 3 cycles until the word can be used pass while the miss is waited for).
// A chase of 64 KB at a stride of 4096 misses every load, and in flash and SRAM the service is
// the longer, so its row is the service.
//
// The spacing of a line's four parts is the width and clock of the bus it comes over: 8 bytes are
// one beat of the 64-bit AXI bus at 240 MHz, two of the 32-bit bus to the D2 domain.
/// Flash. `ldr` costs 20.9 a line: the first part, 3 x 2.0, and two loads of 0.75.
const FLASH_FIRST: u64 = 13_400;
const FLASH_PART: u64 = 2_000;
/// The chase that misses every load, 14.5 a line: the flash is busy with a line for 1.1 longer
/// than until its first part.
const FLASH_SERVICE: u64 = 14_500;
/// SRAM1, 2 and 3. `ldr` costs 29.0 a line: the first part, 3 x 4.0, and two loads of 0.75.
const SRAM_FIRST: u64 = 15_500;
const SRAM_PART: u64 = 4_000;
/// The chase that misses every load, 22.0 a line.
const SRAM_SERVICE: u64 = 22_000;
/// SDRAM: the registers give the memory's time for a line, and the first part is that less the
/// three parts after it, plus the way from the core to the controller and back. `ldr` on an array
/// costs 102.3 a line: the memory's 79.1 (78.6, and 16.1 for a row opened once in 32 lines), the
/// way, and two loads of 0.75.
/// That is from the first run; the same sum on the second, 107.5 a line, gives 26.9. The shown
/// page's chase in one row, each load of which needs the one before, agrees with the first: its
/// lowest run is 44.4 a load, and 22 of memory, the way and 0.75 are 44.45.
const SDRAM_WAY: u64 = 21_700;
/// Fetching a whole line of AXI RAM into the cache, taken as the eight registers below. The
/// programs do not cache this RAM, so there is no figure for its parts but the bus's.
const AXI_LINE: u64 = 13_300;
const AXI_PART: u64 = 2_000;
/// Loads from AXI RAM that is not cached, one after the other, by their size: a byte, a
/// halfword and a word. A load on its own costs more on the board; which one a load is depends
/// on what needs its result, which the emulator does not follow yet, so the figures for a stream
/// are used for both.
const AXI_LOAD_BYTE: u64 = 8_300;
const AXI_LOAD_HALF: u64 = 6_300;
const AXI_LOAD: u64 = 5_000;
/// Eight registers from it, 13.3. The words after the second of one instruction share the rest
/// of that equally, as two (LDRD, VLDR of a double) cost two loads of a word.
const AXI_LOAD_EIGHT: u64 = 13_300;
const AXI_LOAD_MORE: u64 = (AXI_LOAD_EIGHT - 2 * AXI_LOAD) / 6;
/// Storing 32 bytes to AXI RAM in a stream, and writing back a line of it.
const AXI_STORE_LINE: u64 = 14_300;
/// One word every line.
const AXI_STORE_ALONE: u64 = 10_200;

/// The memories that take time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Flash,
    Axi,
    /// SRAM1, 2 and 3, in the D2 domain.
    Sram,
    Sdram,
}

impl Target {
    /// `None` for the core's own memories, the peripherals and the memories with no figure.
    fn of(address: u32) -> Option<Target> {
        match address {
            0x2400_0000..0x2408_0000 => Some(Target::Axi),
            0x3000_0000..0x3004_8000 => Some(Target::Sram),
            0xD000_0000..0xD200_0000 => Some(Target::Sdram),
            _ if address.wrapping_sub(FLASH_BASE) < FLASH_SIZE as u32 => Some(Target::Flash),
            _ => None,
        }
    }
}

/// An access of a memory that takes time.
#[derive(Clone, Copy)]
struct Access {
    target: Target,
    address: u32,
    bytes: u32,
    write: bool,
    /// How many accesses its instruction made before it.
    nth: u32,
}

struct State {
    clock: Clock,
    fmc_clock: FmcClock,
    mpu: Mpu,
    cache: Cache,
    cache_on: bool,
    bus: Bus,
    sdram_registers: SdramRegisters,
    /// The SDRAM's timing, and the kernel clock it was worked out for.
    sdram: (u64, Option<Sdram>),
    /// The open row of each of the SDRAM's banks.
    rows: [Option<u32>; 4],
    /// The address after the last store that went to memory.
    store_end: Option<u32>,
    /// The address after the last load that went to memory.
    load_end: Option<u32>,
    bursts: Bursts,
    /// When the SDRAM is done with what it was given, by the core or by the display.
    memory_free: u64,
    /// Whether the display had the SDRAM more recently than the core.
    display_went_last: bool,
}

/// A handle to the data side; clones share it. The memory map owns it.
#[derive(Clone)]
pub(crate) struct DataSide(Rc<RefCell<State>>);

impl DataSide {
    pub(crate) fn new(clock: Clock) -> DataSide {
        DataSide(Rc::new(RefCell::new(State {
            clock,
            fmc_clock: FmcClock::default(),
            mpu: Mpu::new(),
            cache: Cache::new(),
            cache_on: false,
            bus: Bus::new(),
            sdram_registers: registers::sdram_reset_values(),
            sdram: (0, None),
            rows: [None; 4],
            store_end: None,
            load_end: None,
            bursts: Bursts::default(),
            memory_free: 0,
            display_went_last: false,
        })))
    }

    /// The clock that says when a cache maintenance operation is made.
    #[cfg(test)]
    fn set_clock(&self, clock: Clock) {
        self.0.borrow_mut().clock = clock;
    }

    /// The handle by which the LTDC tells what it reads, for the display's share of the SDRAM.
    pub(crate) fn display_reads(&self) -> DisplayReads {
        DisplayReads::to(self.clone())
    }

    /// What the LTDC reads changes now: the bursts that start before now are of what it read
    /// until then. One that was asked for before now and still waits for the memory is dropped.
    fn display_changed(&self, reads: Reads) {
        let mut state = self.0.borrow_mut();
        if reads != state.bursts.told() {
            let at = state.clock.now() * MILLI;
            state.run_bursts(at);
            state.bursts.change(reads, at);
        }
    }

    /// Catches up with the display's bursts that start before cycle `now`, with no access of the
    /// core's.
    #[cfg(test)]
    fn catch_up(&self, now: u64) {
        self.0.borrow_mut().run_bursts(now * MILLI);
    }

    pub(crate) fn set_fmc_clock(&self, fmc_clock: FmcClock) {
        self.0.borrow_mut().fmc_clock = fmc_clock;
    }

    /// CCR as the core has it now.
    pub(crate) fn set_ccr(&self, ccr: u32) {
        self.0.borrow_mut().cache_on = ccr & CCR_DC != 0;
    }

    /// A register of the SDRAM controller as written.
    pub(crate) fn sdram_register(&self, address: u32, value: u32) {
        let mut state = self.0.borrow_mut();
        let registers = &mut state.sdram_registers;
        match address.wrapping_sub(FMC_SDRAM_BASE) {
            0x00 => registers.sdcr1 = value,
            0x04 => registers.sdcr2 = value,
            0x08 => registers.sdtr1 = value,
            0x0C => registers.sdtr2 = value,
            0x14 => registers.sdrtr = value,
            _ => return,
        }
        state.sdram = (0, None);
    }

    /// A write to the MPU or to a cache maintenance operation.
    pub(crate) fn system_write(&self, address: u32, value: u32) {
        let mut state = self.0.borrow_mut();
        let now = state.clock.now();
        let cleaned = match address {
            DCIMVAC => {
                state.cache.invalidate(value);
                None
            }
            DCISW => {
                state.cache.invalidate_way(value);
                None
            }
            DCCMVAU | DCCMVAC => state.cache.clean(value),
            DCCSW => state.cache.clean_way(value),
            DCCIMVAC => {
                let line = state.cache.clean(value);
                state.cache.invalidate(value);
                line
            }
            DCCISW => {
                let line = state.cache.clean_way(value);
                state.cache.invalidate_way(value);
                line
            }
            _ => {
                state.mpu.write(address, value);
                None
            }
        };
        if let Some(line) = cleaned {
            // the core goes on; a full store buffer holds up the next access that needs room in
            // it, a store or a load that pushes a dirty line out
            if let Some(target) = Target::of(line) {
                state.on_memory(target, now, |state| {
                    if let Some(cost) = state.write_back_cost(line) {
                        state.bus.put(now, cost, line);
                    }
                });
            }
        }
    }

    /// The register at `address`, if it is one that is modelled here.
    pub(crate) fn system_read(&self, address: u32) -> Option<u32> {
        match address {
            CLIDR => Some(CLIDR_VALUE),
            CTR => Some(CTR_VALUE),
            CCSIDR => Some(CCSIDR_VALUE),
            _ => self.0.borrow().mpu.read(address),
        }
    }

    /// The cycles that the core waits, beyond what the instruction charges, for an access of
    /// `bytes` at `address` made at cycle `now`, after `nth` others of its instruction.
    pub(crate) fn access(&self, address: u32, bytes: u32, write: bool, now: u64, nth: u32) -> u32 {
        let Some(target) = Target::of(address) else {
            return 0;
        };
        let access = Access {
            target,
            address,
            bytes,
            write,
            nth,
        };
        self.0.borrow_mut().access(access, now)
    }

    /// A system reset: the cache is emptied, the table and the SDRAM's settings are as at
    /// reset, and the bus is idle. Whether the cache is on is the core's, which tells CCR's
    /// reset value itself.
    pub(crate) fn reset(&self) {
        let mut state = self.0.borrow_mut();
        state.mpu.reset();
        state.cache.reset();
        state.bus = Bus::new();
        state.sdram_registers = registers::sdram_reset_values();
        state.sdram = (0, None);
        state.rows = [None; 4];
        state.store_end = None;
        state.load_end = None;
        state.bursts = Bursts::default();
        state.memory_free = 0;
        state.display_went_last = false;
    }
}

impl State {
    /// Does `work`, the core's, on `target` at cycle `now`. For the SDRAM the bursts of the
    /// display that go first are done before, so that the rows are as they leave them, and the
    /// bus is held until the memory is the core's.
    fn on_memory<T>(&mut self, target: Target, now: u64, work: impl FnOnce(&mut State) -> T) -> T {
        if target != Target::Sdram {
            return work(self);
        }
        let start = self.turn(self.bus.ready(now));
        self.bus.hold(start);
        let done = work(self);
        self.memory_free = self.bus.free();
        done
    }

    /// Gives the memory to the display for its bursts that go before an access of the core's
    /// that is ready at time `ready`, and gives when that access starts.
    fn turn(&mut self, ready: u64) -> u64 {
        self.bursts.skip_to(ready.max(self.memory_free));
        while let Some(burst) = self.bursts.next() {
            let start = ready.max(self.memory_free);
            let its_start = burst.at.max(self.memory_free);
            // when both wait for it, they take turns
            if its_start > start || its_start == start && self.display_went_last {
                break;
            }
            self.burst(burst);
        }
        self.display_went_last = false;
        ready.max(self.memory_free)
    }

    /// Does the bursts that start before time `until`.
    fn run_bursts(&mut self, until: u64) {
        self.bursts.skip_to(until);
        while let Some(burst) = self.bursts.next()
            && burst.at.max(self.memory_free) < until
        {
            self.burst(burst);
        }
    }

    /// A burst of the display. It opens the rows it reads, and no access of the core's goes on in
    /// a burst after it.
    fn burst(&mut self, burst: Burst) {
        let cost = self.sdram_time(burst.address, burst.bytes, |sdram| sdram.read(burst.bytes));
        self.memory_free = burst.at.max(self.memory_free) + cost;
        self.display_went_last = true;
        let on_the_sdram = |&mut end: &mut u32| Target::of(end - 1) == Some(Target::Sdram);
        self.store_end.take_if(on_the_sdram);
        self.load_end.take_if(on_the_sdram);
        self.bursts.take();
    }

    fn access(&mut self, access: Access, now: u64) -> u32 {
        let memory = if self.cache_on {
            self.mpu.memory(access.address)
        } else {
            Memory::NonCacheable
        };
        let Memory::Cached {
            write_back,
            write_allocate,
        } = memory
        else {
            return if access.write {
                self.store(access, now)
            } else {
                self.load(access, now)
            };
        };
        // an unaligned access can take two lines
        let first = access.bytes.min(LINE - access.address % LINE);
        let part = Access {
            bytes: first,
            ..access
        };
        let mut wait = if access.write {
            self.cached_store(part, write_back, write_allocate, now)
        } else {
            self.cached_load(part, now)
        };
        if first < access.bytes {
            let rest = Access {
                address: access.address.wrapping_add(first),
                bytes: access.bytes - first,
                ..access
            };
            wait += self.access(rest, now + u64::from(wait));
        }
        wait
    }

    fn cached_load(&mut self, access: Access, now: u64) -> u32 {
        let Access {
            target,
            address,
            bytes,
            ..
        } = access;
        if self.cache.hit(address, false) {
            return self.bus.arrived(now, address, bytes);
        }
        let victim = self.cache.fill(address, false);
        let mut wait = self.on_memory(target, now, |state| {
            let fetch = state.line_fetch(target, address);
            state.bus.fetch(now, fetch, address)
        });
        if let Some(line) = victim {
            wait += self.write_back(now + u64::from(wait), line);
        }
        wait
    }

    fn cached_store(
        &mut self,
        access: Access,
        write_back: bool,
        write_allocate: bool,
        now: u64,
    ) -> u32 {
        let address = access.address;
        if self.cache.hit(address, write_back) {
            return if write_back {
                0
            } else {
                self.store(access, now)
            };
        }
        if !(write_back && write_allocate) {
            return self.store(access, now);
        }
        // the line is fetched behind the store, which the core does not wait for
        let victim = self.cache.fill(address, true);
        let mut wait = self.bus.make_room(now, address);
        let room = now + u64::from(wait);
        wait += self.on_memory(access.target, room, |state| {
            let fetch = state.line_fetch(access.target, address);
            state.bus.post_fetch(room, fetch, address)
        });
        if let Some(line) = victim {
            wait += self.write_back(now + u64::from(wait), line);
        }
        wait
    }

    /// Writes a dirty line to its memory behind the core's back, for an access that waits for
    /// room in the store buffer.
    fn write_back(&mut self, now: u64, line: u32) -> u32 {
        let Some(target) = Target::of(line).filter(|&target| target != Target::Flash) else {
            return 0;
        };
        let wait = self.bus.make_room(now, line);
        let room = now + u64::from(wait);
        wait + self.on_memory(target, room, |state| match state.write_back_cost(line) {
            Some(cost) => state.bus.post(room, cost, line),
            None => 0,
        })
    }

    /// What writing a dirty line to its memory takes on the bus, or `None` for a memory that
    /// takes no writes.
    fn write_back_cost(&mut self, line: u32) -> Option<u64> {
        let cost = match Target::of(line) {
            Some(Target::Sdram) => self.sdram_time(line, LINE, |sdram| sdram.write(LINE, false)),
            Some(Target::Axi) => AXI_STORE_LINE,
            // no figure: the time the memory is busy with one read
            Some(Target::Sram) => SRAM_SERVICE,
            Some(Target::Flash) | None => return None,
        };
        self.store_end = Some(line + LINE);
        Some(cost)
    }

    fn line_fetch(&mut self, target: Target, address: u32) -> Fetch {
        let fetch = |first, part, service| Fetch {
            first,
            part,
            service,
        };
        match target {
            Target::Flash => fetch(FLASH_FIRST, FLASH_PART, FLASH_SERVICE),
            Target::Sram => fetch(SRAM_FIRST, SRAM_PART, SRAM_SERVICE),
            Target::Axi => fetch(AXI_LINE - 3 * AXI_PART, AXI_PART, AXI_LINE),
            Target::Sdram => {
                // the whole line, which is in one row, wherever in it the word asked for is
                let line = address & !(LINE - 1);
                let service = self.sdram_time(line, LINE, |sdram| sdram.read(LINE));
                // no SDRAM clock, no memory
                let Some(sdram) = self.sdram.1 else {
                    return fetch(0, 0, 0);
                };
                let part = sdram.read_on(LINE / 4);
                fetch(
                    (service + SDRAM_WAY).saturating_sub(3 * part),
                    part,
                    service,
                )
            }
        }
    }

    /// A load that goes to memory, past the cache.
    fn load(&mut self, access: Access, now: u64) -> u32 {
        self.on_memory(access.target, now, |state| {
            state.load_from_memory(access, now)
        })
    }

    fn load_from_memory(&mut self, access: Access, now: u64) -> u32 {
        let Access {
            target,
            address,
            bytes,
            nth,
            ..
        } = access;
        // the next word of the same instruction goes on in the same burst
        let goes_on = nth > 0 && self.load_end == Some(address);
        let cost = match target {
            Target::Axi if nth >= 2 => AXI_LOAD_MORE,
            Target::Axi => match bytes {
                1 => AXI_LOAD_BYTE,
                2 => AXI_LOAD_HALF,
                _ => AXI_LOAD,
            },
            Target::Sdram => self.sdram_time(address, bytes, |sdram| {
                if goes_on {
                    sdram.read_on(bytes)
                } else {
                    sdram.read(bytes)
                }
            }),
            // no figure for these
            Target::Flash | Target::Sram => 0,
        };
        self.load_end = Some(address.wrapping_add(bytes));
        self.bus.load(now, cost)
    }

    /// A store that goes to memory. The core waits only if the store buffer is full.
    fn store(&mut self, access: Access, now: u64) -> u32 {
        let Access {
            target, address, ..
        } = access;
        // no figure for SRAM that is not cached, and the flash is programmed by its controller
        if matches!(target, Target::Flash | Target::Sram) {
            return 0;
        }
        let wait = self.bus.make_room(now, address);
        let room = now + u64::from(wait);
        wait + self.on_memory(target, room, |state| state.store_to_memory(access, room))
    }

    fn store_to_memory(&mut self, access: Access, now: u64) -> u32 {
        let Access {
            target,
            address,
            bytes,
            ..
        } = access;
        let goes_on = self.store_end == Some(address);
        let cost = match target {
            Target::Axi if goes_on => AXI_STORE_LINE * u64::from(bytes) / u64::from(LINE),
            Target::Axi => AXI_STORE_ALONE,
            Target::Sdram => self.sdram_time(address, bytes, |sdram| sdram.write(bytes, goes_on)),
            Target::Flash | Target::Sram => return 0,
        };
        self.store_end = Some(address.wrapping_add(bytes));
        self.bus.post(now, cost, address)
    }

    /// The time `access`, of `bytes` at `address`, takes of the SDRAM: with a change of row for
    /// the row of its first byte and for that of its last, each if its bank has another one
    /// open. Nothing while the controller has no clock.
    fn sdram_time(&mut self, address: u32, bytes: u32, access: impl Fn(&Sdram) -> u64) -> u64 {
        let hz = self.fmc_clock.hz();
        if self.sdram.0 != hz || self.sdram.1.is_none() {
            self.sdram = (hz, Sdram::new(&self.sdram_registers, hz));
        }
        let Some(sdram) = self.sdram.1 else {
            return 0;
        };
        let changes: u64 = [address, address.wrapping_add(bytes - 1)]
            .into_iter()
            .map(|byte| {
                let (bank, row) = sdram.bank_and_row(byte);
                let other = self.rows[bank].replace(row) != Some(row);
                if other { sdram.row_change() } else { 0 }
            })
            .sum();
        access(&sdram) + changes
    }
}

#[cfg(test)]
mod board_tests;
#[cfg(test)]
mod display_tests;
#[cfg(test)]
mod registers_tests;
#[cfg(test)]
mod tests;
