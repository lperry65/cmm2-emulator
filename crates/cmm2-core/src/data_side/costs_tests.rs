use super::*;

/// What 7.00.00RC6 writes to the SDRAM controller, and the kernel clock it gives it (PLL2 R).
const RC6: SdramRegisters = SdramRegisters {
    sdcr1: 0x0000_3AD0,
    sdcr2: 0x0000_01D9,
    sdtr1: 0x0F1F_6FFF,
    sdtr2: 0x0101_0361,
    sdrtr: 0x0000_0754,
};
const KERNEL_HZ: u64 = 240_000_000;

fn sdram() -> Sdram {
    Sdram::new(&RC6, KERNEL_HZ).expect("RC6 sets the controller up")
}

/// Core cycles, thousandths cut off.
fn cycles(milli: u64) -> u64 {
    milli / MILLI
}

/// The refresh share of COUNT 938 and tRC 7, on a time.
fn refreshed(cycles: u64) -> u64 {
    cycles * MILLI * 939 / (939 - 7)
}

#[test]
fn the_controllers_timing_comes_from_its_registers_and_clock() {
    let t = sdram();
    // 16 beats of 4 core cycles, CAS 3 of them, and one kernel clock of RPIPE (2)
    assert_eq!(t.read(32), refreshed(16 * 4 + 3 * 4 + 2));
    // a halfword is one beat
    assert_eq!(t.read(2), refreshed(4 + 12 + 2));
    assert_eq!(t.read(1), refreshed(4 + 12 + 2));
    // tRP 2 and tRCD 2 SDCLK
    assert_eq!(t.row_change(), refreshed(16));
    // tWR 2 SDCLK; a store that goes on from the last costs its bytes, two cycles each
    assert_eq!(t.write(4, false), refreshed(2 * 4 + 8));
    assert_eq!(t.write(32, false), refreshed(16 * 4 + 8));
    assert_eq!(t.write(1, true), refreshed(2));
    assert_eq!(t.write(32, true), refreshed(64));
    // the beats of a burst that goes on
    assert_eq!(t.read_on(4), refreshed(8));
}

#[test]
fn a_slower_kernel_clock_is_a_slower_memory() {
    let slow = Sdram::new(&RC6, KERNEL_HZ / 2).unwrap();
    assert_eq!(cycles(slow.read(32)), cycles(refreshed(32 * 4 + 6 * 4 + 4)));
}

#[test]
fn there_is_no_memory_without_a_clock() {
    assert!(Sdram::new(&RC6, 0).is_none());
    let off = SdramRegisters {
        sdcr1: 0x2D0,
        ..RC6
    };
    assert!(Sdram::new(&off, KERNEL_HZ).is_none(), "SDCLK off");
}

#[test]
fn a_row_is_a_kilobyte_in_one_of_four_banks() {
    let t = sdram();
    assert_eq!(t.bank_and_row(0xD000_0000), (0, 0));
    assert_eq!(t.bank_and_row(0xD000_03FF), (0, 0));
    assert_eq!(t.bank_and_row(0xD000_0400), (0, 1));
    assert_eq!(t.bank_and_row(0xD07F_FFFF), (0, 8191));
    assert_eq!(t.bank_and_row(0xD080_0000), (1, 0));
    assert_eq!(t.bank_and_row(0xD180_0000), (3, 0));
}

/// A line with its first part after `first` cycles and the others `part` apart, from a memory
/// that is busy with it for `service`.
fn fetch(first: u64, part: u64, service: u64) -> Fetch {
    Fetch {
        first: first * MILLI,
        part: part * MILLI,
        service: service * MILLI,
    }
}

#[test]
fn a_load_waits_for_the_bus_and_then_for_its_time() {
    let mut bus = Bus::new();
    assert_eq!(bus.load(100, 20 * MILLI), 20);
    assert_eq!(bus.load(200, 20 * MILLI), 20);
    // a store posted at 300 takes the bus to 350, and the load behind it waits for that
    assert_eq!(bus.post(300, 50 * MILLI, 0x100), 0);
    assert_eq!(bus.load(310, 20 * MILLI), 40 + 20);
}

#[test]
fn a_line_comes_in_four_parts_with_the_one_asked_for_first() {
    let mut bus = Bus::new();
    // the load of part 3 waits for the first part only
    assert_eq!(bus.fetch(0, fetch(20, 10, 50), 0x1018), 20);
    // part 0 follows part 3, then 1 and 2
    assert_eq!(bus.arrived(20, 0x1000, 4), 10);
    assert_eq!(bus.arrived(30, 0x1008, 4), 10);
    assert_eq!(bus.arrived(30, 0x1010, 4), 20);
    assert_eq!(bus.arrived(50, 0x1018, 4), 0);
    // and another line is not held up by it
    assert_eq!(bus.arrived(20, 0x2000, 4), 0);
}

#[test]
fn an_access_over_two_parts_waits_for_the_later_of_them() {
    let mut bus = Bus::new();
    bus.fetch(0, fetch(20, 10, 50), 0x1000);
    assert_eq!(bus.arrived(20, 0x1006, 4), 10);
}

#[test]
fn the_next_line_starts_when_the_memory_is_done_with_the_one_before() {
    // busy for 40 from the start of the last: asked at 20, the next starts at 40
    let mut bus = Bus::new();
    let slow = fetch(20, 10, 40);
    assert_eq!(bus.fetch(0, slow, 0x1000), 20);
    assert_eq!(bus.fetch(20, slow, 0x1020), 20 + 20);
    // asked after the memory is done: the first part's time only
    assert_eq!(bus.fetch(85, slow, 0x1040), 20);
    // and a load that is not cached waits for the memory to be done, too
    assert_eq!(bus.load(105, 5 * MILLI), 20 + 5);
    // a memory that is done early does not make the next wait
    let mut bus = Bus::new();
    let quick = fetch(20, 10, 5);
    assert_eq!(bus.fetch(0, quick, 0x1000), 20);
    assert_eq!(bus.fetch(20, quick, 0x1020), 20);
}

#[test]
fn fractions_of_a_cycle_are_not_lost() {
    let mut bus = Bus::new();
    let mut now = 0;
    for _ in 0..10 {
        now += 100 + u64::from(bus.load(now, 13_300));
    }
    assert_eq!(now, 10 * 100 + 133);
}

#[test]
fn stores_wait_only_once_the_buffer_is_full() {
    let mut bus = Bus::new();
    // four, of one eight-byte entry each, none merging
    for n in 0..4 {
        assert_eq!(bus.post(0, 100 * MILLI, 0x100 * n), 0, "{n}");
    }
    // the fifth waits for the first to be done, at 100
    assert_eq!(bus.post(0, 100 * MILLI, 0x1000), 100);
    // and then stores go at the bus's rate
    assert_eq!(bus.post(100, 100 * MILLI, 0x1100), 100);
}

#[test]
fn a_store_into_the_entry_still_waiting_takes_no_new_one() {
    let mut bus = Bus::new();
    for n in 0..8 * STORE_ENTRIES as u32 {
        assert_eq!(bus.post(0, 2 * MILLI, n), 0, "byte {n}");
    }
    assert_eq!(bus.post(0, 2 * MILLI, 0x1000), 2 * 8);
}

/// How many turns a long stream runs, so that a thousandth lost a turn would show as 100 cycles.
const TURNS: u64 = 100_000;

/// Runs `TURNS` turns of accesses from cycle 0, each turn after `gap` of it cycles of other work,
/// and gives the cycle the core is at when the last is done. `turn` gives what its accesses wait.
fn stream(gap: impl Fn(u64) -> u64, mut turn: impl FnMut(&mut Bus, u64, u64) -> u64) -> u64 {
    let mut bus = Bus::new();
    let mut now = 0;
    for n in 0..TURNS {
        now += gap(n);
        now = turn(&mut bus, n, now);
    }
    now
}

/// Flash's and SRAM's figures: the first part, from a part to the next, the service.
const FLASH: (u64, u64, u64) = (13_400, 2_000, 14_500);
const SRAM: (u64, u64, u64) = (15_500, 4_000, 22_000);

fn of((first, part, service): (u64, u64, u64)) -> Fetch {
    Fetch {
        first,
        part,
        service,
    }
}

fn line_at(n: u64) -> u32 {
    (n % 1024) as u32 * LINE
}

// Each turn asks for its line as soon as the word of the one before is in, so the lines start a
// service apart: the last word is in at (TURNS - 1) services and a first part.
#[test]
fn a_long_run_of_misses_takes_the_memorys_time() {
    for memory in [FLASH, SRAM] {
        let now = stream(
            |_| 0,
            |bus, n, now| now + u64::from(bus.fetch(now, of(memory), line_at(n))),
        );
        let (first, _, service) = memory;
        assert_eq!(now, ((TURNS - 1) * service + first) / MILLI, "{memory:?}");
    }
}

// A turn waits for the first part and the three after it, which is longer than the service, so
// the next line starts when the last part is in: a turn is a first part and three parts.
#[test]
fn a_long_run_of_lines_read_through_takes_their_parts() {
    for memory in [FLASH, SRAM] {
        let now = stream(
            |_| 0,
            |bus, n, mut now| {
                let line = line_at(n);
                now += u64::from(bus.fetch(now, of(memory), line));
                for part in 1..4 {
                    now += u64::from(bus.arrived(now, line + 8 * part, 8));
                }
                now
            },
        );
        let (first, part, _) = memory;
        assert_eq!(now, TURNS * (first + 3 * part) / MILLI, "{memory:?}");
    }
}

// The same misses with 0 to 40 cycles of other work before each, in turn. The exact time is kept
// beside it in thousandths: a line starts when it is asked for or when the memory is free.
#[test]
fn a_long_run_of_misses_with_work_between_keeps_exact_time() {
    let gap = |n: u64| n % 41;
    for memory in [FLASH, SRAM] {
        let (first, _, service) = memory;
        let (mut core, mut free) = (0, 0);
        for n in 0..TURNS {
            let start = free.max(core + gap(n) * MILLI);
            core = start + first;
            free = start + service;
        }
        let now = stream(gap, |bus, n, now| {
            now + u64::from(bus.fetch(now, of(memory), line_at(n)))
        });
        assert_eq!(now, core / MILLI, "{memory:?}");
    }
}

#[test]
fn a_long_run_of_loads_takes_their_costs() {
    for cost in [5_000, 6_300, 8_300, 13_300] {
        let now = stream(|_| 3, |bus, _, now| now + u64::from(bus.load(now, cost)));
        assert_eq!(now, TURNS * (3 * MILLI + cost) / MILLI, "{cost}");
    }
}

// Each store into an entry of its own. Four are taken at once, and from then each waits for the
// one four before it to be done, so the last is taken when TURNS - 4 are done.
#[test]
fn a_long_run_of_stores_goes_at_the_buss_rate() {
    let now = stream(
        |_| 0,
        |bus, n, now| now + u64::from(bus.post(now, 14_300, 8 * (n % 1024) as u32)),
    );
    assert_eq!(now, (TURNS - 4) * 14_300 / MILLI);
}

// A store, a line and a load in turn. The line starts when the store's 10.2 are done, the load
// when the line's 14.5 are, and takes 5: 29.7 a turn.
#[test]
fn a_long_run_of_stores_and_loads_mixed_keeps_exact_time() {
    let now = stream(
        |_| 0,
        |bus, n, mut now| {
            now += u64::from(bus.post(now, 10_200, 8 * (n % 1024) as u32));
            now += u64::from(bus.fetch(now, of(FLASH), line_at(n)));
            now + u64::from(bus.load(now, 5_000))
        },
    );
    assert_eq!(now, TURNS * 29_700 / MILLI);
}

#[test]
fn a_write_recovery_longer_than_trcd_takes_its_place() {
    // TWR 5 SDCLK in place of 2: tRP 2 and then 5
    let slow_recovery = SdramRegisters {
        sdtr2: 0x0104_0361,
        ..RC6
    };
    let t = Sdram::new(&slow_recovery, KERNEL_HZ).unwrap();
    assert_eq!(t.row_change(), refreshed((2 + 5) * 4));
}

#[test]
fn a_line_that_a_store_fetches_comes_after_what_the_bus_had() {
    let mut bus = Bus::new();
    bus.post(0, 50 * MILLI, 0x100);
    bus.post_fetch(0, fetch(20, 10, 40), 0x1000);
    // started at 50, so the first part is in at 70
    assert_eq!(bus.arrived(30, 0x1000, 4), 40);
}

#[test]
fn a_line_fetched_again_is_waited_for_as_of_the_last_fetch() {
    let mut bus = Bus::new();
    bus.post_fetch(0, fetch(20, 10, 40), 0x1000);
    bus.post_fetch(0, fetch(20, 10, 40), 0x1000);
    // the second starts at 40, and its first part is in at 60
    assert_eq!(bus.arrived(0, 0x1000, 4), 60);
}

#[test]
fn a_wait_for_a_time_the_core_is_past_keeps_its_fraction() {
    let mut bus = Bus::new();
    let slow = Fetch {
        first: 10_400,
        part: 10 * MILLI,
        service: 5 * MILLI,
    };
    bus.post_fetch(0, slow, 0x1000);
    // the core is at 10.9, and the line's first part came at 10.4
    bus.set_carry(900);
    assert_eq!(bus.arrived(10, 0x1000, 4), 0);
    // so this load starts at 10.9 and ends at 11.1
    assert_eq!(bus.load(10, 200), 1);
    assert_eq!(bus.carry(), 100);
}
