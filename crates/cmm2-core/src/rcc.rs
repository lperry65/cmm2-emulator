//! The reset and clock controller. The clocks start instantly: the firmware only waits for
//! the ready flags, so they read as set as soon as what they wait for is switched on.
//!
//! Two clocks are worked out from the registers: PLL3's R output, which is the LTDC's pixel
//! clock, and the FMC's kernel clock, which is PLL2's R output or the bus clock and sets the
//! speed of the SDRAM. The firmware sets PLL3 for each video mode, so the frame timing follows
//! from it. The other PLL outputs are only stored. PLL3 only locks (PLL3RDY) when the reference
//! and the VCO are in the chip's ranges; otherwise it has no clock and never becomes ready. PLL2
//! out of range has no clock either, but its ready flag follows its on bit.
//!
//! The RNG's clock gate, reset and kernel clock are also worked out here and handed to the RNG
//! (see docs/rng.md).

use crate::clock::{CORE_HZ, Clock};
use crate::peripheral::{ResetCause, StubRegisters};
use crate::registers::{Registers, WordAccess, follow};
use crate::svd::Svd;

mod rng_clock;
mod signal;
pub(crate) use rng_clock::{RngClock, RngClockState};
use signal::Signal;

pub const RCC_BASE: u32 = 0x5802_4400;
pub const RCC_SIZE: u32 = 0x400;

// Register offsets and bit positions, as the SVD gives them.
const CR: u32 = 0x00;
const CFGR: u32 = 0x10;
const PLLCKSELR: u32 = 0x28;
const PLLCFGR: u32 = 0x2C;
const PLL3DIVR: u32 = 0x40;
const PLL3FRACR: u32 = 0x44;
const PLL2DIVR: u32 = 0x38;
const PLL2FRACR: u32 = 0x3C;
const D1CCIPR: u32 = 0x4C;
const D2CCIP2R: u32 = 0x54;
const BDCR: u32 = 0x70;
const CSR: u32 = 0x74;
const AHB2RSTR: u32 = 0x84;
const RSR: u32 = 0xD0;
const AHB2ENR: u32 = 0xDC;
// The same register as AHB2ENR, at a second offset (RM0433 8.7.42, Table 68).
const C1_AHB2ENR: u32 = 0x13C;

// RCC_CR: each ready bit follows the on bit next to it in this table.
const READY_FOLLOWS_ON: [(u32, u32); 7] = [
    (1 << 0, 1 << 2),   // HSION, HSIRDY
    (1 << 7, 1 << 8),   // CSION, CSIRDY
    (1 << 12, 1 << 13), // RC48ON, RC48RDY
    (1 << 16, 1 << 17), // HSEON, HSERDY
    (1 << 24, 1 << 25), // PLL1ON, PLL1RDY
    (1 << 26, 1 << 27), // PLL2ON, PLL2RDY
    (1 << 28, 1 << 29), // PLL3ON, PLL3RDY
];
// RCC_CR: the board reads these as set whatever the on bits say.
const HSIDIVF: u32 = 1 << 5;
const PLL3ON: u32 = 1 << 28; // RCC_CR
const PLL2ON: u32 = 1 << 26; // RCC_CR
const PLL3RDY: u32 = 1 << 29; // RCC_CR
const D1CKRDY: u32 = 1 << 14;
const D2CKRDY: u32 = 1 << 15;
const SW: u32 = 0b111; // RCC_CFGR
const SWS: u32 = 0b111 << 3; // RCC_CFGR
const LSEON: u32 = 1 << 0; // RCC_BDCR
const LSERDY: u32 = 1 << 1; // RCC_BDCR
const LSION: u32 = 1 << 0; // RCC_CSR
const LSIRDY: u32 = 1 << 1; // RCC_CSR
// RCC_RSR: the flags the model sets, the bit that clears them all, and every flag bit.
const RMVF: u32 = 1 << 16;
const PINRSTF: u32 = 1 << 22;
const SFTRSTF: u32 = 1 << 24;
const POWER_ON_FLAGS: u32 = 1 << 21 | 1 << 22 | 1 << 23; // BORRSTF, PINRSTF, PORRSTF
const FLAGS: u32 = 0x55FA_0000;

// The RNG's bits: RCC_AHB2ENR.RNGEN and RCC_AHB2RSTR.RNGRST (bit 6 of both), the two bits of
// RCC_D2CCIP2R that pick its kernel clock (RM0433 8.7.5, p. 416, and Figure 58, p. 364), and
// the on bits of the oscillators that can be that clock.
const RNGEN: u32 = 1 << 6;
const RNGRST: u32 = 1 << 6;
const RNGSEL_SHIFT: u32 = 8;
const RC48ON: u32 = 1 << 12; // RCC_CR, HSI48ON in the manual
const PLL1ON: u32 = 1 << 24; // RCC_CR

/// The kernel clock of the RNG in Hz, from RNGSEL and the oscillators: 0 when the one it picks
/// is off, as then there is no clock (Figure 58).
fn rng_kernel_hz(sel: u32, cr: u32, bdcr: u32, csr: u32) -> u64 {
    match sel {
        0 if cr & RC48ON != 0 => 48_000_000, // hsi48_ck
        // pll1_q_ck. PLL1's outputs are not worked out, so I take it as 48 MHz whenever PLL1
        // is on (the firmware picks hsi48).
        1 if cr & PLL1ON != 0 => 48_000_000,
        2 if bdcr & LSEON != 0 => 32_768, // lse_ck
        3 if csr & LSION != 0 => 32_000,  // lsi_ck, nominally 32 kHz
        _ => 0,
    }
}

/// The bus clock, rcc_hclk3, which the FMC has after a reset. The firmware leaves it at half
/// the core clock; the bus prescalers are not modelled.
const HCLK3_HZ: u64 = CORE_HZ / 2;

/// The board's crystal. PLL2 and PLL3 are fed from it, and the PLL sources the board does not use
/// (the internal oscillators) are not modelled.
const HSE_HZ: u64 = 8_000_000;
const PLLSRC_HSE: u32 = 2; // RCC_PLLCKSELR, bits 1:0
const PLL3FRACEN: u32 = 1 << 8; // RCC_PLLCFGR
const PLL3VCOSEL: u32 = 1 << 9; // RCC_PLLCFGR
const DIVR3EN: u32 = 1 << 24; // RCC_PLLCFGR
const DIVM3_BITS: u32 = 0x3F << 20; // RCC_PLLCKSELR
const PLL2FRACEN: u32 = 1 << 4; // RCC_PLLCFGR
const PLL2VCOSEL: u32 = 1 << 5; // RCC_PLLCFGR
const DIVR2EN: u32 = 1 << 21; // RCC_PLLCFGR
// The registers that the FMC's kernel clock depends on.
const FMC_INPUTS: [u32; 6] = [CR, PLLCKSELR, PLLCFGR, PLL2DIVR, PLL2FRACR, D1CCIPR];
const PLLSRC_BITS: u32 = 3; // RCC_PLLCKSELR
const ANY_PLL_ON: u32 = PLL1ON | PLL2ON | PLL3ON; // RCC_CR
// RCC_PLLCFGR: DIVR3EN, DIVQ3EN, DIVP3EN, PLL3RGE and PLL3VCOSEL, not PLL3FRACEN.
const PLL3_CONFIG_BITS: u32 = 7 << 22 | 3 << 10 | PLL3VCOSEL;
// The registers that PLL3's R output depends on.
const PLL3_INPUTS: [u32; 5] = [CR, PLLCKSELR, PLLCFGR, PLL3DIVR, PLL3FRACR];
// The registers that the RNG's clocks and reset depend on.
const RNG_INPUTS: [u32; 6] = [CR, D2CCIP2R, BDCR, CSR, AHB2RSTR, AHB2ENR];

/// The pixel clock in Hz, as the RCC works it out from PLL3's registers, or 0 while PLL3 has no
/// R output. A cheap handle: clones share the value, so the LTDC can see what the firmware
/// programs here. Each change is logged with the core cycle it was made at, for the LTDC to take,
/// so that it sees every one however they come (a stop and a restart at the same rate too) and
/// when. A change also asks the clock for a tick at once, so the LTDC hears of it without the
/// firmware touching it.
#[derive(Clone, Debug)]
pub(crate) struct PixelClock(Signal<u64>);

impl PixelClock {
    /// A clock that is stopped, as PLL3 is until the firmware sets it up.
    pub(crate) fn new(clock: Clock) -> PixelClock {
        PixelClock(Signal::new(clock, 0))
    }

    /// A clock that has been running at `hz` since the start, for a controller that has no RCC
    /// beside it.
    #[cfg(test)]
    pub(crate) fn running_at(clock: Clock, hz: u64) -> PixelClock {
        PixelClock(Signal::new(clock, hz))
    }

    pub(crate) fn hz(&self) -> u64 {
        self.0.get()
    }

    /// The changes since the last call, oldest first, each as the core cycle and the new rate.
    pub(crate) fn take_changes(&self) -> Vec<(u64, u64)> {
        self.0.take_changes()
    }

    pub(crate) fn set(&self, hz: u64) {
        self.0.set(hz);
    }
}

/// The FMC's kernel clock in Hz, or 0 while it has none that is worked out.
#[derive(Clone, Debug, Default)]
pub(crate) struct FmcClock(std::rc::Rc<std::cell::Cell<u64>>);

impl FmcClock {
    pub(crate) fn hz(&self) -> u64 {
        self.0.get()
    }

    pub(crate) fn set(&self, hz: u64) {
        self.0.set(hz);
    }
}

/// Plain registers with the SVD reset values, except for the status bits that the hardware
/// computes. Those are worked out on every read and ignore what is written to them.
///
/// RCC_RSR holds why the chip last reset, and RMVF clears it. RCC_BDCR is in the backup
/// domain, so a system reset leaves it as it was.
#[derive(Debug)]
pub struct RccRegisters {
    stored: StubRegisters,
    /// PLL3's SH_REG, the fraction the sigma-delta modulator works from: FRACN3 as it was when
    /// PLL3FRACEN last went from 0 to 1, and 0 from a reset (RM0433 8.5.5, p. 347).
    sh_reg: u32,
    rsr: u32,
    pixel_clock: PixelClock,
    rng_clock: RngClock,
    fmc_clock: FmcClock,
}

/// What PLL3's VCO comes to, for the source and dividers the firmware has set.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Vco {
    /// The source is not the crystal, which is all the model works out: the PLL is taken to lock
    /// when it is switched on, and has no clock.
    NotModelled,
    /// A reference or a VCO outside what the chip accepts, or DIVM3 of 0: the PLL does not lock.
    OutOfRange,
    /// The VCO in Hz is `hz / per`, kept as a fraction so that nothing is rounded before the end.
    Hz { hz: u128, per: u128 },
}

// What the PLLs take, from RM0433 8.5.5 (PLL block diagram and text, pp. 346 to 348) and the
// descriptions of RCC_PLLCFGR (8.7.12, p. 401), RCC_PLL3DIVR (8.7.17, p. 410) and
// RCC_PLL3FRACR (8.7.18, p. 411). The reference (the input divided by DIVM3) must be 1 to
// 16 MHz. The wide VCO (VCOH, PLL3VCOSEL clear) takes a reference of 2 to 16 MHz and makes 192 to
// 960 MHz; the medium one (VCOL, set) takes 1 to 2 MHz and makes 150 to 420 MHz (the
// manual has VCOL chosen for a reference of 2 MHz or less, and VCOH otherwise). PLL3RGE is only
// to be set to the reference's range for optimal performance, so it is not a condition here.
// DIVN3 is 4 to 512 (the field, 3 to 0x1FF); no VCO range can be reached with less, so the
// range of the VCO covers the lower limit. The manual does not say what a PLL does outside
// these ranges (it does not guarantee the output frequency): the model does not lock it.
const REFERENCE_HZ: std::ops::RangeInclusive<u128> = 1_000_000..=16_000_000;
const WIDE_REFERENCE_HZ: std::ops::RangeInclusive<u128> = 2_000_000..=16_000_000;
const MEDIUM_REFERENCE_HZ: std::ops::RangeInclusive<u128> = 1_000_000..=2_000_000;
const WIDE_VCO_HZ: std::ops::RangeInclusive<u128> = 192_000_000..=960_000_000;
const MEDIUM_VCO_HZ: std::ops::RangeInclusive<u128> = 150_000_000..=420_000_000;

impl RccRegisters {
    fn pll3_vco(&mut self) -> Vco {
        let (cksel, cfgr) = (self.stored.read(PLLCKSELR), self.stored.read(PLLCFGR));
        let divn = self.stored.read(PLL3DIVR);
        vco(
            cksel,
            cksel >> 20 & 0x3F,
            divn,
            self.sh_reg,
            cfgr & PLL3VCOSEL != 0,
        )
    }

    /// PLL2's VCO. Its fraction is read as it stands while PLL2FRACEN is set; the latch that
    /// PLL3 has for it is not modelled.
    fn pll2_vco(&mut self) -> Vco {
        let (cksel, cfgr) = (self.stored.read(PLLCKSELR), self.stored.read(PLLCFGR));
        let divn = self.stored.read(PLL2DIVR);
        let frac = match cfgr & PLL2FRACEN {
            0 => 0,
            _ => self.stored.read(PLL2FRACR) >> 3 & 0x1FFF,
        };
        vco(
            cksel,
            cksel >> 12 & 0x3F,
            divn,
            frac,
            cfgr & PLL2VCOSEL != 0,
        )
    }

    /// The bits of the register at `offset` that a write cannot change now (RM0433: DIVM3, and
    /// PLLSRC while any PLL is on, p. 347 and 398; PLL3RGE, PLL3VCOSEL, DIVR3EN, DIVQ3EN and
    /// DIVP3EN with PLL3 on, p. 401; DIVN3 and the three dividers, p. 409 and 410). FRACN3 and
    /// PLL3FRACEN can be written at any time (p. 411).
    fn locked_while_pll3_on(&mut self, offset: u32) -> u32 {
        let cr = self.stored.read(CR);
        let pll3_on = cr & PLL3ON != 0;
        match offset {
            PLLCKSELR => {
                (if pll3_on { DIVM3_BITS } else { 0 })
                    | (if cr & ANY_PLL_ON != 0 { PLLSRC_BITS } else { 0 })
            }
            PLLCFGR if pll3_on => PLL3_CONFIG_BITS,
            PLL3DIVR if pll3_on => u32::MAX,
            _ => 0,
        }
    }

    /// PLL3's R output: the VCO divided by DIVR3.
    fn pll3_r_hz(&mut self) -> u64 {
        let on = self.stored.read(CR) & PLL3ON != 0 && self.stored.read(PLLCFGR) & DIVR3EN != 0;
        let vco = self.pll3_vco();
        r_output(vco, on, self.stored.read(PLL3DIVR))
    }

    fn pll2_r_hz(&mut self) -> u64 {
        let on = self.stored.read(CR) & PLL2ON != 0 && self.stored.read(PLLCFGR) & DIVR2EN != 0;
        let vco = self.pll2_vco();
        r_output(vco, on, self.stored.read(PLL2DIVR))
    }

    /// The FMC's kernel clock, from D1CCIPR.FMCSEL. The outputs of PLL1 and per_ck are not
    /// worked out, so those sources give no clock.
    fn update_fmc_clock(&mut self) {
        let hz = match self.stored.read(D1CCIPR) & 3 {
            0 => HCLK3_HZ,
            2 => self.pll2_r_hz(),
            _ => 0,
        };
        self.fmc_clock.set(hz);
    }

    fn update_pixel_clock(&mut self) {
        let hz = self.pll3_r_hz();
        self.pixel_clock.set(hz);
    }

    /// Tells the RNG what its clocks and reset are now.
    fn update_rng_clock(&mut self) {
        self.rng_clock.set(rng_state(&mut self.stored));
    }
}

/// What a PLL's VCO comes to: `divm` is its input divider, `divn` its DIVR register and `frac`
/// its fraction, of 8192.
fn vco(cksel: u32, divm: u32, divn: u32, frac: u32, medium: bool) -> Vco {
    if cksel & PLLSRC_BITS != PLLSRC_HSE {
        return Vco::NotModelled;
    }
    let divm = u128::from(divm);
    // DIVM of 0 switches the PLL off. The reference is HSE / DIVM, so its range is a range on
    // HSE, compared with the range times DIVM instead of dividing.
    let hse = u128::from(HSE_HZ);
    let reference = if medium {
        MEDIUM_REFERENCE_HZ
    } else {
        WIDE_REFERENCE_HZ
    };
    if divm == 0
        || hse < reference.start().max(REFERENCE_HZ.start()) * divm
        || hse > reference.end().min(REFERENCE_HZ.end()) * divm
    {
        return Vco::OutOfRange;
    }
    // HSE / DIVM x (DIVN + FRACN / 8192), with the 8192 and DIVM kept apart. The field holds
    // DIVN less 1.
    let divn = u128::from(divn & 0x1FF) + 1;
    let (hz, per) = (hse * (divn << 13 | u128::from(frac)), divm << 13);
    let range = if medium { MEDIUM_VCO_HZ } else { WIDE_VCO_HZ };
    if hz < range.start() * per || hz > range.end() * per {
        return Vco::OutOfRange;
    }
    Vco::Hz { hz, per }
}

/// A PLL's R output, 0 while it has none: the VCO divided by DIVR, which is in bits 30:24 of its
/// DIVR register.
fn r_output(vco: Vco, on: bool, divr_register: u32) -> u64 {
    let Vco::Hz { hz, per } = vco else {
        return 0;
    };
    if !on {
        return 0;
    }
    let divr = u128::from(divr_register >> 24 & 0x7F) + 1;
    (hz / (per * divr)) as u64
}

/// What the RNG's clocks and reset are, from the registers.
fn rng_state(stored: &mut StubRegisters) -> RngClockState {
    let sel = stored.read(D2CCIP2R) >> RNGSEL_SHIFT & 3;
    RngClockState {
        enabled: stored.read(AHB2ENR) & RNGEN != 0,
        in_reset: stored.read(AHB2RSTR) & RNGRST != 0,
        kernel_hz: rng_kernel_hz(sel, stored.read(CR), stored.read(BDCR), stored.read(CSR)),
    }
}

/// The offset a register is stored at: RCC_C1_AHB2ENR is the same register as RCC_AHB2ENR.
fn canonical(offset: u32) -> u32 {
    if offset == C1_AHB2ENR {
        AHB2ENR
    } else {
        offset
    }
}

impl Registers for RccRegisters {
    fn read(&mut self, offset: u32) -> u32 {
        let offset = canonical(offset);
        let value = self.stored.read(offset);
        match offset {
            CR => {
                let ready = READY_FOLLOWS_ON
                    .iter()
                    .fold(value | HSIDIVF | D1CKRDY | D2CKRDY, |v, &(on, ready)| {
                        follow(v, on, ready)
                    });
                // A PLL set to what it cannot lock on does not become ready.
                if self.pll3_vco() == Vco::OutOfRange {
                    ready & !PLL3RDY
                } else {
                    ready
                }
            }
            CFGR => value & !SWS | (value & SW) << 3,
            BDCR => follow(value, LSEON, LSERDY),
            CSR => follow(value, LSION, LSIRDY),
            RSR => self.rsr,
            _ => value,
        }
    }

    fn write(&mut self, offset: u32, value: u32, mask: u32) {
        let offset = canonical(offset);
        if offset == RSR {
            if value & mask & RMVF != 0 {
                self.rsr &= !FLAGS;
            }
        } else {
            let was_latching = self.stored.read(PLLCFGR) & PLL3FRACEN != 0;
            let locked = self.locked_while_pll3_on(offset);
            self.stored.write(offset, value, mask & !locked);
            if self.stored.read(PLLCFGR) & PLL3FRACEN != 0 && !was_latching {
                self.sh_reg = self.stored.read(PLL3FRACR) >> 3 & 0x1FFF;
            }
            if PLL3_INPUTS.contains(&offset) {
                self.update_pixel_clock();
            }
            if RNG_INPUTS.contains(&offset) {
                self.update_rng_clock();
            }
            if FMC_INPUTS.contains(&offset) {
                self.update_fmc_clock();
            }
        }
    }

    fn reset(&mut self, cause: ResetCause) {
        let bdcr = self.stored.read(BDCR);
        self.stored.reset(cause);
        self.stored.write(BDCR, bdcr, u32::MAX);
        self.sh_reg = 0;
        // A software reset sets the pin flag too, as on the chip.
        self.rsr = match cause {
            ResetCause::PowerOn => POWER_ON_FLAGS,
            ResetCause::Software => SFTRSTF | PINRSTF,
        };
        self.update_pixel_clock();
        self.update_rng_clock();
        self.update_fmc_clock();
    }
}

pub type Rcc = WordAccess<RccRegisters>;

impl Rcc {
    pub fn new(clock: Clock) -> Rcc {
        let mut stored = StubRegisters::with_reset_values(RCC_BASE, Svd::stm32h743());
        let rng_clock = RngClock::new(clock.clone(), rng_state(&mut stored));
        let fmc_clock = FmcClock::default();
        fmc_clock.set(HCLK3_HZ);
        WordAccess::wrap(RccRegisters {
            stored,
            sh_reg: 0,
            rsr: POWER_ON_FLAGS,
            pixel_clock: PixelClock::new(clock),
            rng_clock,
            fmc_clock,
        })
    }

    /// The RNG's clocks and reset, for the RNG to run by.
    pub(crate) fn rng_clock(&self) -> RngClock {
        self.inner().rng_clock.clone()
    }

    /// The FMC's kernel clock, for the data side to work the SDRAM's timing from.
    pub(crate) fn fmc_clock(&self) -> FmcClock {
        self.inner().fmc_clock.clone()
    }

    /// The pixel clock, for the LTDC to run its frame by.
    pub(crate) fn pixel_clock(&self) -> PixelClock {
        self.inner().pixel_clock.clone()
    }
}

#[cfg(test)]
mod tests;
