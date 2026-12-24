use super::*;
use crate::ltdc::{LayerReads, Running};

const SDRAM: u32 = 0xD000_0000;
/// The second layer's page, one of 640 by 480 of 2 bytes after the first.
const PAGE_1: u32 = SDRAM + 614_400;

/// A layer as the firmware sets it up in MODE 8,12: 640 by 480 pixels of 2 bytes, from pixel 144
/// of the lines from 35 on.
fn layer(base: u32) -> LayerReads {
    LayerReads {
        top: 35,
        bottom: 515,
        left: 144,
        bytes_per_pixel: 2,
        base,
        pitch: 1280,
        line_bytes: 1280,
    }
}

/// A frame of 800 by 525 pixels at 24 MHz, so that a pixel is 20 core cycles, a line 16,000 and
/// a frame 8,400,000, enabled at cycle 0.
fn reads(layers: [Option<LayerReads>; 2]) -> Reads {
    Reads {
        running: Some(Running {
            cycle: 0,
            pixel: 0,
            hz: 24_000_000,
        }),
        width: 800,
        height: 525,
        layers,
    }
}

fn bursts(layers: [Option<LayerReads>; 2]) -> Bursts {
    let mut bursts = Bursts::default();
    bursts.change(reads(layers), 0);
    bursts
}

/// The next `n` bursts, each as the cycle it is asked for, its address and its bytes.
fn take(bursts: &mut Bursts, n: usize) -> Vec<(u64, u32, u32)> {
    (0..n)
        .map(|_| {
            let burst = bursts.next().expect("a burst");
            bursts.take();
            (burst.at / 1000, burst.address, burst.bytes)
        })
        .collect()
}

#[test]
fn a_layer_asks_for_a_burst_each_time_it_has_shown_128_bytes() {
    let mut bursts = bursts([Some(layer(SDRAM)), None]);
    let got = take(&mut bursts, 11);
    // the first: 35 lines of 800 pixels, 144 to the window and 64 shown, 28,208 pixels of 20
    // cycles
    assert_eq!(got[0], (564_160, SDRAM, 128));
    // the tenth, when the line's 640 pixels are shown: pixel 28,784
    assert_eq!(got[9], (575_680, SDRAM + 9 * 128, 128));
    // the next line's first, a line of 16,000 cycles after the first
    assert_eq!(got[10], (580_160, SDRAM + 1280, 128));
}

#[test]
fn the_next_frame_starts_again_and_the_blank_has_no_bursts() {
    let mut bursts = bursts([Some(layer(SDRAM)), None]);
    // 480 lines of 10 bursts
    let got = take(&mut bursts, 4801);
    // line 514, the window's last: pixel 514 x 800 + 144 + 640
    assert_eq!(got[4799], (8_239_680, SDRAM + 479 * 1280 + 9 * 128, 128));
    // nothing until line 35 of the next frame, pixel 420,000 + 28,208
    assert_eq!(got[4800], (8_964_160, SDRAM, 128));
}

#[test]
fn the_last_burst_of_a_line_is_what_is_left_of_its_bytes() {
    let mut l = layer(SDRAM);
    l.line_bytes = 300;
    let mut bursts = bursts([Some(l), None]);
    // 128 bytes are 64 pixels, the last 44 bytes 22 more than 128 pixels
    assert_eq!(
        take(&mut bursts, 3),
        [
            (564_160, SDRAM, 128),
            (565_440, SDRAM + 128, 128),
            (565_880, SDRAM + 256, 44)
        ]
    );
}

#[test]
fn an_l8_layer_asks_half_as_often() {
    let mut l = layer(SDRAM);
    (l.bytes_per_pixel, l.pitch, l.line_bytes) = (1, 640, 640);
    let mut bursts = bursts([Some(l), None]);
    // 128 bytes are 128 pixels: pixels 28,272 and 28,400, and five a line
    let got = take(&mut bursts, 6);
    assert_eq!(got[0].0, 565_440);
    assert_eq!(got[1].0, 568_000);
    assert_eq!(got[5], (581_440, SDRAM + 640, 128));
}

#[test]
fn both_layers_ask_at_the_same_moment_and_layer_1_goes_first() {
    let mut bursts = bursts([Some(layer(SDRAM)), Some(layer(PAGE_1))]);
    assert_eq!(
        take(&mut bursts, 4),
        [
            (564_160, SDRAM, 128),
            (564_160, PAGE_1, 128),
            (565_440, SDRAM + 128, 128),
            (565_440, PAGE_1 + 128, 128)
        ]
    );
}

#[test]
fn there_are_none_without_a_frame_or_a_layer_in_the_sdram() {
    let mut off = reads([Some(layer(SDRAM)), None]);
    off.running = None;
    let mut bursts = Bursts::default();
    bursts.change(off, 0);
    assert_eq!(bursts.next(), None);
    // no layer on, and layers in the AXI RAM
    bursts.change(reads([None, None]), 0);
    assert_eq!(bursts.next(), None);
    bursts.change(reads([Some(layer(0x2400_0000)), None]), 0);
    assert_eq!(bursts.next(), None);
}

#[test]
fn a_new_pixel_clock_counts_from_where_the_frame_is() {
    let mut bursts = bursts([Some(layer(SDRAM)), None]);
    take(&mut bursts, 1);
    // at cycle 564,160 the frame is at pixel 28,208, and goes on at 10 cycles a pixel
    let mut faster = reads([Some(layer(SDRAM)), None]);
    faster.running = Some(Running {
        cycle: 564_160,
        pixel: 28_208,
        hz: 48_000_000,
    });
    bursts.change(faster, 564_160_000);
    assert_eq!(take(&mut bursts, 1), [(564_800, SDRAM + 128, 128)]);
}

#[test]
fn a_change_asks_for_nothing_from_before_it() {
    let mut bursts = bursts([Some(layer(SDRAM)), None]);
    // none of its bursts done by cycle 600,000, at pixel 30,000, the 400th of line 37: the next
    // is at 30,064, the line's fifth
    bursts.change(reads([Some(layer(SDRAM)), None]), 600_000_000);
    assert_eq!(
        take(&mut bursts, 1),
        [(601_280, SDRAM + 2 * 1280 + 4 * 128, 128)]
    );
}

#[test]
fn a_long_time_without_a_look_goes_straight_to_the_last_bursts() {
    let mut bursts = bursts([Some(layer(SDRAM)), Some(layer(PAGE_1))]);
    // a million frames on, in the blank after line 514: the last two of each layer are still to
    // be done, as each closed a row and its cost is by the one before
    let frames = 1_000_000;
    let end = frames * 8_400_000 + 8_239_680;
    bursts.skip_to((end + 100_000) * 1000);
    let last = 479 * 1280 + 9 * 128;
    assert_eq!(
        take(&mut bursts, 4),
        [
            (end - 1280, SDRAM + last - 128, 128),
            (end - 1280, PAGE_1 + last - 128, 128),
            (end, SDRAM + last, 128),
            (end, PAGE_1 + last, 128)
        ]
    );
    assert_eq!(
        take(&mut bursts, 1)[0].0,
        (frames + 1) * 8_400_000 + 564_160
    );
}

#[test]
fn a_frame_smaller_than_the_window_has_no_burst_past_its_end() {
    let mut small = reads([Some(layer(SDRAM)), None]);
    // 36 lines: only line 35 of the window is in it, and the next is the next frame's
    small.height = 36;
    let mut bursts = Bursts::default();
    bursts.change(small, 0);
    let got = take(&mut bursts, 11);
    assert_eq!(got[10], ((36 * 800 + 28_208) * 20, SDRAM, 128));
}

#[test]
fn a_long_time_without_a_look_can_end_before_a_frames_first_line() {
    let mut bursts = bursts([Some(layer(SDRAM)), None]);
    // the blank at the top of a frame: the last two bursts are the frame before's
    let frames = 1_000_000;
    bursts.skip_to(frames * 8_400_000 * 1000);
    let end = (frames - 1) * 8_400_000 + 8_239_680;
    let last = 479 * 1280 + 9 * 128;
    assert_eq!(
        take(&mut bursts, 2),
        [
            (end - 1280, SDRAM + last - 128, 128),
            (end, SDRAM + last, 128)
        ]
    );
}

#[test]
fn a_burst_past_the_frames_width_is_asked_for_at_the_end_of_the_line() {
    let mut l = layer(SDRAM);
    // 700 pixels from pixel 144 of a line of 800: the eleventh burst ends past the last
    (l.pitch, l.line_bytes) = (1400, 1400);
    let got = take(&mut bursts([Some(l), None]), 12);
    assert_eq!(got[10], (36 * 800 * 20, SDRAM + 1280, 120));
    // and the next line's first is at its own time
    assert_eq!(got[11], ((36 * 800 + 208) * 20, SDRAM + 1400, 128));
}
