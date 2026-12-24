//! The registers that the data side answers for: the SDRAM controller's, the identification of
//! the caches, the MPU and the cache maintenance operations.

use super::costs::SdramRegisters;
use super::{DataSide, FMC_SDRAM_BASE, FMC_SDRAM_SIZE};
use crate::peripheral::{ResetCause, StubRegisters};
use crate::registers::{Registers, WordAccess};
use crate::svd::Svd;

/// The SDRAM registers as a reset leaves them (RM0433 22.9.5).
pub(super) fn sdram_reset_values() -> SdramRegisters {
    SdramRegisters {
        sdcr1: 0x0000_02D0,
        sdcr2: 0x0000_02D0,
        sdtr1: 0x0FFF_FFFF,
        sdtr2: 0x0FFF_FFFF,
        sdrtr: 0,
    }
}

/// The FMC's SDRAM controller registers: plain registers, with the data side told of each.
pub(crate) struct SdramControllerRegisters {
    stored: StubRegisters,
    data: DataSide,
}

pub(crate) type SdramController = WordAccess<SdramControllerRegisters>;

impl SdramController {
    pub(crate) fn new(data: DataSide) -> SdramController {
        WordAccess::wrap(SdramControllerRegisters {
            stored: StubRegisters::with_reset_values(FMC_SDRAM_BASE, Svd::stm32h743()),
            data,
        })
    }
}

impl Registers for SdramControllerRegisters {
    fn read(&mut self, offset: u32) -> u32 {
        self.stored.read(offset)
    }

    fn write(&mut self, offset: u32, value: u32, mask: u32) {
        self.stored.write(offset, value, mask);
        if offset < FMC_SDRAM_SIZE {
            self.data
                .sdram_register(FMC_SDRAM_BASE + offset, self.stored.read(offset));
        }
    }

    fn reset(&mut self, cause: ResetCause) {
        // the data side is reset with the machine
        self.stored.reset(cause);
    }
}

/// A part of the system control space, from `base`: the registers that the data side models
/// answer for themselves, and the rest remember what was written.
pub(crate) struct SystemControlRegisters {
    base: u32,
    stored: StubRegisters,
    data: DataSide,
}

pub(crate) type SystemControl = WordAccess<SystemControlRegisters>;

impl SystemControl {
    pub(crate) fn new(base: u32, data: DataSide) -> SystemControl {
        WordAccess::wrap(SystemControlRegisters {
            base,
            stored: StubRegisters::default(),
            data,
        })
    }
}

impl Registers for SystemControlRegisters {
    fn read(&mut self, offset: u32) -> u32 {
        self.data
            .system_read(self.base + offset)
            .unwrap_or_else(|| self.stored.read(offset))
    }

    fn write(&mut self, offset: u32, value: u32, mask: u32) {
        // a narrow write merges with what the register reads now
        let merged = self.read(offset) & !mask | value & mask;
        self.stored.write(offset, value, mask);
        self.data.system_write(self.base + offset, merged);
    }

    fn reset(&mut self, cause: ResetCause) {
        self.stored.reset(cause);
    }
}
