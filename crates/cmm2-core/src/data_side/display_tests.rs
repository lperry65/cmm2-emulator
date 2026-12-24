//! The display and the core as two users of the SDRAM.
//!
//! The chip is set up as in `tests.rs`, with the cache off where nothing else is said, so that a
//! load waits for its own time on the memory. In core cycles, with the refresh's share: a burst
//! of 128 bytes takes 272.027 (64 beats and CAS 3 at 4 each, and 2 for the read pipe), a row
//! change 16.120, a word read 22.165, a word stored 16.120, and one that goes on 8.060.

use super::attributes::{MPU_RASR, MPU_RNR};
use super::tests::{AXI, FLASH, SDRAM, rc6};
use super::*;
use crate::ltdc::{LayerReads, Reads, Running};

/// The second layer's page, and the core's own rows: the first bank's row 2,048 and the second
/// bank.
const PAGE_1: u32 = SDRAM + 614_400;
const ARRAY: u32 = SDRAM + 0x20_0000;
const BANK_1: u32 = SDRAM + 0x80_0000;
/// The cycles of a frame, and when the first burst of line 35 is asked for.
const FRAME: u64 = 8_400_000;
const FIRST: u64 = 564_160;

/// MODE 8,12's two layers, on a frame of 800 by 525 pixels at 24 MHz.
fn reads() -> Reads {
    let layer = |base| {
        Some(LayerReads {
            top: 35,
            bottom: 515,
            left: 144,
            bytes_per_pixel: 2,
            base,
            pitch: 1280,
            line_bytes: 1280,
        })
    };
    Reads {
        running: Some(Running {
            cycle: 0,
            pixel: 0,
            hz: 24_000_000,
        }),
        width: 800,
        height: 525,
        layers: [layer(SDRAM), layer(PAGE_1)],
    }
}

/// The data side with the display beside it, and the handle that the LTDC would keep.
fn shown() -> (DataSide, DisplayReads) {
    let data = rc6();
    data.set_ccr(0);
    let handle = data.display_reads();
    handle.tell(reads());
    (data, handle)
}

fn load(data: &DataSide, address: u32, now: u64) -> u32 {
    data.access(address, 4, false, now, 0)
}

fn store(data: &DataSide, address: u32, now: u64) -> u32 {
    data.access(address, 4, true, now, 0)
}

#[test]
fn a_load_before_the_first_burst_waits_for_its_own_time_alone() {
    let (data, _) = shown();
    // before the first burst: a row opened and a word read, 38.285
    assert_eq!(load(&data, ARRAY, 0), 38);
}

#[test]
fn the_core_and_the_display_take_turns_and_a_burst_closes_the_cores_row() {
    let (data, _) = shown();
    load(&data, ARRAY, 0);
    // Both layers ask at 564,160, and the core too. The display has not had the memory since the
    // core did, so layer 1 goes first: 272.027 and a row change. Then layer 2 and the core both
    // wait, and the core goes: its row was closed, 16.120 + 22.165. That ends at 564,486.432.
    assert_eq!(load(&data, ARRAY + 4, FIRST), 326);
    // Now layer 2 and the core both wait, and it is layer 2's turn: 288.147, to 564,774.579.
    // Then the core's row again, to 564,812.864, 38.285 after.
    assert_eq!(load(&data, ARRAY + 8, FIRST + 326), 326);
    // the next burst is not asked for until 565,440: the row is open, and the word's 22.165 and
    // the 0.864 the core is past its cycle make 23
    assert_eq!(load(&data, ARRAY + 12, FIRST + 652), 23);
}

#[test]
fn a_burst_leaves_the_other_banks_rows_open() {
    let (data, _) = shown();
    load(&data, BANK_1, 0);
    // after layer 1's burst (to 564,448.147), and 22.165 for a word of the row still open
    assert_eq!(load(&data, BANK_1 + 4, FIRST), 310);
}

#[test]
fn a_burst_holds_up_no_other_memory_while_nothing_waits_for_the_sdram() {
    let (data, _) = shown();
    data.set_ccr(tests::CCR_DC);
    // the flash's first part, 13.4, and then the AXI RAM, while layer 1's burst is on
    assert_eq!(load(&data, FLASH, FIRST + 40), 13);
    // the AXI RAM is not cached: it takes what it takes with no display beside it
    assert_eq!(
        load(&data, AXI, FIRST + 100),
        load(&rc6(), AXI, FIRST + 100)
    );
}

#[test]
fn a_store_after_a_burst_starts_a_new_one() {
    for (display, wait) in [(true, 290), (false, 30)] {
        let (data, handle) = shown();
        if !display {
            handle.tell(Reads::default());
        }
        // a store opens the row and is done at 564,032.240
        assert_eq!(store(&data, ARRAY, 564_000), 0);
        // The next one goes on from it. With the display, both layers' bursts have had the
        // memory since, to 564,736.294: it opens the row again and writes, 32.240. Without, it
        // takes its 8.060 from 564,500.
        assert_eq!(store(&data, ARRAY + 4, 564_500), 0);
        assert_eq!(load(&data, ARRAY + 8, 564_500), wait);
    }
}

#[test]
fn a_store_that_waits_for_room_pays_the_row_after_the_bursts_of_its_wait() {
    let (data, _) = shown();
    // four stores, 8 bytes apart, done at 564,152.240, 168.360, 184.480 and 200.600
    for n in 0..4 {
        assert_eq!(store(&data, ARRAY + 8 * n, 564_120), 0, "{n}");
    }
    // The fifth waits for the first, to 564,152.240. Its turn comes when the memory is free, at
    // 564,200.600, when layer 1 has asked: layer 1 goes, to 564,488.747, and the store then
    // opens its row again and writes, to 564,520.987; layer 2 waits.
    assert_eq!(store(&data, ARRAY + 32, 564_120), 32);
    // the load then waits for layer 2, 288.147, and its own row, 38.285: 564,847.419
    assert_eq!(load(&data, ARRAY + 40, 564_152), 695);
}

#[test]
fn a_long_time_without_an_access_leaves_the_display_where_it_is() {
    let (data, _) = shown();
    load(&data, ARRAY, 0);
    // a hundred frames on, the same as at the first burst
    assert_eq!(load(&data, ARRAY + 4, 100 * FRAME + FIRST), 326);
}

/// A day and a little: 4,937,143 frames. Taken burst by burst, some tens of billions of them, it
/// would be hours.
const DAY: u64 = 4_937_143 * FRAME;

#[test]
fn a_day_without_an_access_is_passed_over() {
    let (data, _) = shown();
    load(&data, ARRAY, 0);
    assert_eq!(load(&data, ARRAY + 4, DAY + FIRST), 326);
}

#[test]
fn a_change_after_a_day_without_an_access_passes_the_day_over() {
    let (data, handle) = shown();
    let clock = Clock::new();
    data.set_clock(clock.clone());
    // the display stops just after the first burst of a frame's line 35 has been asked for
    clock.set(DAY + FIRST + 5);
    handle.tell(Reads::default());
    // layer 1's burst is on until 288.147 after it was asked for: 283.147 and 38.285
    assert_eq!(load(&data, ARRAY, DAY + FIRST + 5), 321);
}

#[test]
fn a_cache_line_cleaned_takes_its_turn() {
    let (data, _) = shown();
    data.set_ccr(tests::CCR_DC);
    // a line of the array held and dirtied
    load(&data, ARRAY, 0);
    store(&data, ARRAY, 100);
    data.set_clock(clock_at(FIRST));
    data.system_write(DCCMVAC, ARRAY);
    // the write-back comes after layer 1's burst, and its row change after it
    data.set_ccr(0);
    let done = load(&data, ARRAY + 64, FIRST);
    // layer 1 to 564,448.147, the line (32 bytes, 16 beats and tWR: 72.5 and a row) to
    // 564,536.787, layer 2 to 564,824.934, the load and its row to 564,863.219
    assert_eq!(done, 703);
}

fn clock_at(cycle: u64) -> Clock {
    let clock = Clock::new();
    clock.set(cycle);
    clock
}

#[test]
fn a_reset_leaves_no_burst_behind() {
    let (data, _) = shown();
    load(&data, ARRAY, FIRST);
    // at once, while the memory is still busy with that
    data.reset();
    tests::set_up(&data);
    data.set_ccr(0);
    assert_eq!(load(&data, ARRAY, FIRST + 10), 38);
    // and no burst comes later
    assert_eq!(load(&data, ARRAY + 4, FIRST + 1300), 22);
}

#[test]
fn a_reset_forgets_that_the_display_went_last() {
    let (data, reads_of) = shown();
    // the display has had the memory, and the core not since
    data.catch_up(FIRST + 100);
    data.reset();
    tests::set_up(&data);
    data.set_ccr(0);
    reads_of.tell(reads());
    // asked for at the moment of the first burst, the load waits as at the start: for one burst
    // and its row, 288.147, and then for its own row and word, 38.285
    assert_eq!(load(&data, ARRAY, FIRST), 326);
}

#[test]
fn a_reset_takes_the_same_reads_again() {
    // the data side and the LTDC, which stops its frame, are reset in either order
    for ltdc_first in [false, true] {
        let (data, handle) = shown();
        if ltdc_first {
            handle.tell(Reads::default());
            data.reset();
        } else {
            data.reset();
            handle.tell(Reads::default());
        }
        tests::set_up(&data);
        data.set_ccr(0);
        handle.tell(reads());
        assert_eq!(load(&data, ARRAY, FIRST), 326, "{ltdc_first}");
        // and where it is not told of a stop at all
        data.reset();
        tests::set_up(&data);
        data.set_ccr(0);
        handle.tell(reads());
        assert_eq!(load(&data, ARRAY, FIRST), 326, "{ltdc_first}");
    }
}

#[test]
fn to_be_told_the_same_again_drops_no_burst_that_waits() {
    let data = rc6();
    data.set_ccr(0);
    let clock = Clock::new();
    data.set_clock(clock.clone());
    let handle = data.display_reads();
    handle.tell(reads());
    // the core has the memory when layer 1 asks, and layer 1 waits for it
    let first = load(&data, ARRAY, FIRST - 10);
    assert_eq!(first, 38);
    clock.set(FIRST + 5);
    handle.tell(reads());
    // from 564,188.285 layer 1, to 564,476.432, and then the core's row again, 38.285, while
    // layer 2 waits: to 564,514.717
    assert_eq!(load(&data, ARRAY + 4, FIRST + 28), 326);
}

#[test]
fn a_million_changes_with_no_access_leave_what_the_last_alone_does() {
    // on and off, a thousand cycles apart, the last time on
    let waits = |changes: u64| {
        let data = rc6();
        data.set_ccr(0);
        let clock = Clock::new();
        data.set_clock(clock.clone());
        let handle = data.display_reads();
        for n in 1_000_000 - changes..1_000_000 {
            clock.set(1000 * n);
            handle.tell(if n % 2 == 1 {
                reads()
            } else {
                Reads::default()
            });
        }
        // long after, when the memory is quiet, and at once after that
        let at = 1000 * 1_000_000 + FRAME + FIRST;
        let first = load(&data, ARRAY, at);
        [first, load(&data, ARRAY + 4, at + u64::from(first))]
    };
    assert_eq!(waits(1_000_000), waits(1));
}

#[test]
fn a_frame_that_starts_again_has_its_bursts_from_the_start() {
    let data = rc6();
    data.set_ccr(0);
    let clock = Clock::new();
    data.set_clock(clock.clone());
    let handle = data.display_reads();
    handle.tell(reads());
    load(&data, ARRAY, 3 * FRAME + FIRST);
    // the controller is disabled, and enabled again: its counters start from 0
    clock.set(4 * FRAME);
    handle.tell(Reads::default());
    clock.set(5 * FRAME);
    handle.tell(Reads {
        running: Some(Running {
            cycle: 5 * FRAME,
            pixel: 0,
            hz: 24_000_000,
        }),
        ..reads()
    });
    assert_eq!(load(&data, ARRAY + 4, 5 * FRAME + FIRST), 326);
}

#[test]
fn a_burst_breaks_a_run_of_loads() {
    let (data, _) = shown();
    // the first word of an instruction, done at 564,178.285, and the next, asked for then
    assert_eq!(data.access(ARRAY, 4, false, FIRST - 20, 0), 38);
    // Layer 1 has asked: to 564,466.432. The second word cannot go on: it opens its row again,
    // and pays for a word read alone, 38.285, to 564,504.717. Gone on with, it would take 24.180
    assert_eq!(data.access(ARRAY + 4, 4, false, FIRST + 18, 1), 326);
}

#[test]
fn a_change_told_behind_the_bus_asks_no_burst_twice() {
    let data = rc6();
    data.set_ccr(0);
    let clock = Clock::new();
    data.set_clock(clock.clone());
    let handle = data.display_reads();
    let one_layer = Reads {
        layers: [reads().layers[0], None],
        ..reads()
    };
    handle.tell(one_layer);
    // the core has the memory past the first burst's moment, and a store waits behind it: the
    // burst goes before the store, which is done at 564,508.672
    load(&data, ARRAY, FIRST - 10);
    store(&data, ARRAY + 4, FIRST - 5);
    // a change that alters no burst, told while the core's clock is still before that moment
    clock.set(FIRST - 4);
    handle.tell(Reads {
        height: 526,
        ..one_layer
    });
    // the store's row is open, and the word takes its 22.165: to 564,530.837
    assert_eq!(load(&data, ARRAY + 8, FIRST - 3), 373);
}

/// Numbers that are the same every run (xorshift).
fn next(x: &mut u64) -> u64 {
    *x ^= *x << 13;
    *x ^= *x >> 7;
    *x ^= *x << 17;
    *x
}

/// The same calls give the same waits whatever is asked in between that does not reach the
/// SDRAM, and however often the display's bursts are caught up on.
#[test]
fn catching_up_with_the_display_shows_nowhere() {
    let run = |between: bool| {
        let (data, _) = shown();
        data.set_ccr(tests::CCR_DC);
        let (mut calls, mut others) = (0x1234_5678_9ABC_DEF0, 0x0FED_CBA9_8765_4321);
        let (mut now, mut waits) = (500_000, Vec::new());
        for _ in 0..3000 {
            // mostly close together, now and then a long time apart
            let step = next(&mut calls);
            now += match step % 64 {
                0 => step / 64 % 20_000_000,
                1..8 => step / 64 % 20_000,
                _ => step / 64 % 400,
            };
            let choice = next(&mut calls);
            let base = [SDRAM, ARRAY, PAGE_1, BANK_1][(choice % 4) as usize];
            let address = base + (choice / 4 % 4096) as u32 * 4;
            let write = choice >> 32 & 1 != 0;
            if between {
                for _ in 0..next(&mut others) % 4 {
                    let at = now - next(&mut others) % 200;
                    assert_eq!(load(&data, 0x2000_0000, at), 0);
                    data.system_read(CCSIDR);
                    data.catch_up(at);
                }
            }
            let wait = data.access(address, 4, write, now, 0);
            waits.push(wait);
            now += u64::from(wait);
        }
        waits
    };
    assert_eq!(run(false), run(true));
}

#[test]
fn a_line_fetch_takes_its_turn() {
    let (data, _) = shown();
    data.set_ccr(tests::CCR_DC);
    // after layer 1's burst, to 564,448.147, the line's first part: 68.045 with its row
    assert_eq!(load(&data, ARRAY, FIRST), 356);
}

#[test]
fn a_line_fetched_for_a_store_takes_its_turn() {
    let (data, _) = shown();
    // write-allocate, which the firmware does not give the SDRAM
    data.system_write(MPU_RNR, 0);
    data.system_write(MPU_RASR, 0x130B_002D);
    data.set_ccr(tests::CCR_DC);
    assert_eq!(store(&data, ARRAY, FIRST), 0);
    // layer 1's burst, the line of the store to 564,542.852, layer 2's burst to 564,830.999,
    // and the next line's first part with its row
    assert_eq!(load(&data, ARRAY + 64, FIRST + 1), 738);
}

#[test]
fn a_dirty_line_that_is_pushed_out_takes_its_turn() {
    let (data, _) = shown();
    data.set_ccr(tests::CCR_DC);
    // four lines of one set, the first dirtied, long before the first burst
    for way in 0..4 {
        load(&data, ARRAY + 0x1000 * way, 1000 * u64::from(way));
    }
    store(&data, ARRAY, 10_000);
    // a fifth pushes the first out: layer 1's burst, its fetch to 564,542.852, layer 2's burst
    // to 564,830.999, then the write-back, 72.540 and a row, to 564,919.659
    assert_eq!(load(&data, ARRAY + 0x4000, FIRST), 356);
    // the sixth waits for all that, and its own first part with its row
    assert_eq!(load(&data, ARRAY + 0x5000, FIRST + 356), 471);
}

#[test]
fn a_burst_breaks_no_run_of_stores_to_another_memory() {
    let run = |handle_reads: Reads| {
        let (data, handle) = shown();
        handle.tell(handle_reads);
        store(&data, AXI, 564_000);
        load(&data, ARRAY, FIRST);
        store(&data, AXI + 4, FIRST + 400);
        load(&data, AXI + 64, FIRST + 400)
    };
    assert_eq!(run(reads()), run(Reads::default()));
}

#[test]
fn the_bursts_before_a_change_read_what_was_read_until_then() {
    let data = rc6();
    data.set_ccr(0);
    let clock = Clock::new();
    data.set_clock(clock.clone());
    let handle = data.display_reads();
    // one layer, in the second bank
    let in_bank_1 = Reads {
        layers: [
            reads().layers[0].map(|l| LayerReads { base: BANK_1, ..l }),
            None,
        ],
        ..reads()
    };
    handle.tell(in_bank_1);
    load(&data, BANK_1 + 0x4000, 0);
    // and, after its first burst, in the first
    clock.set(FIRST + 1000);
    handle.tell(Reads {
        layers: [reads().layers[0], None],
        ..in_bank_1
    });
    // the burst at 564,160 read the second bank's first row, and so closed the core's
    assert_eq!(load(&data, BANK_1 + 0x4004, FIRST + 1100), 38);
}

/// A layer of one line of 128 bytes from byte 1,984, the second half of a line of 1,600 bytes: the
/// row from byte 1,024 ends in the middle of its burst, at byte 2,048.
fn crossing() -> Reads {
    Reads {
        layers: [
            reads().layers[0].map(|l| LayerReads {
                bottom: 36,
                base: SDRAM + 1984,
                pitch: 1600,
                line_bytes: 128,
                ..l
            }),
            None,
        ],
        ..reads()
    }
}

#[test]
fn a_burst_that_crosses_a_row_changes_the_row_twice() {
    // asked for with a load of the second bank, which waits for it: 272.027, two row changes,
    // and 38.285 of its own
    let (data, handle) = shown();
    handle.tell(crossing());
    assert_eq!(load(&data, BANK_1, FIRST), 342);
}

#[test]
fn a_burst_that_crosses_a_row_leaves_the_second_open() {
    // a word of it is a hit, and one of the first, in the same bank, a row change more
    for (address, wait) in [(SDRAM + 2048, 22), (SDRAM + 1984, 38)] {
        let (data, handle) = shown();
        handle.tell(crossing());
        data.catch_up(FIRST + 1);
        assert_eq!(load(&data, address, FIRST + 1000), wait, "{address:#010x}");
    }
}

#[test]
fn a_load_that_crosses_a_row_opens_both() {
    let data = rc6();
    data.set_ccr(0);
    // two row changes and a word: 2 x 16.120 and 22.165
    assert_eq!(load(&data, SDRAM + 2046, 0), 54);
    assert_eq!(load(&data, SDRAM + 2048, 1000), 22);
    // across the same two again: the first closes the second, which is then opened again
    assert_eq!(load(&data, SDRAM + 2046, 2000), 54);
}

#[test]
fn a_load_that_ends_at_a_rows_end_opens_no_other() {
    let data = rc6();
    data.set_ccr(0);
    // one row change and a word, and then a word of the row still open
    assert_eq!(load(&data, SDRAM + 2044, 0), 38);
    assert_eq!(load(&data, SDRAM + 1024, 1000), 22);
}

#[test]
fn a_line_is_fetched_from_one_row_whichever_word_is_asked_for_first() {
    let fetched = |address| {
        let data = rc6();
        let wait = load(&data, address, 0);
        // the next row of the bank is not opened by it
        data.set_ccr(0);
        [wait, load(&data, ARRAY + 1024, 1000)]
    };
    // the last word of a row, and the first of the same line
    assert_eq!(fetched(ARRAY + 1020), fetched(ARRAY + 992));
}
