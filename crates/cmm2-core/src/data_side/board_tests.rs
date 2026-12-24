//! The model fed at the board's pace. The accesses of each kernel of `tm_mem` are given to the
//! data side, spaced by what that kernel costs an operation on the board's DTCM, and the whole
//! is compared with what the board took. This holds the memory model to the board without this
//! emulator's own instruction costs, which are not the board's yet.
//!
//! The board's figures are `tm_mem` (tools/timing) on a Colour Maximite 2 with 7.00.00RC6, two
//! runs on 22 December 2026, cycles an operation: the middle run of 2N turns less the middle run
//! of N, as `tools/timing/compare.py` takes it.
//!
//! The figures that data side constants come from, where they are among the rows, are in
//! `SOURCES`.
//!
//! `BOARD` has MODE 1.8's rows for the SDRAM (an array and a page), the AXI RAM and the flash,
//! and MODE 8,12's for the SRAM: of a block over 4 KB, a chase, and streams of loads and of
//! stores, the AXI RAM's loads and the flash's stores apart.
//!
//! `BOARD_8_12` has MODE 8,12's rows for the SDRAM, where the display has its share: an array, a
//! page and the page on show, of 64 KB and more, fed from several places in the visible lines.
//! All are checks, none a source. The page on show is not cached: its stores and its `ldr` are
//! here, but its loads by their size and its chase are not, as a load that is not cached costs
//! what the emulator cannot say yet (it does not follow what needs a load's result).
//!
//! The whole pages of 614,400 bytes are left out too. A run of the board's takes a quarter of a
//! frame or more, a run of twice the turns half or more, so the longer one meets the blank more
//! often, and how often is not in the figures: the board's stores of a whole page are about a
//! seventh quicker than its stores of 64 KB, where the display is at work all through.
//!
//! The rest of tm_mem is not here:
//!
//! - the two loops, which time no memory;
//! - the DTCM, which gives the pace;
//! - the copies from one block to another, which this feeding has no kernel for;
//! - the blocks of 4 KB and less (the SRAM's stores are only of 256 bytes, so it has no store row):
//!   the two tests below hold what a cached one costs, and the AXI RAM is not cached;
//! - the loads of AXI RAM, chases and streams: its figures for loads come from them, those in a
//!   stream, and a load on its own costs more, which is not modelled;
//! - MODE 8,12's second measure of the flash.
//!
//! So the figures for loads of AXI RAM have no row here.
//!
//! One step of the feeding is this test's own and not the model's: a chase's next load needs the
//! word of this one, so up to 3 cycles of what a miss waits are taken off the DTCM's pace, which
//! already holds the time from a load to the use of its word.

use super::attributes::{MPU_RASR, MPU_RBAR, MPU_RNR};
use super::tests::rc6;
use super::*;
use crate::clock::CORE_HZ;
use crate::ltdc::{LayerReads, Reads, Running};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Array,
    Page,
    Axi,
    Flash,
    Sram,
    Shown,
}

use Place::{Array, Axi, Flash, Page, Shown, Sram};

impl Place {
    fn base(self) -> u32 {
        match self {
            Array => 0xD020_0000,
            Page => 0xD040_0000,
            Axi => 0x2400_0000,
            Flash => 0x0800_0000,
            Sram => 0x3000_0000,
            Shown => 0xD000_0000,
        }
    }
}

/// The board's rows: the memory, the kernel, the block and the stride, and the cycles an
/// operation in the first run and the second.
const BOARD: &[(Place, &str, u32, u32, [f64; 2])] = &[
    (Array, "chase", 8_192, 4, [3.75, 3.83]),
    (Array, "chase", 8_192, 32, [3.75, 3.75]),
    (Array, "chase", 8_192, 64, [3.75, 3.75]),
    (Array, "chase", 8_192, 1024, [3.75, 3.75]),
    (Array, "chase", 12_288, 4, [9.08, 3.75]),
    (Array, "chase", 12_288, 32, [3.75, 3.75]),
    (Array, "chase", 12_288, 64, [4.32, 3.75]),
    (Array, "chase", 12_288, 1024, [3.75, 3.75]),
    (Array, "chase", 16_384, 4, [3.94, 4.12]),
    (Array, "chase", 16_384, 32, [3.75, 14.96]),
    (Array, "chase", 16_384, 64, [3.75, 3.75]),
    (Array, "chase", 16_384, 1024, [3.75, 3.75]),
    (Array, "chase", 16_384, 4096, [3.75, 3.75]),
    (Array, "chase", 24_576, 4, [8.65, 8.64]),
    (Array, "chase", 24_576, 32, [52.58, 57.74]),
    (Array, "chase", 24_576, 64, [45.80, 45.04]),
    (Array, "chase", 24_576, 1024, [50.73, 51.12]),
    (Array, "chase", 32_768, 4, [10.00, 11.24]),
    (Array, "chase", 32_768, 32, [55.98, 57.66]),
    (Array, "chase", 32_768, 64, [56.50, 53.29]),
    (Array, "chase", 32_768, 1024, [63.64, 63.72]),
    (Array, "chase", 32_768, 4096, [101.56, 101.54]),
    (Array, "chase", 65_536, 4, [11.62, 12.14]),
    (Array, "chase", 65_536, 32, [75.16, 71.30]),
    (Array, "chase", 65_536, 64, [75.93, 73.40]),
    (Array, "chase", 65_536, 1024, [82.48, 82.50]),
    (Array, "chase", 65_536, 4096, [101.54, 101.53]),
    (Array, "chase", 262_144, 4, [13.00, 12.99]),
    (Array, "chase", 262_144, 32, [84.73, 84.05]),
    (Array, "chase", 262_144, 64, [84.52, 84.02]),
    (Array, "chase", 262_144, 1024, [96.76, 96.78]),
    (Array, "chase", 262_144, 4096, [101.54, 101.53]),
    (Array, "ldrb", 65_536, 0, [2.98, 3.08]),
    (Array, "ldrh", 65_536, 0, [5.71, 5.89]),
    (Array, "ldr", 65_536, 0, [10.53, 11.06]),
    (Array, "ldrd", 65_536, 0, [22.18, 21.95]),
    (Array, "ldm8", 65_536, 0, [88.76, 86.29]),
    (Array, "vldr64", 65_536, 0, [21.33, 22.16]),
    (Array, "strb", 65_536, 0, [2.06, 2.06]),
    (Array, "strh", 65_536, 0, [4.09, 4.09]),
    (Array, "str", 65_536, 0, [8.23, 8.23]),
    (Array, "strd", 65_536, 0, [16.38, 16.47]),
    (Array, "stm8", 65_536, 0, [65.20, 65.44]),
    (Array, "vstr64", 65_536, 0, [16.44, 16.45]),
    (Array, "str_line", 65_536, 0, [16.82, 16.84]),
    (Page, "chase", 8_192, 4, [12.30, 3.75]),
    (Page, "chase", 8_192, 32, [8.73, 3.75]),
    (Page, "chase", 8_192, 64, [3.75, 3.75]),
    (Page, "chase", 8_192, 1024, [3.75, 3.75]),
    (Page, "chase", 12_288, 4, [3.75, 3.96]),
    (Page, "chase", 12_288, 32, [13.83, 3.75]),
    (Page, "chase", 12_288, 64, [3.74, 3.75]),
    (Page, "chase", 12_288, 1024, [3.75, 3.75]),
    (Page, "chase", 16_384, 4, [3.97, 3.99]),
    (Page, "chase", 16_384, 32, [3.75, 3.75]),
    (Page, "chase", 16_384, 64, [3.75, 3.75]),
    (Page, "chase", 16_384, 1024, [3.75, 3.75]),
    (Page, "chase", 16_384, 4096, [3.75, 3.75]),
    (Page, "chase", 24_576, 4, [8.56, 8.60]),
    (Page, "chase", 24_576, 32, [41.01, 44.79]),
    (Page, "chase", 24_576, 64, [47.33, 42.61]),
    (Page, "chase", 24_576, 1024, [50.38, 50.90]),
    (Page, "chase", 32_768, 4, [9.79, 10.12]),
    (Page, "chase", 32_768, 32, [59.63, 58.14]),
    (Page, "chase", 32_768, 64, [56.42, 55.05]),
    (Page, "chase", 32_768, 1024, [63.44, 63.41]),
    (Page, "chase", 32_768, 4096, [101.50, 101.53]),
    (Page, "chase", 65_536, 4, [12.06, 12.08]),
    (Page, "chase", 65_536, 32, [71.45, 71.35]),
    (Page, "chase", 65_536, 64, [71.85, 76.69]),
    (Page, "chase", 65_536, 1024, [82.49, 82.45]),
    (Page, "chase", 65_536, 4096, [101.57, 101.55]),
    (Page, "chase", 262_144, 4, [13.01, 12.98]),
    (Page, "chase", 262_144, 32, [84.65, 84.62]),
    (Page, "chase", 262_144, 64, [83.61, 84.78]),
    (Page, "chase", 262_144, 1024, [98.04, 96.74]),
    (Page, "chase", 262_144, 4096, [101.55, 101.55]),
    (Page, "ldrb", 65_536, 0, [3.02, 3.02]),
    (Page, "ldrh", 65_536, 0, [5.75, 5.64]),
    (Page, "ldr", 65_536, 0, [10.50, 10.66]),
    (Page, "ldrd", 65_536, 0, [21.57, 21.91]),
    (Page, "ldm8", 65_536, 0, [88.69, 87.14]),
    (Page, "vldr64", 65_536, 0, [20.89, 21.55]),
    (Page, "strb", 65_536, 0, [2.06, 2.04]),
    (Page, "strh", 65_536, 0, [4.11, 4.07]),
    (Page, "str", 65_536, 0, [8.16, 8.23]),
    (Page, "strd", 65_536, 0, [16.46, 16.36]),
    (Page, "stm8", 65_536, 0, [65.79, 65.43]),
    (Page, "vstr64", 65_536, 0, [16.37, 16.37]),
    (Page, "str_line", 65_536, 0, [16.78, 16.76]),
    (Page, "ldr", 480_000, 0, [12.46, 12.42]),
    (Page, "strh", 480_000, 0, [4.10, 4.10]),
    (Page, "str", 480_000, 0, [8.20, 8.20]),
    (Page, "strd", 480_000, 0, [16.40, 16.40]),
    (Page, "stm8", 480_000, 0, [65.61, 65.61]),
    (Axi, "strb", 65_536, 0, [1.06, 1.06]),
    (Axi, "strh", 65_536, 0, [1.13, 1.13]),
    (Axi, "str", 65_536, 0, [1.78, 1.78]),
    (Axi, "strd", 65_536, 0, [3.57, 3.56]),
    (Axi, "stm8", 65_536, 0, [14.26, 14.26]),
    (Axi, "vstr64", 65_536, 0, [3.57, 3.56]),
    (Axi, "str_line", 65_536, 0, [10.19, 10.20]),
    (Axi, "strh", 480_000, 0, [1.13, 1.13]),
    (Axi, "str", 480_000, 0, [1.79, 1.79]),
    (Axi, "strd", 480_000, 0, [3.59, 3.57]),
    (Axi, "stm8", 480_000, 0, [14.36, 14.36]),
    (Flash, "chase", 8_192, 4, [3.78, 4.43]),
    (Flash, "chase", 8_192, 32, [3.75, 3.75]),
    (Flash, "chase", 8_192, 64, [3.75, 3.75]),
    (Flash, "chase", 8_192, 1024, [3.75, 3.75]),
    (Flash, "chase", 12_288, 4, [4.97, 4.90]),
    (Flash, "chase", 12_288, 32, [3.75, 3.75]),
    (Flash, "chase", 12_288, 64, [3.75, 3.75]),
    (Flash, "chase", 12_288, 1024, [3.75, 3.75]),
    (Flash, "chase", 16_384, 4, [3.76, 3.80]),
    (Flash, "chase", 16_384, 32, [3.75, 3.75]),
    (Flash, "chase", 16_384, 64, [11.81, 3.75]),
    (Flash, "chase", 16_384, 1024, [3.75, 3.75]),
    (Flash, "chase", 16_384, 4096, [3.75, 3.75]),
    (Flash, "chase", 24_576, 4, [4.37, 4.72]),
    (Flash, "chase", 24_576, 32, [9.18, 11.03]),
    (Flash, "chase", 24_576, 64, [9.12, 9.12]),
    (Flash, "chase", 24_576, 1024, [9.17, 9.17]),
    (Flash, "chase", 32_768, 4, [4.55, 4.53]),
    (Flash, "chase", 32_768, 32, [10.47, 10.47]),
    (Flash, "chase", 32_768, 64, [10.55, 10.47]),
    (Flash, "chase", 32_768, 1024, [10.44, 10.50]),
    (Flash, "chase", 32_768, 4096, [14.50, 14.50]),
    (Flash, "chase", 65_536, 4, [4.77, 4.76]),
    (Flash, "chase", 65_536, 32, [12.48, 12.49]),
    (Flash, "chase", 65_536, 64, [12.48, 11.81]),
    (Flash, "chase", 65_536, 1024, [12.50, 12.50]),
    (Flash, "chase", 65_536, 4096, [14.50, 14.50]),
    (Flash, "chase", 262_144, 4, [4.98, 5.01]),
    (Flash, "chase", 262_144, 32, [14.23, 14.11]),
    (Flash, "chase", 262_144, 64, [14.27, 14.33]),
    (Flash, "chase", 262_144, 1024, [14.00, 14.00]),
    (Flash, "chase", 262_144, 4096, [14.50, 14.50]),
    (Flash, "ldrb", 65_536, 0, [1.15, 1.14]),
    (Flash, "ldrh", 65_536, 0, [1.36, 1.37]),
    (Flash, "ldr", 65_536, 0, [2.26, 2.22]),
    (Flash, "ldrd", 65_536, 0, [4.59, 4.40]),
    (Flash, "ldm8", 65_536, 0, [17.81, 17.38]),
    (Flash, "vldr64", 65_536, 0, [4.54, 4.61]),
    (Sram, "chase", 8_192, 4, [3.75, 3.75]),
    (Sram, "chase", 8_192, 32, [3.75, 3.75]),
    (Sram, "chase", 8_192, 64, [3.75, 3.75]),
    (Sram, "chase", 8_192, 1024, [3.75, 3.75]),
    (Sram, "chase", 12_288, 4, [3.75, 3.75]),
    (Sram, "chase", 12_288, 32, [4.73, 3.75]),
    (Sram, "chase", 12_288, 64, [3.75, 3.75]),
    (Sram, "chase", 12_288, 1024, [3.75, 3.75]),
    (Sram, "chase", 16_384, 4, [3.75, 3.75]),
    (Sram, "chase", 16_384, 32, [3.75, 5.54]),
    (Sram, "chase", 16_384, 64, [3.75, 3.75]),
    (Sram, "chase", 16_384, 1024, [3.75, 3.75]),
    (Sram, "chase", 16_384, 4096, [3.75, 3.75]),
    (Sram, "chase", 24_576, 4, [4.57, 4.50]),
    (Sram, "chase", 24_576, 32, [12.92, 14.73]),
    (Sram, "chase", 24_576, 64, [12.83, 12.86]),
    (Sram, "chase", 24_576, 1024, [12.58, 12.75]),
    (Sram, "chase", 32_768, 4, [4.87, 4.91]),
    (Sram, "chase", 32_768, 32, [15.15, 13.96]),
    (Sram, "chase", 32_768, 64, [14.95, 15.15]),
    (Sram, "chase", 32_768, 1024, [15.06, 14.82]),
    (Sram, "chase", 32_768, 4096, [22.00, 22.00]),
    (Sram, "chase", 65_536, 4, [5.03, 5.06]),
    (Sram, "chase", 65_536, 32, [18.58, 19.29]),
    (Sram, "chase", 65_536, 64, [18.57, 18.57]),
    (Sram, "chase", 65_536, 1024, [18.60, 18.53]),
    (Sram, "chase", 65_536, 4096, [22.00, 22.00]),
    (Sram, "chase", 262_144, 4, [5.35, 5.34]),
    (Sram, "chase", 262_144, 32, [22.37, 22.20]),
    (Sram, "chase", 262_144, 64, [22.43, 22.48]),
    (Sram, "chase", 262_144, 1024, [22.05, 22.06]),
    (Sram, "chase", 262_144, 4096, [23.03, 23.03]),
    (Sram, "ldrb", 65_536, 0, [1.19, 1.22]),
    (Sram, "ldrh", 65_536, 0, [1.70, 1.70]),
    (Sram, "ldr", 65_536, 0, [3.09, 3.16]),
    (Sram, "ldrd", 65_536, 0, [6.02, 6.40]),
    (Sram, "ldm8", 65_536, 0, [24.65, 24.14]),
    (Sram, "vldr64", 65_536, 0, [5.70, 6.04]),
];
/// MODE 8,12's rows.
const BOARD_8_12: &[(Place, &str, u32, u32, [f64; 2])] = &[
    (Array, "chase", 65_536, 4, [18.88, 18.18]),
    (Array, "chase", 65_536, 32, [124.33, 122.90]),
    (Array, "chase", 65_536, 64, [120.97, 121.55]),
    (Array, "chase", 65_536, 1024, [135.24, 135.39]),
    (Array, "chase", 65_536, 4096, [166.39, 165.93]),
    (Array, "chase", 262_144, 4, [16.58, 15.53]),
    (Array, "chase", 262_144, 32, [137.77, 137.02]),
    (Array, "chase", 262_144, 64, [138.49, 135.47]),
    (Array, "chase", 262_144, 1024, [156.67, 156.98]),
    (Array, "chase", 262_144, 4096, [166.03, 167.28]),
    (Array, "ldrb", 65_536, 0, [5.19, 4.41]),
    (Array, "ldrh", 65_536, 0, [9.10, 9.45]),
    (Array, "ldr", 65_536, 0, [17.76, 16.71]),
    (Array, "ldrd", 65_536, 0, [33.78, 34.05]),
    (Array, "ldm8", 65_536, 0, [133.41, 142.69]),
    (Array, "vldr64", 65_536, 0, [33.75, 33.54]),
    (Array, "strb", 65_536, 0, [3.53, 3.54]),
    (Array, "strh", 65_536, 0, [7.07, 7.03]),
    (Array, "str", 65_536, 0, [14.11, 14.16]),
    (Array, "strd", 65_536, 0, [28.31, 28.32]),
    (Array, "stm8", 65_536, 0, [113.20, 113.29]),
    (Array, "vstr64", 65_536, 0, [28.24, 28.11]),
    (Array, "str_line", 65_536, 0, [29.40, 30.30]),
    (Page, "chase", 65_536, 4, [18.92, 19.35]),
    (Page, "chase", 65_536, 32, [121.19, 123.40]),
    (Page, "chase", 65_536, 64, [117.78, 128.35]),
    (Page, "chase", 65_536, 1024, [135.72, 134.91]),
    (Page, "chase", 65_536, 4096, [166.97, 165.97]),
    (Page, "chase", 262_144, 4, [15.07, 18.52]),
    (Page, "chase", 262_144, 32, [138.72, 140.61]),
    (Page, "chase", 262_144, 64, [141.70, 140.77]),
    (Page, "chase", 262_144, 1024, [159.77, 159.29]),
    (Page, "chase", 262_144, 4096, [166.49, 166.39]),
    (Page, "ldrb", 65_536, 0, [5.05, 4.99]),
    (Page, "ldrh", 65_536, 0, [9.75, 9.86]),
    (Page, "ldr", 65_536, 0, [17.24, 17.14]),
    (Page, "ldrd", 65_536, 0, [33.39, 34.98]),
    (Page, "ldm8", 65_536, 0, [147.66, 136.95]),
    (Page, "vldr64", 65_536, 0, [36.21, 34.66]),
    (Page, "strb", 65_536, 0, [3.57, 3.56]),
    (Page, "strh", 65_536, 0, [7.13, 7.13]),
    (Page, "str", 65_536, 0, [14.39, 14.16]),
    (Page, "strd", 65_536, 0, [28.49, 28.63]),
    (Page, "stm8", 65_536, 0, [113.19, 114.03]),
    (Page, "vstr64", 65_536, 0, [28.46, 28.34]),
    (Page, "str_line", 65_536, 0, [30.78, 30.53]),
    (Shown, "ldr", 65_536, 0, [42.03, 42.05]),
    (Shown, "strb", 65_536, 0, [3.61, 3.57]),
    (Shown, "strh", 65_536, 0, [7.21, 7.12]),
    (Shown, "str", 65_536, 0, [14.18, 14.21]),
    (Shown, "strd", 65_536, 0, [28.54, 28.32]),
    (Shown, "stm8", 65_536, 0, [115.33, 114.00]),
    (Shown, "vstr64", 65_536, 0, [28.84, 28.40]),
    (Shown, "str_line", 65_536, 0, [29.15, 29.20]),
];
/// The same kernels on the DTCM, which both modes give the same: what an operation costs with
/// nothing to wait for.
const DTCM: &[(&str, [f64; 2])] = &[
    ("chase", [3.75, 3.75]),
    ("ldrb", [0.83, 0.83]),
    ("ldrh", [0.69, 0.69]),
    ("ldr", [0.75, 0.75]),
    ("ldrd", [1.50, 1.50]),
    ("ldm8", [6.00, 6.00]),
    ("vldr64", [1.50, 1.50]),
    ("strb", [2.00, 2.00]),
    ("strh", [2.00, 2.00]),
    ("str", [1.25, 1.25]),
    ("strd", [1.50, 1.50]),
    ("stm8", [6.00, 6.00]),
    ("vstr64", [1.50, 1.50]),
    ("str_line", [1.50, 1.50]),
];
/// The rows that the data side's figures are taken from. Every other row is a check.
const SOURCES: &[(Place, &str, u32, u32)] = &[
    (Array, "ldr", 65_536, 0),
    (Flash, "ldr", 65_536, 0),
    (Sram, "ldr", 65_536, 0),
    (Flash, "chase", 65_536, 4096),
    (Sram, "chase", 65_536, 4096),
    (Axi, "stm8", 65_536, 0),
    (Axi, "str_line", 65_536, 0),
];

/// The rows that stay out of 10% of the board.
const OUT: &[(Place, &str, u32, u32)] = &[
    // A chase over half as much again as the cache, and more. How many lines of each set stay
    // decides these, and the board keeps more than the model does: why is not known.
    (Array, "chase", 24_576, 64),
    (Page, "chase", 24_576, 64),
    // A byte or a halfword stored to AXI RAM takes less than one stored to the DTCM, whose row
    // is the pace here, so the model cannot go as fast. Why the board's DTCM is the slower is
    // not known.
    (Axi, "strb", 65_536, 0),
    (Axi, "strh", 65_536, 0),
    (Axi, "strh", 480_000, 0),
    // 12 KB fits in the cache, and the model hits every time. The board's middle run still
    // misses, and its lowest run of the same row misses less: not known.
    (Flash, "chase", 12_288, 4),
    // The same as the first two.
    (Flash, "chase", 24_576, 64),
    (Flash, "chase", 32_768, 64),
    (Sram, "chase", 24_576, 64),
    (Sram, "chase", 32_768, 32),
    (Sram, "chase", 32_768, 64),
];

/// The rows of `BOARD_8_12` that stay out of 10% of the board.
const OUT_8_12: &[(Place, &str, u32, u32)] = &[
    // A chase that misses, its lines in order or nearly, is 11 to 14% under the board. The model
    // is 4 to 10% under it on the same chases in MODE 1,8, and the display adds less here than on
    // the board (1.54 to 1.57 times MODE 1,8's time against 1.62 to 1.71): why is not known.
    (Array, "chase", 65_536, 32),
    (Array, "chase", 65_536, 64),
    // The other way: the board's middle runs are quicker than the model, 16.58 and 15.53 in the
    // array. The same row of the page gives 15.07 and 18.52, which the model's 19.24 is within
    // 10% of. Why the runs differ by that much is not known.
    (Array, "chase", 262_144, 4),
    // As the first two.
    (Array, "chase", 262_144, 32),
    (Array, "chase", 262_144, 64),
    (Page, "chase", 65_536, 32),
    (Page, "chase", 262_144, 32),
    (Page, "chase", 262_144, 64),
    // A word stored to each line, 11% under. Not known.
    (Page, "str_line", 65_536, 0),
];

/// The lines of the frame that each row is fed from.
const PLACES: [u64; 5] = [40, 130, 220, 310, 400];

/// MODE 8,12 as 7.00.00RC6 sets it: 800 by 525 pixels at 25.2 MHz, a window of 640 by 480 from
/// pixel 144 of line 35, and the two layers' pages of 16 bits one after the other.
fn mode_8_12() -> Reads {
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
            hz: PIXEL_HZ,
        }),
        width: 800,
        height: 525,
        layers: [layer(Shown.base()), layer(Shown.base() + 614_400)],
    }
}

/// 8 MHz by 104 / 33.
const PIXEL_HZ: u64 = 25_212_121;

/// The cycles from a load to the use of what it loaded, when it hits: 3.75 an operation of the
/// DTCM's chase, of which the load itself is under one.
const HIT_DELAY: u32 = 3;

/// What a kernel does: `ops` operations in a turn, each of `words` accesses of `bytes`, `step`
/// apart, and the turn `advance` further on.
struct Kernel {
    ops: u32,
    words: u32,
    bytes: u32,
    step: u32,
    advance: u32,
    write: bool,
    chases: bool,
}

fn kernel(name: &str, stride: u32) -> Kernel {
    let shape = |ops, words, bytes, step, advance| Kernel {
        ops,
        words,
        bytes,
        step,
        advance,
        write: name.starts_with("st") || name == "vstr64",
        chases: name == "chase",
    };
    match name {
        "chase" => shape(4, 1, 4, stride, 4 * stride),
        "ldrb" | "strb" => shape(64, 1, 1, 1, 64),
        "ldrh" | "strh" => shape(32, 1, 2, 2, 64),
        "ldr" | "str" => shape(16, 1, 4, 4, 64),
        "ldrd" | "strd" | "vldr64" | "vstr64" => shape(8, 2, 4, 8, 64),
        "ldm8" | "stm8" => shape(2, 8, 4, 32, 64),
        "str_line" => shape(8, 1, 4, 32, 256),
        _ => panic!("no kernel {name}"),
    }
}

/// A run of a kernel over a block: the data side and the time so far.
struct Run {
    data: DataSide,
    /// The time in thousandths of a cycle: what the operations have cost with nothing to wait
    /// for, and what has been waited.
    time: u64,
    /// The part of it that was waited.
    waited: u64,
    block: std::ops::Range<u32>,
    at: u32,
}

impl Run {
    /// An empty cache. A walk from here comes to the state that the board's runs settle in: in
    /// each set three ways keep their lines and the fourth takes every miss.
    fn new(memory: Place, size: u32) -> Run {
        Run {
            data: rc6(),
            time: 0,
            waited: 0,
            block: memory.base()..memory.base() + size,
            at: memory.base(),
        }
    }

    /// The same in MODE 8,12, where the first 1.5 MB of the SDRAM is shared, and so not
    /// cached, and the display runs: from the start of `line` of a frame.
    fn shown(memory: Place, size: u32, line: u64) -> Run {
        let mut run = Run::new(memory, size);
        for (number, base) in [(2, 0xD000_0000), (3, 0xD008_0000), (4, 0xD010_0000)] {
            run.data.system_write(MPU_RNR, number);
            run.data.system_write(MPU_RBAR, base);
            run.data.system_write(MPU_RASR, 0x1307_0025);
        }
        run.data.display_reads().tell(mode_8_12());
        let line_pixels = 800 * line;
        run.time = line_pixels * CORE_HZ / PIXEL_HZ * 1000;
        run
    }

    /// An access made `after` thousandths into the operation, `nth` of its instruction. Gives
    /// what it waited, in thousandths. The data side is told the whole cycles as the time and the
    /// rest as what the core is past them.
    fn access(&mut self, address: u32, bytes: u32, write: bool, after: u64, nth: u32) -> u64 {
        let at = self.time + after;
        let now = at / 1000;
        self.data.0.borrow_mut().bus.set_carry(at % 1000);
        let wait = self.data.access(address, bytes, write, now, nth);
        let end = (now + u64::from(wait)) * 1000 + self.data.0.borrow().bus.carry();
        self.time += end - at;
        self.waited += end - at;
        end - at
    }

    /// Lets `milli` thousandths of a cycle pass with nothing asked of the memory.
    fn pass(&mut self, milli: u64) {
        self.time += milli;
    }

    /// Reads the block in, as the program does before a kernel that writes.
    fn read_in(&mut self) {
        for address in self.block.clone().step_by(32) {
            self.access(address, 4, false, 0, 0);
        }
    }

    /// `turns` turns of `kernel`, with an operation costing `pace` thousandths of a cycle.
    fn turns(&mut self, kernel: &Kernel, turns: u32, pace: u64) {
        for _ in 0..turns {
            for op in 0..kernel.ops {
                let first = self.at + op * kernel.step;
                let mut overlap = 0;
                for word in 0..kernel.words {
                    let after = pace * u64::from(word) / u64::from(kernel.words);
                    let address = first + word * kernel.bytes;
                    let wait = self.access(address, kernel.bytes, kernel.write, after, word);
                    // A chase's next load needs this one's word, which takes a hit's time to
                    // be used. That time passes while a miss is waited for.
                    if kernel.chases {
                        overlap = wait.min(1000 * u64::from(HIT_DELAY));
                    }
                }
                self.time += pace - overlap;
            }
            self.at += kernel.advance;
            if self.at >= self.block.end {
                self.at = self.block.start;
            }
        }
    }
}

/// The pace of an operation of `name`, of the board's two runs on the DTCM.
fn pace(name: &str) -> f64 {
    let row = DTCM.iter().find(|row| row.0 == name).expect("a DTCM row");
    (row.1[0] + row.1[1]) / 2.0
}

/// The cycles an operation that the model gives in `run`: a walk of the block to settle, and then
/// some more that are counted.
fn modelled(mut run: Run, name: &str, size: u32, stride: u32) -> f64 {
    let kernel = kernel(name, stride);
    let walk = (size / kernel.advance).max(1);
    let pace = (pace(name) * 1000.0).round() as u64;
    // the chase's state changes slowly, so it is counted over as long as the program runs it
    let (settle, count) = if name == "chase" {
        (16 * walk, 16 * walk)
    } else {
        (walk, walk)
    };
    run.turns(&kernel, settle, pace);
    let start = run.time;
    run.turns(&kernel, count, pace);
    (run.time - start) as f64 / 1000.0 / f64::from(count * kernel.ops)
}

/// Whether `model` is within 10% of the board's two runs, after printing the row.
fn within(row: &(Place, &str, u32, u32, [f64; 2]), model: f64, source: bool) -> bool {
    let &(memory, name, size, stride, board) = row;
    let (low, high) = (board[0].min(board[1]), board[0].max(board[1]));
    let within = model >= low * 0.9 && model <= high * 1.1;
    println!(
        "{memory:?},{name},{size},{stride}: board {:.2} {:.2} model {model:.2} {} {}",
        board[0],
        board[1],
        if source { "source" } else { "check" },
        if within { "ok" } else { "OUT" }
    );
    within
}

#[test]
fn fed_at_the_boards_pace_the_model_takes_what_the_board_took() {
    let mut out = Vec::new();
    for row in BOARD {
        let &(memory, name, size, stride, _) = row;
        let model = modelled(Run::new(memory, size), name, size, stride);
        if !within(row, model, SOURCES.contains(&(memory, name, size, stride))) {
            out.push((memory, name, size, stride));
        }
    }
    assert_eq!(out, OUT);
}

#[test]
fn beside_the_display_the_model_takes_what_the_board_took() {
    let mut out = Vec::new();
    for row in BOARD_8_12 {
        let &(memory, name, size, stride, _) = row;
        let sum: f64 = PLACES
            .iter()
            .map(|&line| modelled(Run::shown(memory, size, line), name, size, stride))
            .sum();
        if !within(row, sum / PLACES.len() as f64, false) {
            out.push((memory, name, size, stride));
        }
    }
    assert_eq!(out, OUT_8_12);
}

/// A block of up to 4 KB of cached memory is all in the cache once it has been read.
#[test]
fn a_small_block_of_cached_memory_costs_nothing_once_it_is_in() {
    for memory in [Array, Page, Flash, Sram] {
        for name in [
            "chase", "ldrb", "ldrh", "ldr", "ldrd", "ldm8", "vldr64", "strb", "strh", "str",
            "strd", "stm8", "vstr64", "str_line",
        ] {
            let stride = if name == "chase" { 32 } else { 0 };
            let kernel = kernel(name, stride);
            if kernel.write && matches!(memory, Flash) {
                continue;
            }
            let mut run = Run::new(memory, 4096);
            run.read_in();
            run.pass(1_000_000_000);
            let turns = 4096 / kernel.advance;
            run.turns(&kernel, turns, 1000);
            let start = run.time;
            run.turns(&kernel, turns, 1000);
            let nothing_waited = 1000 * u64::from(turns * kernel.ops);
            assert_eq!(run.time - start, nothing_waited, "{memory:?} {name}");
        }
    }
}

// A store to a line that the cache holds waits for nothing, from the first one on: the stores of
// tm_mem's blocks of 4 KB, fed at the board's pace for the eight passes of its longer run.
//
// The board is near this but not on it. Its 4096 `str` take 5159 cycles, the DTCM's figure, and
// its `strb` and `strh` take less than on the DTCM. Its `strd`, `stm8` and `vstr64` take up to a
// sixth longer than on the DTCM, and its `str_line` twice as long: why is not known.
#[test]
fn stores_to_a_block_that_is_held_wait_for_nothing() {
    for memory in [Array, Page] {
        for name in ["strb", "strh", "str", "strd", "stm8", "vstr64", "str_line"] {
            let kernel = kernel(name, 0);
            let pace = (pace(name) * 1000.0).round() as u64;
            let mut run = Run::new(memory, 4096);
            run.read_in();
            // long enough after for the reads to be done with
            run.pass(1_000_000_000);
            let waited = run.waited;
            run.turns(&kernel, 8 * 4096 / kernel.advance, pace);
            assert_eq!(run.waited - waited, 0, "{memory:?} {name}");
        }
    }
}

#[test]
fn the_feeding_counts_a_fraction_of_the_pace_once() {
    let mut run = Run::new(Flash, 4096);
    run.pass(1_500);
    run.access(Flash.base(), 4, false, 0, 0);
    // asked for at 1.5, and the flash's first part comes 13.4 after that
    assert_eq!(run.time, 14_900);
}
