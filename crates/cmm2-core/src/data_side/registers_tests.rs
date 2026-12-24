//! The registers as the firmware reaches them, through the board's memory map.

use super::*;
use crate::{Irqs, MemoryMap, ResetCause, cmm2_memory};

const SDRAM: u32 = 0xD000_0000;
const MPU_TYPE: u32 = 0xE000_ED90;
const MPU_CTRL: u32 = 0xE000_ED94;
const MPU_RNR: u32 = 0xE000_ED98;
const MPU_RBAR: u32 = 0xE000_ED9C;
const MPU_RASR: u32 = 0xE000_EDA0;

/// The SDRAM controller as 7.00.00RC6 sets it up, and its region of the protection table.
fn set_up(memory: &mut MemoryMap) {
    for (offset, value) in [
        (0x00, 0x3AD0),
        (0x04, 0x1D9),
        (0x08, 0x0F1F_6FFF),
        (0x0C, 0x0101_0361),
        (0x14, 0x754),
    ] {
        memory.write32(FMC_SDRAM_BASE + offset, value);
    }
    memory.write32(MPU_RNR, 0);
    memory.write32(MPU_RBAR, SDRAM);
    memory.write32(MPU_RASR, 0x1303_002D);
    memory.write32(MPU_CTRL, 5);
    memory.data_side().set_ccr(CCR_DC);
}

fn board() -> MemoryMap {
    cmm2_memory(&Irqs::new())
}

/// What a load of the SDRAM's first word waits, long after anything before it.
fn load(memory: &MemoryMap, now: u64) -> u32 {
    memory.data_side().access(SDRAM, 4, false, now, 0)
}

#[test]
fn the_identification_and_protection_registers_read_as_the_boards() {
    let mut memory = board();
    assert_eq!(memory.read32(CLIDR), 0x0900_0003);
    assert_eq!(memory.read32(CTR), 0x8303_C003);
    assert_eq!(memory.read32(CCSIDR), 0xF00F_E019);
    assert_eq!(memory.read32(MPU_TYPE), 0x1000);
    memory.write32(MPU_RNR, 3);
    memory.write32(MPU_RBAR, SDRAM);
    memory.write32(MPU_RASR, 0x1303_002D);
    assert_eq!(memory.read32(MPU_RBAR), SDRAM | 3);
    assert_eq!(memory.read32(MPU_RASR), 0x1303_002D);
    memory.write32(MPU_RNR, 4);
    assert_eq!(memory.read32(MPU_RASR), 0);
    // one byte of a register leaves the others
    memory.write32(MPU_RNR, 3);
    memory.write8(MPU_RASR + 1, 0x11);
    assert_eq!(memory.read32(MPU_RASR), 0x1303_112D);
}

#[test]
fn the_sdram_registers_read_back_and_set_its_timing() {
    let mut memory = board();
    memory.data_side().set_ccr(CCR_DC);
    assert_eq!(load(&memory, 0), 0, "no SDRAM clock before it is set up");
    set_up(&mut memory);
    assert_eq!(memory.read32(FMC_SDRAM_BASE + 0x14), 0x754);
    assert!(load(&memory, 1000) > 0);
}

#[test]
fn cache_maintenance_written_to_the_map_reaches_the_cache() {
    let mut memory = board();
    set_up(&mut memory);
    assert!(load(&memory, 0) > 0);
    assert_eq!(load(&memory, 1000), 0);
    memory.write32(DCIMVAC, SDRAM);
    assert!(load(&memory, 2000) > 0);
}

#[test]
fn a_reset_of_the_board_resets_the_data_side() {
    let mut memory = board();
    set_up(&mut memory);
    load(&memory, 0);
    memory.reset_peripherals(ResetCause::Software);
    assert_eq!(memory.read32(MPU_CTRL), 0);
    assert_eq!(memory.read32(FMC_SDRAM_BASE), 0x2D0);
    memory.data_side().set_ccr(CCR_DC);
    assert_eq!(load(&memory, 1000), 0, "no SDRAM clock again");
    // the line that was held is gone
    set_up(&mut memory);
    assert!(load(&memory, 2000) > 0);
}
