//! What the LTDC reads from memory, and when. The data side takes it from the controller, to
//! let the display have its turns at the SDRAM: the controller tells it of each change
//! (`data_side::DisplayReads`). It changes only when the registers in use or the pixel clock do,
//! so nothing is done for each pixel or line.

use crate::clock::CORE_HZ;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reads {
    /// `None` while the frame does not run.
    pub(crate) running: Option<Running>,
    /// The frame's size in pixels and lines, the blanking included.
    pub(crate) width: u64,
    pub(crate) height: u64,
    /// What each layer that is on reads.
    pub(crate) layers: [Option<LayerReads>; 2],
}

/// A frame that runs: at core cycle `cycle` it was at pixel `pixel`, counted from the start of
/// the frame it was enabled in, and it goes on at `hz` pixels a second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Running {
    pub(crate) cycle: u64,
    pub(crate) pixel: u64,
    pub(crate) hz: u64,
}

impl Running {
    /// The pixel the frame is at, at core cycle `cycle`: the whole ones drawn.
    pub(crate) fn pixel_at(&self, cycle: u64) -> u64 {
        let cycles = cycle.saturating_sub(self.cycle);
        self.pixel + (u128::from(cycles) * u128::from(self.hz) / u128::from(CORE_HZ)) as u64
    }

    /// The first whole cycle at which the frame is at `pixel`.
    pub(crate) fn cycle_of(&self, pixel: u64) -> u64 {
        let pixels = pixel.saturating_sub(self.pixel);
        self.cycle + (u128::from(pixels) * u128::from(CORE_HZ)).div_ceil(u128::from(self.hz)) as u64
    }
}

/// What a layer reads: in which lines of the frame, from which pixel of them, and from where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayerReads {
    /// The first line of the frame that the window has, and one past its last.
    pub(crate) top: u64,
    pub(crate) bottom: u64,
    /// The pixel of a line at which the window starts.
    pub(crate) left: u64,
    pub(crate) bytes_per_pixel: u32,
    /// The address of the first line, the step from one to the next, and the bytes of each.
    pub(crate) base: u32,
    pub(crate) pitch: u32,
    pub(crate) line_bytes: u32,
}
