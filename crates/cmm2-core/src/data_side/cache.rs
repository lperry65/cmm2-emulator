//! The data cache's tags: 16 KB, 4 ways, 128 sets, lines of 32 bytes, as the board's CCSIDR
//! (0xF00FE019) has it. No data is kept, so the cache can change only time.
//!
//! Which way a full set gives up is not published. It was measured on the board (tm_mem's
//! pointer chase, 22 December 2026): an invalid way goes first, and then the way that one
//! counter, shared by all the sets and stepped by each fill, points at. A counter for each set,
//! a shift register and least-recently-used all miss more often than the board does.
//!
//! So a block that fits can stay stuck. After other traffic, lines that go to few sets can be
//! filled to the same way in each of them, pass after pass, and miss every time until some other
//! fill moves the counter. The board does this too. At a stride of 1024 and 8, 12 and 16 KB the
//! middle run of tm_mem's chase misses nothing, but its slowest run can miss every load. From the
//! array in MODE 1,8 it does at all three sizes, in both runs of the program, and the slowest run
//! of twice the turns then misses 0.65 at 12 KB and 0.74 or 0.75 at 16 KB, about the 2 in 3 and
//! 3 in 4 that one more fill gives this policy. Most rows of the other memories show the same.
//! (The display of MODE 8,12 slows the SDRAM, so no share can be read from its SDRAM rows.)

pub(super) const LINE: u32 = 32;
pub(super) const WAYS: usize = 4;
pub(super) const SETS: usize = 128;

#[derive(Clone, Copy, Default)]
struct Way {
    /// The address of the line held, if it holds one.
    line: Option<u32>,
    dirty: bool,
}

pub(super) struct Cache {
    ways: Box<[[Way; WAYS]; SETS]>,
    /// The fills so far, as far as the way they point at needs.
    fills: usize,
}

impl Cache {
    pub(super) fn new() -> Cache {
        Cache {
            ways: Box::new([[Way::default(); WAYS]; SETS]),
            fills: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Cache::new();
    }

    /// Whether the line of `address` is held. A write marks it dirty.
    pub(super) fn hit(&mut self, address: u32, write: bool) -> bool {
        let found = self.find(address);
        found.map(|way| way.dirty |= write).is_some()
    }

    /// Takes the line of `address`, which is not held, and gives the address of a dirty line it
    /// pushed out.
    pub(super) fn fill(&mut self, address: u32, dirty: bool) -> Option<u32> {
        let set = set_of(address);
        let way = match self.ways[set].iter().position(|way| way.line.is_none()) {
            Some(free) => free,
            None => self.fills % WAYS,
        };
        self.fills = self.fills.wrapping_add(1);
        let old = std::mem::replace(
            &mut self.ways[set][way],
            Way {
                line: Some(address & !(LINE - 1)),
                dirty,
            },
        );
        old.line.filter(|_| old.dirty)
    }

    /// Cleans the line of `address`, and gives it if it was dirty.
    pub(super) fn clean(&mut self, address: u32) -> Option<u32> {
        self.find(address).and_then(Way::clean)
    }

    pub(super) fn invalidate(&mut self, address: u32) {
        if let Some(way) = self.find(address) {
            *way = Way::default();
        }
    }

    /// The same two by set and way, as DCCSW and DCISW give them.
    pub(super) fn clean_way(&mut self, value: u32) -> Option<u32> {
        self.at(value).clean()
    }

    pub(super) fn invalidate_way(&mut self, value: u32) {
        *self.at(value) = Way::default();
    }

    /// The way that the set/way value names: the way in bits 31 and 30, the set from bit 5.
    fn at(&mut self, value: u32) -> &mut Way {
        &mut self.ways[set_of(value)][(value >> 30) as usize]
    }

    fn find(&mut self, address: u32) -> Option<&mut Way> {
        let line = Some(address & !(LINE - 1));
        self.ways[set_of(address)]
            .iter_mut()
            .find(|way| way.line == line)
    }
}

impl Way {
    fn clean(&mut self) -> Option<u32> {
        let was = std::mem::take(&mut self.dirty);
        self.line.filter(|_| was)
    }
}

fn set_of(address: u32) -> usize {
    (address / LINE) as usize % SETS
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
