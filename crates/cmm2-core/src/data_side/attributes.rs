//! What the protection table says of an address, or, with no region, the default memory map
//! (ARMv7-M ARM B3.1 and B3.5). The table is what the firmware writes; no access ever faults
//! here.

pub(super) const MPU_TYPE: u32 = 0xE000_ED90;
pub(super) const MPU_CTRL: u32 = 0xE000_ED94;
pub(super) const MPU_RNR: u32 = 0xE000_ED98;
pub(super) const MPU_RBAR: u32 = 0xE000_ED9C;
pub(super) const MPU_RASR: u32 = 0xE000_EDA0;
/// The last of the three aliases of RBAR and RASR, RASR_A3.
pub(super) const MPU_LAST: u32 = MPU_RASR + 3 * 8;

const REGIONS: usize = 16;
/// The MPU type register of the board: 16 data regions.
const TYPE_VALUE: u32 = (REGIONS as u32) << 8;

/// How the data cache treats a byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Memory {
    /// Normal memory that is cached.
    Cached {
        write_back: bool,
        write_allocate: bool,
    },
    /// Normal memory that is not cached. Shared Normal memory is: the Cortex-M7 does not cache
    /// it unless CACR.SIWT is set, and the board costs the same for a small and a large block of
    /// it.
    NonCacheable,
    /// Device or strongly-ordered memory.
    Device,
}

const WRITE_THROUGH: Memory = Memory::Cached {
    write_back: false,
    write_allocate: false,
};
const WRITE_BACK: Memory = Memory::Cached {
    write_back: true,
    write_allocate: false,
};
const WRITE_BACK_ALLOCATE: Memory = Memory::Cached {
    write_back: true,
    write_allocate: true,
};

/// The default memory map (table B3-1), each region from its first address.
const DEFAULT_MAP: [(u32, Memory); 7] = [
    (0x0000_0000, WRITE_THROUGH),       // Code
    (0x2000_0000, WRITE_BACK_ALLOCATE), // SRAM
    (0x4000_0000, Memory::Device),      // Peripheral
    (0x6000_0000, WRITE_BACK_ALLOCATE), // RAM
    (0x8000_0000, WRITE_THROUGH),       // RAM
    (0xA000_0000, Memory::Device),      // Device
    (0xE000_0000, Memory::Device),      // System
];

/// A run of addresses that the table treats alike.
#[derive(Clone, Copy)]
struct Span {
    start: u32,
    memory: Memory,
}

pub(super) struct Mpu {
    ctrl: u32,
    rnr: u32,
    /// RBAR and RASR of each region, as written.
    regions: [(u32, u32); REGIONS],
    /// The address space in order of address, rebuilt after a change.
    spans: Vec<Span>,
    /// The span the last look-up fell in.
    last: usize,
}

impl Mpu {
    pub(super) fn new() -> Mpu {
        let mut mpu = Mpu {
            ctrl: 0,
            rnr: 0,
            regions: [(0, 0); REGIONS],
            spans: Vec::new(),
            last: 0,
        };
        mpu.rebuild();
        mpu
    }

    pub(super) fn reset(&mut self) {
        *self = Mpu::new();
    }

    pub(super) fn write(&mut self, address: u32, value: u32) {
        match address {
            MPU_CTRL => self.ctrl = value & 7,
            MPU_RNR => self.rnr = value % REGIONS as u32,
            MPU_RBAR..=MPU_LAST => {
                if (address - MPU_RBAR).is_multiple_of(8) {
                    // VALID: the region in the value becomes the current one
                    if value & 0x10 != 0 {
                        self.rnr = value & 0xF;
                    }
                    self.regions[self.rnr as usize].0 = value & !0x1F;
                } else {
                    self.regions[self.rnr as usize].1 = value;
                }
            }
            _ => return,
        }
        self.rebuild();
    }

    /// The register at `address`, if it is one of the MPU's.
    pub(super) fn read(&self, address: u32) -> Option<u32> {
        let (rbar, rasr) = self.regions[self.rnr as usize];
        match address {
            MPU_TYPE => Some(TYPE_VALUE),
            MPU_CTRL => Some(self.ctrl),
            MPU_RNR => Some(self.rnr),
            MPU_RBAR..=MPU_LAST if (address - MPU_RBAR).is_multiple_of(8) => Some(rbar | self.rnr),
            MPU_RBAR..=MPU_LAST => Some(rasr),
            _ => None,
        }
    }

    pub(super) fn memory(&mut self, address: u32) -> Memory {
        let span = self.spans[self.last];
        let end = self.spans.get(self.last + 1).map(|next| next.start);
        if address < span.start || end.is_some_and(|end| address >= end) {
            self.last = self.spans.partition_point(|s| s.start <= address) - 1;
        }
        self.spans[self.last].memory
    }

    /// Cuts the address space where the treatment can change and works out each piece.
    fn rebuild(&mut self) {
        let mut edges: Vec<u32> = DEFAULT_MAP.iter().map(|&(start, _)| start).collect();
        for &(rbar, rasr) in &self.regions {
            let Some((base, size)) = extent(rbar, rasr) else {
                continue;
            };
            // the region's ends and the edges of its eight subregions
            let step = if rasr >> 8 & 0xFF == 0 {
                size
            } else {
                size / 8
            };
            let mut edge = base;
            while edge <= base + size && edge <= u64::from(u32::MAX) {
                edges.push(edge as u32);
                edge += step;
            }
        }
        edges.sort_unstable();
        edges.dedup();
        self.spans = edges
            .into_iter()
            .map(|start| Span {
                start,
                memory: self.work_out(start),
            })
            .collect();
        self.last = 0;
    }

    fn work_out(&self, address: u32) -> Memory {
        if self.ctrl & 1 != 0 {
            // the highest region number that holds the address wins
            for &(rbar, rasr) in self.regions.iter().rev() {
                let Some((base, size)) = extent(rbar, rasr) else {
                    continue;
                };
                let offset = u64::from(address).wrapping_sub(base);
                if offset >= size {
                    continue;
                }
                let disabled = size >= 256 && rasr >> 8 >> (offset * 8 / size) & 1 != 0;
                if !disabled {
                    return decode(rasr);
                }
            }
        }
        DEFAULT_MAP
            .iter()
            .rev()
            .find(|&&(start, _)| start <= address)
            .map_or(Memory::Device, |&(_, memory)| memory)
    }
}

/// The base and size of an enabled region. The base is cut to the size.
fn extent(rbar: u32, rasr: u32) -> Option<(u64, u64)> {
    let size_field = rasr >> 1 & 0x1F;
    // sizes below 32 bytes are reserved
    if rasr & 1 == 0 || size_field < 4 {
        return None;
    }
    let size = 2u64 << size_field;
    Some((u64::from(rbar) & !(size - 1), size))
}

/// TEX, S, C and B (tables B3-13 and B3-14). The data cache takes the inner policy of the
/// 1BB AA encodings. A reserved encoding is taken as not cached.
fn decode(rasr: u32) -> Memory {
    let tex = rasr >> 19 & 7;
    let shared = rasr >> 18 & 1 != 0;
    let cb = rasr >> 16 & 3;
    let normal = match (tex, cb) {
        (0, 0b00 | 0b01) | (2, 0b00) => return Memory::Device,
        (0, 0b10) => WRITE_THROUGH,
        (0, 0b11) => WRITE_BACK,
        (1, 0b11) => WRITE_BACK_ALLOCATE,
        (4..=7, 0b01) => WRITE_BACK_ALLOCATE,
        (4..=7, 0b10) => WRITE_THROUGH,
        (4..=7, 0b11) => WRITE_BACK,
        _ => Memory::NonCacheable,
    };
    if shared { Memory::NonCacheable } else { normal }
}

#[cfg(test)]
#[path = "attributes_tests.rs"]
mod tests;
