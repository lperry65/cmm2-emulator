//! The display's bursts, in order of time, from what the LTDC says it reads.
//!
//! RM0433 32.2 gives only the size of each layer's FIFO, 64 double-words, and of the burst that
//! fills it, 16, which is 128 bytes. The manual does not say the rest, and these are choices: a
//! layer asks again as soon as a burst fits, which is each time 128 bytes have been shown, in the
//! lines of its window; both layers ask at the same moment, and layer 1 goes first then; and when
//! the core waits too, its turn is one access. The last burst of a line is what is left of the
//! line's bytes.
//!
//! What is left out: the FIFO reads ahead of the picture by what it holds, where a burst here
//! reads what has just been shown, which can differ in the row it opens; and the four bursts
//! that fill a FIFO before a frame.

#[cfg(test)]
use std::cell::Cell;
use std::fmt;
#[cfg(test)]
use std::rc::Rc;

use super::costs::MILLI;
use super::{DataSide, Target};
use crate::ltdc::{LayerReads, Reads};

/// The bytes of a burst.
pub(super) const BURST: u32 = 128;

/// A burst: when it is asked for, in thousandths of a core cycle, and what it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Burst {
    pub(super) at: u64,
    pub(super) address: u32,
    pub(super) bytes: u32,
    layer: usize,
    /// The pixel of the frame that it is asked for at.
    pixel: u64,
}

/// What the LTDC holds to tell the data side what it reads. Clones share it.
#[derive(Clone, Default)]
pub(crate) struct DisplayReads {
    /// `None` for a controller that no data side follows, as in its own tests.
    data: Option<DataSide>,
    #[cfg(test)]
    last: Rc<Cell<Reads>>,
}

impl DisplayReads {
    pub(super) fn to(data: DataSide) -> DisplayReads {
        DisplayReads {
            data: Some(data),
            #[cfg(test)]
            last: Rc::default(),
        }
    }

    /// Tells what is read from the core's cycle now on. To be told again changes nothing.
    pub(crate) fn tell(&self, reads: Reads) {
        #[cfg(test)]
        self.last.set(reads);
        if let Some(data) = &self.data {
            data.display_changed(reads);
        }
    }

    /// What was told last.
    #[cfg(test)]
    pub(crate) fn last(&self) -> Reads {
        self.last.get()
    }
}

impl fmt::Debug for DisplayReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DisplayReads")
    }
}

#[derive(Default)]
pub(super) struct Bursts {
    /// What was told last.
    told: Reads,
    /// What is read, the layers that are not in the SDRAM left out.
    reads: Reads,
    /// For each layer, the pixel up to which its bursts are done.
    done: [u64; 2],
    /// The earliest burst that is not done.
    next: Option<Burst>,
}

impl Bursts {
    /// What was told last: nothing since a reset.
    pub(super) fn told(&self) -> Reads {
        self.told
    }

    /// Reads `reads` from time `at` on.
    pub(super) fn change(&mut self, reads: Reads, at: u64) {
        let ran = self.reads.running.is_some();
        self.told = reads;
        self.reads = reads;
        for layer in &mut self.reads.layers {
            *layer = layer
                .filter(|l| Target::of(l.base) == Some(Target::Sdram))
                .map(|l| LayerReads {
                    bottom: l.bottom.min(reads.height),
                    ..l
                })
                .filter(|l| l.top < l.bottom);
        }
        let now = self.reads.running.map_or(0, |r| r.pixel_at(at / MILLI));
        // The bus can be ahead of the core, and with it the bursts: in a frame that goes on,
        // what is done stays done. A frame that starts, or starts again, counts from where it is.
        self.done = if ran && self.reads.running.is_some() {
            self.done.map(|done| done.max(now))
        } else {
            [now; 2]
        };
        self.find_next();
    }

    pub(super) fn next(&self) -> Option<Burst> {
        self.next
    }

    /// The next burst is done.
    pub(super) fn take(&mut self) {
        if let Some(burst) = self.next {
            self.done[burst.layer] = burst.pixel;
            self.find_next();
        }
    }

    /// Passes over the bursts long before `time` without looking at each. Each layer keeps its
    /// last two at or before `time`, as what the last costs depends on the row the one before
    /// left open. The kept ones leave the memory busy as long (exactly so only if bursts do not
    /// queue), and the same row open in a bank that they read; a bank that only passed-over ones
    /// would have read keeps the row it had.
    pub(super) fn skip_to(&mut self, time: u64) {
        if self.next.is_none_or(|burst| burst.at > time) {
            return;
        }
        let Some(running) = self.reads.running else {
            return;
        };
        let pixel = running.pixel_at(time / MILLI);
        for (layer, done) in self.reads.layers.iter().zip(&mut self.done) {
            let Some(layer) = layer else { continue };
            let kept = last_at(&self.reads, layer, pixel).and_then(|last| {
                last.checked_sub(1)
                    .and_then(|before| last_at(&self.reads, layer, before))
            });
            if let Some(kept) = kept {
                *done = (*done).max(kept - 1);
            }
        }
        self.find_next();
    }

    fn find_next(&mut self) {
        let Some(running) = self.reads.running else {
            self.next = None;
            return;
        };
        // of two asked for at the same pixel, `min_by_key` gives the first: layer 1's
        self.next = self
            .reads
            .layers
            .iter()
            .zip(self.done)
            .enumerate()
            .filter_map(|(number, (layer, done))| {
                let (line, index, pixel) = first_after(&self.reads, layer.as_ref()?, done)?;
                let l = layer.as_ref()?;
                Some(Burst {
                    at: running.cycle_of(pixel) * MILLI,
                    address: l
                        .base
                        .wrapping_add(l.pitch.wrapping_mul((line - l.top) as u32))
                        .wrapping_add(index * BURST),
                    bytes: BURST.min(l.line_bytes - index * BURST),
                    layer: number,
                    pixel,
                })
            })
            .min_by_key(|burst| burst.pixel);
    }
}

/// The pixel of its line at which burst `index` of a line is asked for: when the bytes up to
/// the end of it have been shown.
fn offset(reads: &Reads, layer: &LayerReads, index: u32) -> u64 {
    let shown = layer.line_bytes.min((index + 1) * BURST);
    let pixels = shown.div_ceil(layer.bytes_per_pixel);
    (layer.left + u64::from(pixels)).min(reads.width)
}

/// The layer's first burst after `pixel`: its line of the frame, which of the line's it is,
/// and its pixel.
fn first_after(reads: &Reads, layer: &LayerReads, pixel: u64) -> Option<(u64, u32, u64)> {
    let (width, frame) = (reads.width, reads.width * reads.height);
    let count = layer.line_bytes.div_ceil(BURST);
    if count == 0 {
        return None;
    }
    let mut start = pixel - pixel % frame;
    let (mut line, mut from) = (pixel % frame / width, pixel % width);
    loop {
        if line < layer.top {
            (line, from) = (layer.top, 0);
        }
        if line >= layer.bottom {
            (start, line, from) = (start + frame, layer.top, 0);
        }
        if let Some(index) = (0..count).find(|&i| offset(reads, layer, i) > from) {
            let at = start + line * width + offset(reads, layer, index);
            return Some((line, index, at));
        }
        (line, from) = (line + 1, 0);
    }
}

/// The pixel of the layer's last burst at or before `pixel`, if it has had one.
fn last_at(reads: &Reads, layer: &LayerReads, pixel: u64) -> Option<u64> {
    let (width, frame) = (reads.width, reads.width * reads.height);
    let count = layer.line_bytes.div_ceil(BURST);
    if count == 0 {
        return None;
    }
    let mut start = pixel - pixel % frame;
    let (line, from) = (pixel % frame / width, pixel % width);
    if (layer.top..layer.bottom).contains(&line)
        && let Some(index) = (0..count).rfind(|&i| offset(reads, layer, i) <= from)
    {
        return Some(start + line * width + offset(reads, layer, index));
    }
    // else the last of the line before, which can be the frame before's last
    let before = if line > layer.top {
        line.min(layer.bottom) - 1
    } else {
        start = start.checked_sub(frame)?;
        layer.bottom - 1
    };
    Some(start + before * width + offset(reads, layer, count - 1))
}

#[cfg(test)]
#[path = "display_bursts_tests.rs"]
mod tests;
