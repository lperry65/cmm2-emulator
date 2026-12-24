//! What the memories cost, in thousandths of a core cycle, and the bus they share.

use std::collections::VecDeque;

use super::cache::LINE;
use crate::clock::CORE_HZ;

pub(super) const MILLI: u64 = 1000;

/// The FMC's SDRAM registers that set the timing (RM0433 22.9.5). The memory at 0xD0000000 is
/// SDRAM bank 2, which takes its own SDCR2 and SDTR2, but SDCLK, RPIPE, tRP and tRC are set for
/// both banks in SDCR1 and SDTR1.
pub(super) struct SdramRegisters {
    pub(super) sdcr1: u32,
    pub(super) sdcr2: u32,
    pub(super) sdtr1: u32,
    pub(super) sdtr2: u32,
    pub(super) sdrtr: u32,
}

/// The SDRAM's timing, worked out from the registers and the controller's kernel clock.
#[derive(Clone, Copy)]
pub(super) struct Sdram {
    /// An SDRAM clock, and a kernel clock, in thousandths of a core cycle.
    clock: u64,
    kernel: u64,
    /// The data bus, in bytes a beat.
    width: u32,
    cas: u64,
    /// The read pipe, in kernel clocks.
    rpipe: u64,
    trcd: u64,
    trp: u64,
    twr: u64,
    /// The refresh takes tRC of every COUNT + 1 SDRAM clocks.
    refresh_clocks: u64,
    trc: u64,
    row_bytes: u32,
    rows: u32,
    banks: u32,
}

/// The `n` bits of `value` from bit `low`.
fn field(value: u32, low: u32, n: u32) -> u64 {
    u64::from(value >> low & ((1 << n) - 1))
}

impl Sdram {
    /// `None` while there is no SDRAM clock: the kernel clock is off, or SDCLK is disabled.
    pub(super) fn new(registers: &SdramRegisters, kernel_hz: u64) -> Option<Sdram> {
        let SdramRegisters {
            sdcr1,
            sdcr2,
            sdtr1,
            sdtr2,
            sdrtr,
        } = *registers;
        // SDCLK: 2 or 3 kernel clocks a period; 0 is off and 1 reserved
        let divider = field(sdcr1, 10, 2);
        if kernel_hz == 0 || divider < 2 {
            return None;
        }
        let kernel = CORE_HZ * MILLI / kernel_hz;
        let width = 1 << field(sdcr2, 4, 2);
        let columns = 8 + field(sdcr2, 0, 2) as u32;
        let twr = field(sdtr2, 16, 4) + 1;
        let trcd = field(sdtr2, 24, 4) + 1;
        Some(Sdram {
            clock: CORE_HZ * divider * MILLI / kernel_hz,
            kernel,
            width,
            cas: field(sdcr2, 7, 2),
            rpipe: field(sdcr1, 13, 2),
            // RM0433: tRCD is replaced by tWR when that is longer
            trcd: trcd.max(twr),
            trp: field(sdtr1, 20, 4) + 1,
            twr,
            refresh_clocks: field(sdrtr, 1, 13) + 1,
            trc: field(sdtr1, 12, 4) + 1,
            row_bytes: width << columns,
            rows: 1 << (11 + field(sdcr2, 2, 2)),
            banks: 2 << field(sdcr2, 6, 1),
        })
    }

    fn beats(&self, bytes: u32) -> u64 {
        u64::from(bytes.div_ceil(self.width))
    }

    /// A time with the refresh's share of it added. A refresh count not yet set up, too short
    /// for even the refreshes, adds nothing.
    fn refreshed(&self, time: u64) -> u64 {
        match self.refresh_clocks.checked_sub(self.trc) {
            Some(left) if left > 0 => time * self.refresh_clocks / left,
            _ => time,
        }
    }

    /// A read: CAS latency and the read pipe, then the beats.
    pub(super) fn read(&self, bytes: u32) -> u64 {
        self.refreshed((self.beats(bytes) + self.cas) * self.clock + self.rpipe * self.kernel)
    }

    /// The beats of a read that goes on from the one before, in the same burst.
    pub(super) fn read_on(&self, bytes: u32) -> u64 {
        self.refreshed(u64::from(bytes) * self.clock / u64::from(self.width))
    }

    /// A store. One that goes on from the last costs its bytes on the bus; any other costs whole
    /// beats and the write recovery.
    pub(super) fn write(&self, bytes: u32, goes_on: bool) -> u64 {
        self.refreshed(if goes_on {
            u64::from(bytes) * self.clock / u64::from(self.width)
        } else {
            (self.beats(bytes) + self.twr) * self.clock
        })
    }

    /// Closing a row and opening another of the same bank.
    pub(super) fn row_change(&self) -> u64 {
        self.refreshed((self.trp + self.trcd) * self.clock)
    }

    /// The bank and the row of an address in SDRAM (RM0433 table 164): the bank is above the row
    /// and the row above the column.
    pub(super) fn bank_and_row(&self, address: u32) -> (usize, u32) {
        let row = address / self.row_bytes;
        ((row / self.rows % self.banks) as usize, row % self.rows)
    }
}

/// A line comes in this many parts of 8 bytes, the one asked for first and the others after it,
/// wrapping round the line (critical word first).
const PARTS: u32 = 4;
const PART_BYTES: u32 = LINE / PARTS;

/// How a line comes in from a memory. A request made while the memory is busy with the one before
/// starts when that is done.
#[derive(Clone, Copy)]
pub(super) struct Fetch {
    /// From the start of the request until the first part is at the core.
    pub(super) first: u64,
    /// From one part to the next.
    pub(super) part: u64,
    /// How long the memory is busy with it: the next request can start after this.
    pub(super) service: u64,
}

/// A line whose parts are still on their way.
struct Arriving {
    line: u32,
    /// When the first part is in, and which one that is.
    first_at: u64,
    critical: u32,
    part: u64,
}

impl Arriving {
    fn new(address: u32, first_at: u64, part: u64) -> Arriving {
        Arriving {
            line: address & !(LINE - 1),
            first_at,
            critical: address % LINE / PART_BYTES,
            part,
        }
    }

    fn last_at(&self) -> u64 {
        self.first_at + u64::from(PARTS - 1) * self.part
    }

    /// When the part that holds the byte at `address` is in.
    fn part_at(&self, address: u32) -> u64 {
        let part = address % LINE / PART_BYTES;
        self.first_at + u64::from((part + PARTS - self.critical) % PARTS) * self.part
    }
}

/// How many stores wait for the bus before the core has to. The Cortex-M7 does not publish it,
/// so this is a choice: four entries of 8 bytes. It moves only the time a short burst takes, not
/// the rate of a long one.
pub(super) const STORE_ENTRIES: usize = 4;
const ENTRY_BYTES: u32 = 8;

/// The one bus behind the core's caches: when it will be free, and the stores still waiting for
/// it.
pub(super) struct Bus {
    /// When the bus has done all it was given.
    free: u64,
    /// The stores not yet on the memory: the 8 bytes each holds, and when it is done. Cache
    /// maintenance can leave more than [`STORE_ENTRIES`] of them.
    stores: VecDeque<(u32, u64)>,
    /// How far the core is past the whole cycle it counts, in thousandths: a wait ends on a time
    /// of the bus's, and the core counts whole cycles.
    carry: u64,
    arriving: Vec<Arriving>,
}

impl Bus {
    pub(super) fn new() -> Bus {
        Bus {
            free: 0,
            stores: VecDeque::with_capacity(STORE_ENTRIES),
            carry: 0,
            arriving: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn carry(&self) -> u64 {
        self.carry
    }

    #[cfg(test)]
    pub(super) fn set_carry(&mut self, carry: u64) {
        self.carry = carry;
    }

    /// When work given to the bus at cycle `now` would start on it.
    pub(super) fn ready(&self, now: u64) -> u64 {
        self.free.max(self.core_time(now))
    }

    /// Keeps the bus until time `start`, for work that cannot start before.
    pub(super) fn hold(&mut self, start: u64) {
        self.free = self.free.max(start);
    }

    /// When the bus has done all it was given.
    pub(super) fn free(&self) -> u64 {
        self.free
    }

    /// The core's time when it has counted `now` cycles.
    fn core_time(&self, now: u64) -> u64 {
        now * MILLI + self.carry
    }

    /// Waits from cycle `now` until `at`, and gives the whole cycles that takes. The core is then
    /// at `at`; a time it is at or past already leaves it where it is.
    fn wait_until(&mut self, now: u64, at: u64) -> u32 {
        if at <= self.core_time(now) {
            return 0;
        }
        self.carry = at % MILLI;
        (at / MILLI - now) as u32
    }

    /// A load that takes `cost` on the bus, asked for at cycle `now`: it waits for the bus and
    /// then for its own time. Gives the cycles the core waits.
    pub(super) fn load(&mut self, now: u64, cost: u64) -> u32 {
        self.free = self.free.max(self.core_time(now)) + cost;
        self.wait_until(now, self.free)
    }

    /// A load of the line of `address`, asked for at cycle `now`: the memory starts on it once it
    /// is done with what it had, and the core waits for the part it needs, which comes first. The
    /// rest of the line comes behind the core.
    pub(super) fn fetch(&mut self, now: u64, fetch: Fetch, address: u32) -> u32 {
        let start = self.free.max(self.core_time(now));
        let first_at = start + fetch.first;
        let wait = self.wait_until(now, first_at);
        self.free = start + fetch.service;
        let now = now + u64::from(wait);
        self.arrives(now, Arriving::new(address, first_at, fetch.part));
        wait
    }

    /// The same for a store that the core does not wait for.
    pub(super) fn post_fetch(&mut self, now: u64, fetch: Fetch, address: u32) -> u32 {
        let wait = self.post(now, fetch.service, address);
        let first_at = self.free - fetch.service + fetch.first;
        let now = now + u64::from(wait);
        self.arrives(now, Arriving::new(address, first_at, fetch.part));
        wait
    }

    fn arrives(&mut self, now: u64, line: Arriving) {
        let at = self.core_time(now);
        self.arriving.retain(|other| other.last_at() > at);
        self.arriving.push(line);
    }

    /// What a load of `bytes` that hits the line of `address` waits, if the line is still on its
    /// way.
    pub(super) fn arrived(&mut self, now: u64, address: u32, bytes: u32) -> u32 {
        let line = address & !(LINE - 1);
        // the latest fetch of it is the one that counts
        let Some(at) = self
            .arriving
            .iter()
            .rev()
            .find(|arriving| arriving.line == line)
            .map(|arriving| {
                arriving
                    .part_at(address)
                    .max(arriving.part_at(address + bytes - 1))
            })
        else {
            return 0;
        };
        self.wait_until(now, at)
    }

    /// A store, or other work that the core does not wait for, that takes `cost` on the bus.
    /// Gives the cycles the core waits for room in the store buffer.
    pub(super) fn post(&mut self, now: u64, cost: u64, address: u32) -> u32 {
        let wait = self.make_room(now, address);
        self.put(now + u64::from(wait), cost, address);
        wait
    }

    /// Waits until the store buffer can take the entry of `address`: there is no wait if it
    /// merges with the last one, or else fewer than [`STORE_ENTRIES`] are left.
    pub(super) fn make_room(&mut self, now: u64, address: u32) -> u32 {
        self.retire(now);
        let held = self.stores.len();
        if self.merges(address) || held < STORE_ENTRIES {
            return 0;
        }
        // the buffer can hold more, so the wait is for the one whose end leaves room
        let (_, done) = self.stores[held - STORE_ENTRIES];
        self.stores.drain(..=held - STORE_ENTRIES);
        self.wait_until(now, done)
    }

    /// Gives the bus work that takes `cost`, without a wait, whatever the buffer holds. A cache
    /// maintenance operation does no more than this.
    pub(super) fn put(&mut self, now: u64, cost: u64, address: u32) {
        self.retire(now);
        let merges = self.merges(address);
        self.free = self.free.max(self.core_time(now)) + cost;
        match self.stores.back_mut().filter(|_| merges) {
            Some(last) => last.1 = self.free,
            None => self.stores.push_back((address / ENTRY_BYTES, self.free)),
        }
    }

    /// Drops the stores that are on the memory by now.
    fn retire(&mut self, now: u64) {
        let at = self.core_time(now);
        while self.stores.front().is_some_and(|&(_, done)| done <= at) {
            self.stores.pop_front();
        }
    }

    fn merges(&self, address: u32) -> bool {
        let entry = address / ENTRY_BYTES;
        self.stores.back().is_some_and(|&(last, _)| last == entry)
    }
}

#[cfg(test)]
#[path = "costs_tests.rs"]
mod tests;
