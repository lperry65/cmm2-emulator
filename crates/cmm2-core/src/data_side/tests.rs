use super::attributes::{MPU_CTRL, MPU_RASR, MPU_RBAR, MPU_RNR, MPU_TYPE};
use super::*;

pub(super) const SDRAM: u32 = 0xD000_0000;
pub(super) const AXI: u32 = 0x2400_0000;
const SRAM: u32 = 0x3000_0000;
pub(super) const FLASH: u32 = 0x0800_0000;
pub(super) const CCR_DC: u32 = 1 << 16;

/// A data side set up as 7.00.00RC6 sets the chip up: the SDRAM controller and its clock, the
/// SDRAM write-back without write-allocate, the AXI RAM shared, and the data cache on.
pub(super) fn rc6() -> DataSide {
    let data = DataSide::new(Clock::new());
    let fmc = FmcClock::default();
    fmc.set(240_000_000);
    data.set_fmc_clock(fmc);
    set_up(&data);
    data
}

/// The writes of the registers and CCR that set the chip up so.
pub(super) fn set_up(data: &DataSide) {
    for (offset, value) in [
        (0x00, 0x3AD0),
        (0x04, 0x1D9),
        (0x08, 0x0F1F_6FFF),
        (0x0C, 0x0101_0361),
        (0x14, 0x754),
    ] {
        data.sdram_register(FMC_SDRAM_BASE + offset, value);
    }
    for (number, base, attributes) in [(0, SDRAM, 0x1303_002D), (1, AXI, 0x1307_0025)] {
        data.system_write(MPU_RNR, number);
        data.system_write(MPU_RBAR, base);
        data.system_write(MPU_RASR, attributes);
    }
    data.system_write(MPU_CTRL, 5);
    data.set_ccr(CCR_DC);
}

/// A load or store of a word by an instruction that makes no other.
fn load(data: &DataSide, address: u32, now: u64) -> u32 {
    data.access(address, 4, false, now, 0)
}

fn store(data: &DataSide, address: u32, now: u64) -> u32 {
    data.access(address, 4, true, now, 0)
}

#[test]
fn the_cores_own_memories_and_the_peripherals_cost_nothing() {
    let data = rc6();
    for address in [
        0x0000_0100,
        0x2000_0000,
        0x2001_FFFC,
        0x4000_0000,
        0xE000_ED94,
    ] {
        assert_eq!(load(&data, address, 0), 0, "{address:#010x}");
        assert_eq!(store(&data, address, 0), 0, "{address:#010x}");
    }
}

#[test]
fn a_load_that_misses_waits_for_its_part_and_the_rest_of_the_line_follows() {
    let data = rc6();
    // the memory is busy for a row opened and 32 bytes, 94.7 with the refresh's share; the
    // first part is that less three parts of 16.1, plus the 21.7 of the way there and back
    assert_eq!(load(&data, SDRAM, 0), 68);
    assert_eq!(load(&data, SDRAM + 8, 68), 16);
    assert_eq!(load(&data, SDRAM + 4, 84), 0);
    assert_eq!(load(&data, SDRAM + 28, 1000), 0);
    // the next line is in the same row: 78.6, its first part at 51.9
    assert_eq!(load(&data, SDRAM + 32, 2000), 52);
}

#[test]
fn the_part_asked_for_comes_first_and_the_others_wrap() {
    let data = rc6();
    assert_eq!(load(&data, SDRAM + 24, 0), 68);
    assert_eq!(load(&data, SDRAM, 68), 16);
    assert_eq!(load(&data, SDRAM + 16, 84), 32);
}

#[test]
fn a_line_asked_for_while_the_memory_is_busy_starts_when_it_is_done() {
    let data = rc6();
    assert_eq!(load(&data, SDRAM, 0), 68);
    // done with the first at 94.7, and the first part of the next 51.9 after
    assert_eq!(load(&data, SDRAM + 32, 68), 78);
    let data = rc6();
    assert_eq!(load(&data, FLASH, 0), 13);
    // The word is in at 13.4: 13 cycles counted, and 0.4 past them. Flash is busy until 14.5,
    // and the next line's first part is in 13.4 after that, at 27.9: 14 more cycles
    assert_eq!(load(&data, FLASH + 32, 13), 14);
}

#[test]
fn the_other_memories_give_their_first_part_in_their_board_time() {
    // SRAM 15.5 and then 4 a part; flash 13.4 and then 2. The waits of the part after the
    // first are what is left of them with the fraction of a cycle carried. SRAM's line asked for
    // at 20000 has its first part at 20015.5 and the next at 20019.5: a core that counts 20016
    // is at 20016.5, and waits 3. Flash's parts are at 20013.4 and 20015.4: a core that counts
    // 20014 is at 20014.4, and waits 1
    for (address, first, next) in [(SRAM, 15_500, 3), (FLASH, 13_400, 1)] {
        let data = rc6();
        let total: u64 = (0..10)
            .map(|n| u64::from(load(&data, address + n * 32, 1000 * u64::from(n))))
            .sum();
        assert_eq!(total, first * 10 / 1000, "{address:#010x}");
        assert_eq!(load(&data, address + 0x1000, 20_000), first as u32 / 1000);
        let at = 20_000 + first.div_ceil(1000);
        assert_eq!(load(&data, address + 0x1008, at), next, "{address:#010x}");
    }
}

#[test]
fn sram_is_busy_with_a_line_for_longer_than_its_first_part_takes() {
    let data = rc6();
    assert_eq!(load(&data, SRAM, 0), 15);
    // the word is in at 15.5: 15 cycles counted. Done at 22.0, and the first part 15.5 after,
    // at 37.5: 22 more, to 37 counted
    assert_eq!(load(&data, SRAM + 32, 15), 22);
    // done at 44.0, so this one's first part is in at 59.5: 22 more, to 59 counted
    assert_eq!(load(&data, SRAM + 64, 37), 22);
}

#[test]
fn a_load_of_a_line_that_a_store_is_fetching_waits_for_its_part() {
    let data = rc6();
    // SRAM allocates on a write: 15.5 to the first part, which is the store's
    assert_eq!(store(&data, SRAM, 0), 0);
    assert_eq!(load(&data, SRAM + 8, 5), 14);
}

#[test]
fn with_the_data_cache_off_every_load_goes_to_memory() {
    let data = rc6();
    data.set_ccr(0);
    let first = load(&data, SDRAM, 0);
    let second = load(&data, SDRAM, 1000);
    assert!(first > 0 && second > 0, "{first} {second}");
}

#[test]
fn a_shared_load_costs_by_its_size() {
    for (bytes, cost) in [(1, 8_300), (2, 6_300), (4, 5_000)] {
        let data = rc6();
        let total: u64 = (0..10)
            .map(|n| u64::from(data.access(AXI + 16 * n, bytes, false, 1000 * u64::from(n), 0)))
            .sum();
        assert_eq!(total, cost * 10 / 1000, "{bytes} bytes");
    }
}

#[test]
fn the_words_of_one_instruction_share_what_eight_registers_cost() {
    let data = rc6();
    // two words cost two loads, as LDRD and a VLDR of a double do
    let mut now = 0;
    for n in 0..2 {
        now += u64::from(data.access(AXI + 4 * n, 4, false, now + u64::from(n), n));
    }
    assert_eq!(now, 10);
    // eight, 13.3
    let mut now = 2000;
    for n in 0..8 {
        now += u64::from(data.access(AXI + 0x100 + 4 * n, 4, false, now, n));
    }
    assert_eq!(now - 2000, 13);
}

#[test]
fn a_store_to_shared_memory_is_not_waited_for_but_a_load_after_it_is() {
    let data = rc6();
    assert_eq!(store(&data, AXI, 0), 0);
    // 10.2 for the word on its own, then 5 for the load
    assert_eq!(load(&data, AXI + 0x1000, 0), 15);
    // a second that goes on costs its bytes at 14.3 for 32
    assert_eq!(store(&data, AXI + 0x2000, 100), 0);
    assert_eq!(store(&data, AXI + 0x2004, 100), 0);
    assert_eq!(load(&data, AXI + 0x3000, 100), 17);
}

#[test]
fn a_store_that_misses_fetches_the_line_only_if_the_memory_allocates_on_a_write() {
    let data = rc6();
    // SDRAM: no write-allocate, so the line is still not there
    store(&data, SDRAM + 0x100, 0);
    assert!(load(&data, SDRAM + 0x100, 10_000) > 0);
    // SRAM: write-back and write-allocate
    store(&data, SRAM + 0x200, 20_000);
    assert_eq!(load(&data, SRAM + 0x200, 30_000), 0);
}

/// The waits of the loads of lines 4 and 5 of a set whose first four lines are loaded, each
/// written to first if `dirty`.
fn two_misses_in_a_full_set(dirty: bool) -> (u32, u32) {
    let data = rc6();
    let line = |n: u32| SDRAM + n * 4096;
    for n in 0..4 {
        load(&data, line(n), 1000 * u64::from(n));
        if dirty {
            store(&data, line(n), 1000 * u64::from(n) + 500);
        }
    }
    let first = load(&data, line(4), 10_000);
    (first, load(&data, line(5), 10_000 + u64::from(first)))
}

#[test]
fn a_dirty_line_that_is_replaced_is_written_back_after_the_line_is_fetched() {
    let (clean_first, clean_second) = two_misses_in_a_full_set(false);
    let (dirty_first, dirty_second) = two_misses_in_a_full_set(true);
    assert_eq!(dirty_first, clean_first, "the core does not wait for it");
    // the next fetch does: 64 cycles of beats, 8 of write recovery and a row
    assert!(
        dirty_second >= clean_second + 72,
        "{dirty_second} {clean_second}"
    );
}

#[test]
fn maintenance_cleans_and_invalidates_by_address_and_by_set_and_way() {
    let clock = Clock::new();
    let data = rc6();
    data.set_clock(clock.clone());
    load(&data, SDRAM, 0);
    store(&data, SDRAM, 500);
    clock.set(1000);
    data.system_write(DCCMVAC, SDRAM);
    // the write-back's 72 cycles, then the first part of a line in another row
    assert!(
        load(&data, SDRAM + 0x1000, 1000) >= 72 + 68,
        "waits for the write-back"
    );
    data.system_write(DCIMVAC, SDRAM);
    assert!(load(&data, SDRAM, 2000) > 0);
    // set 0 holds two lines: invalidate every way of it
    for way in 0..4 {
        data.system_write(DCISW, way << 30);
    }
    assert!(load(&data, SDRAM, 3000) > 0);
    assert!(load(&data, SDRAM + 0x1000, 4000) > 0);
}

#[test]
fn the_identification_registers_read_as_the_board_has_them() {
    let data = rc6();
    assert_eq!(data.system_read(CLIDR), Some(0x0900_0003));
    assert_eq!(data.system_read(CTR), Some(0x8303_C003));
    assert_eq!(data.system_read(CCSIDR), Some(0xF00F_E019));
    assert_eq!(data.system_read(MPU_TYPE), Some(0x1000));
    assert_eq!(data.system_read(0xE000_ED88), None);
}

#[test]
fn a_reset_empties_the_cache_and_the_table() {
    let data = rc6();
    load(&data, SDRAM, 0);
    data.reset();
    assert_eq!(data.system_read(MPU_CTRL), Some(0));
    data.set_ccr(CCR_DC);
    data.system_write(MPU_RNR, 0);
    data.system_write(MPU_RBAR, SDRAM);
    data.system_write(MPU_RASR, 0x1303_002D);
    data.system_write(MPU_CTRL, 5);
    for (offset, value) in [
        (0x00, 0x3AD0),
        (0x04, 0x1D9),
        (0x08, 0x0F1F_6FFF),
        (0x0C, 0x0101_0361),
    ] {
        data.sdram_register(FMC_SDRAM_BASE + offset, value);
    }
    assert!(load(&data, SDRAM, 1_000_000) > 0);
}

#[test]
fn an_access_that_crosses_a_line_takes_both() {
    let data = rc6();
    data.access(SDRAM + 30, 4, false, 0, 0);
    assert_eq!(load(&data, SDRAM, 1000), 0);
    assert_eq!(load(&data, SDRAM + 32, 1000), 0);
}

/// `rc6`, with the AXI RAM write-back and write-allocate in place of shared.
fn rc6_with_the_axi_ram_cached() -> DataSide {
    let data = rc6();
    data.system_write(MPU_RNR, 1);
    data.system_write(MPU_RASR, 0x130B_0025);
    data
}

#[test]
fn writing_a_line_back_takes_the_time_of_its_memory() {
    // cleaned at 1000, the write-back holds the memory for the fetch asked for right behind it:
    // AXI RAM 14.3, then the next line's first part, 7.3; SRAM 22.0, then 15.5
    for (address, waits) in [(AXI, (7, 21)), (SRAM, (15, 37))] {
        let next = |clean: bool| {
            let clock = Clock::new();
            let data = rc6_with_the_axi_ram_cached();
            data.set_clock(clock.clone());
            store(&data, address, 0);
            clock.set(1000);
            if clean {
                data.system_write(DCCMVAC, address);
            }
            load(&data, address + 0x100, 1000)
        };
        assert_eq!((next(false), next(true)), waits, "{address:#010x}");
    }
}

/// A line of the SDRAM in set 0, loaded and then written to, so that it is dirty, and `operation`
/// done to it at cycle 1000. Gives what the load of another line waits right after, and then what
/// the load of this one waits long after.
fn after_maintenance_of_a_dirty_line(operation: u32, value: u32) -> (u32, u32) {
    let clock = Clock::new();
    let data = rc6();
    data.set_clock(clock.clone());
    load(&data, SDRAM, 0);
    store(&data, SDRAM, 500);
    clock.set(1000);
    data.system_write(operation, value);
    let other = load(&data, SDRAM + 0x1020, 1000);
    (other, load(&data, SDRAM, 5000))
}

#[test]
fn each_operation_that_cleans_writes_the_line_back_and_each_that_invalidates_drops_it() {
    // with nothing written back, the load of the other line waits for a row opened: 68
    let written_back = |wait: u32| wait >= 68 + 72;
    for (operation, value, cleans, invalidates) in [
        (DCCMVAU, SDRAM, true, false),
        (DCCSW, 0, true, false),
        (DCCIMVAC, SDRAM, true, true),
        (DCCISW, 0, true, true),
    ] {
        let (other, again) = after_maintenance_of_a_dirty_line(operation, value);
        assert_eq!(written_back(other), cleans, "{operation:#010x}: {other}");
        assert_eq!(again > 0, invalidates, "{operation:#010x}: {again}");
    }
}

#[test]
fn only_the_next_word_of_the_same_instruction_goes_on_in_a_burst_of_loads() {
    let data = rc6();
    data.set_ccr(0);
    load(&data, SDRAM, 0);
    // the word after it, asked for by another instruction, is a read of its own: CAS, the pipe
    // and two beats
    assert_eq!(load(&data, SDRAM + 4, 1000), 22);
    // the next word of one instruction is two beats and no more
    assert_eq!(data.access(SDRAM + 8, 4, false, 2000, 1), 8);
}

#[test]
fn writing_an_sdram_register_changes_the_timing() {
    let data = rc6();
    assert!(load(&data, SDRAM, 0) > 0);
    // SDCLK off
    data.sdram_register(FMC_SDRAM_BASE, 0x2D0);
    assert_eq!(load(&data, SDRAM + 0x1000, 1000), 0);
}

#[test]
fn a_store_that_misses_waits_for_room_in_the_store_buffer() {
    // SRAM fetches the line behind each store; the SDRAM takes the word and no line
    for address in [SRAM, SDRAM] {
        let data = rc6();
        // each to a set of its own, so that no line is pushed out and written back
        let waits: Vec<u32> = (0..5)
            .map(|n| store(&data, address + n * 0x1020, 0))
            .collect();
        assert_eq!(waits[..4], [0; 4], "{address:#010x}");
        assert!(waits[4] > 0, "{address:#010x}");
    }
}

#[test]
fn a_reset_leaves_the_bus_idle() {
    let data = rc6();
    for n in 0..4 {
        store(&data, AXI + n * 0x1000, 0);
    }
    data.reset();
    // as the core tells it after a reset
    data.set_ccr(0);
    // with the data cache off and nothing before it, a shared word's 5
    assert_eq!(load(&data, AXI, 0), 5);
}

#[test]
fn a_store_right_after_a_line_written_back_goes_on_in_its_burst() {
    // cleaned at 1000, the line is written back; a store that misses follows it at once, and the
    // load behind them waits for both
    let behind = |stored: u32| {
        let clock = Clock::new();
        let data = rc6();
        data.set_clock(clock.clone());
        load(&data, SDRAM, 0);
        store(&data, SDRAM, 500);
        clock.set(1000);
        data.system_write(DCCMVAC, SDRAM);
        store(&data, stored, 1000);
        load(&data, SDRAM + 0x1000, 1000)
    };
    // the word after the line costs two beats, 8; one further on, two beats and the recovery, 16
    assert_eq!(behind(SDRAM + 64) - behind(SDRAM + 32), 8);
}

#[test]
fn a_reset_closes_the_sdrams_rows() {
    let data = rc6();
    load(&data, SDRAM, 0);
    data.reset();
    set_up(&data);
    // the row that was open is opened again: 68, and not the 52 of a line in an open row
    assert_eq!(load(&data, SDRAM + 32, 10_000), 68);
}

#[test]
fn a_reset_forgets_where_the_last_load_and_store_ended() {
    // a second word of an instruction, at the address after a load from before the reset, is a
    // read of its own and its row is opened: 38
    let data = rc6();
    data.set_ccr(0);
    load(&data, SDRAM, 0);
    data.reset();
    set_up(&data);
    data.set_ccr(0);
    assert_eq!(data.access(SDRAM + 4, 4, false, 10_000, 1), 38);
    // a store at the address after one from before the reset is a store on its own, 10.2, and
    // the load behind it waits for that and its own 5
    let data = rc6();
    store(&data, AXI, 0);
    data.reset();
    data.set_ccr(0);
    store(&data, AXI + 4, 10_000);
    assert_eq!(load(&data, AXI + 0x1000, 10_000), 15);
}

#[test]
fn a_new_kernel_clock_changes_the_sdrams_timing() {
    let data = rc6();
    let fmc = FmcClock::default();
    fmc.set(240_000_000);
    data.set_fmc_clock(fmc.clone());
    assert_eq!(load(&data, SDRAM, 0), 68);
    fmc.set(120_000_000);
    // the next line of the open row, at half the clock: twice the memory's 78.6 less three
    // parts of 32.2, and the way, 81.9
    assert_eq!(load(&data, SDRAM + 32, 1000), 82);
}

#[test]
fn each_bank_of_the_sdram_keeps_its_own_row_open() {
    let data = rc6();
    data.set_ccr(0);
    load(&data, SDRAM, 0);
    // another row, in the next bank
    load(&data, SDRAM + 0x80_0400, 1000);
    // still open: CAS, the pipe and two beats, and no row
    assert_eq!(load(&data, SDRAM + 4, 2000), 22);
}

#[test]
fn a_write_through_store_hit_goes_to_memory_and_leaves_the_line_clean() {
    let clock = Clock::new();
    let data = rc6();
    data.set_clock(clock.clone());
    data.system_write(MPU_RNR, 0);
    data.system_write(MPU_RASR, 0x1302_002D);
    load(&data, SDRAM, 0);
    store(&data, SDRAM, 1000);
    // behind the store's word, then a row and the first part of a line
    assert!(load(&data, SDRAM + 0x1020, 1000) > 68);
    clock.set(2000);
    data.system_write(DCCMVAC, SDRAM);
    // nothing to write back: a line in another row, 68
    assert_eq!(load(&data, SDRAM + 0x2040, 2000), 68);
}

#[test]
fn the_second_line_of_an_access_is_asked_for_after_the_first_has_come() {
    let data = rc6();
    // the first word at 68.1, the memory free at 94.7, and the next word 51.9 after that
    assert_eq!(data.access(SDRAM + 30, 4, false, 0, 0), 146);
}

#[test]
fn sram3_and_the_top_of_the_sdram_take_time() {
    let data = rc6();
    for address in [0x3004_0000, 0x3004_7FE0, 0xD100_0000, 0xD1FF_FFE0] {
        assert!(load(&data, address, 100_000) > 0, "{address:#010x}");
    }
}

#[test]
fn a_flash_load_past_the_cache_waits_for_the_bus() {
    let data = rc6();
    data.set_ccr(0);
    assert_eq!(load(&data, FLASH, 0), 0);
    store(&data, SDRAM, 100);
    // the store's row, two beats and recovery
    assert!(load(&data, FLASH, 100) > 16);
}

/// Six lines of one row, each read and then dirtied by a store, a long while apart, and then all
/// cleaned at cycle 100,000, when the core is 0.3 past it. Each takes 16 beats of 4 cycles and 8
/// of write recovery, with the refresh's share: 72.540.
fn six_lines_cleaned_at_once() -> DataSide {
    let clock = Clock::new();
    let data = rc6();
    data.set_clock(clock.clone());
    for n in 0..6 {
        let now = 2000 * u64::from(n);
        load(&data, SDRAM + 32 * n, now);
        store(&data, SDRAM + 32 * n, now + 1000);
    }
    clock.set(100_000);
    data.0.borrow_mut().bus.set_carry(300);
    for n in 0..6 {
        data.system_write(DCCMVAC, SDRAM + 32 * n);
    }
    data
}

#[test]
fn cleaning_lines_takes_the_core_no_time() {
    let data = six_lines_cleaned_at_once();
    assert_eq!(data.0.borrow().bus.carry(), 300);
}

#[test]
fn a_store_after_many_cleans_waits_until_there_is_room_for_it() {
    let data = six_lines_cleaned_at_once();
    // fewer than four are left once the third write-back is done, at 100,000.3 + 3 x 72.540
    assert_eq!(store(&data, SDRAM + 32 * 6, 100_000), 217);
}

#[test]
fn a_load_after_many_cleans_waits_for_the_bus() {
    let data = six_lines_cleaned_at_once();
    // the bus is done at 100,000.3 + 6 x 72.540 = 100,435.54, and then comes the first part of a
    // line in another row, 68
    assert_eq!(load(&data, SDRAM + 0x1020, 100_000), 503);
}
