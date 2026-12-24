use super::*;

/// The `n`th line that goes to set 3.
fn line(n: u32) -> u32 {
    0xD000_0000 + 3 * LINE + n * SETS as u32 * LINE
}

#[test]
fn a_line_is_there_after_it_is_filled() {
    let mut cache = Cache::new();
    assert!(!cache.hit(line(0), false));
    assert_eq!(cache.fill(line(0), false), None);
    assert!(cache.hit(line(0), false));
    assert!(cache.hit(line(0) + 31, false));
    assert!(!cache.hit(line(0) + 32, false));
}

#[test]
fn a_set_holds_four_lines_and_an_invalid_way_is_filled_first() {
    let mut cache = Cache::new();
    for n in 0..WAYS as u32 {
        assert_eq!(cache.fill(line(n), true), None);
    }
    for n in 0..WAYS as u32 {
        assert!(cache.hit(line(n), false), "{n}");
    }
    // the fifth line pushes one dirty line out, which is to be written back
    let victim = cache.fill(line(4), false).expect("a set of four is full");
    assert!((0..4).map(line).any(|l| l == victim));
    assert!(!cache.hit(victim, false));
    assert!(cache.hit(line(4), false));
}

#[test]
fn a_clean_line_is_replaced_with_nothing_to_write() {
    let mut cache = Cache::new();
    for n in 0..5 {
        assert_eq!(cache.fill(line(n), false), None);
    }
}

#[test]
fn a_write_hit_makes_a_line_dirty() {
    let mut cache = Cache::new();
    cache.fill(line(0), false);
    assert!(cache.hit(line(0), true));
    assert_eq!(cache.clean(line(0)), Some(line(0)));
    assert_eq!(cache.clean(line(0)), None);
}

#[test]
fn the_replacement_repeats_from_reset() {
    let victims = |cache: &mut Cache| {
        (0..64)
            .map(|n| cache.fill(line(n), true))
            .collect::<Vec<_>>()
    };
    let mut cache = Cache::new();
    cache.fill(line(0) + LINE, false);
    cache.reset();
    let first = victims(&mut cache);
    cache.reset();
    assert_eq!(victims(&mut cache), first);
}

#[test]
fn maintenance_by_address_acts_on_that_line_only() {
    let mut cache = Cache::new();
    cache.fill(line(0), true);
    cache.fill(line(1), true);
    cache.invalidate(line(0));
    assert!(!cache.hit(line(0), false));
    assert_eq!(cache.clean(line(1)), Some(line(1)));
    assert!(cache.hit(line(1), false));
}

#[test]
fn maintenance_by_set_and_way_reaches_each_line() {
    let mut cache = Cache::new();
    for n in 0..4 {
        cache.fill(line(n), true);
    }
    let mut cleaned: Vec<u32> = (0..4)
        .filter_map(|way| cache.clean_way(set_way(3, way)))
        .collect();
    cleaned.sort_unstable();
    assert_eq!(cleaned, (0..4).map(line).collect::<Vec<_>>());
    for way in 0..4 {
        cache.invalidate_way(set_way(3, way));
    }
    assert!((0..4).all(|n| !cache.hit(line(n), false)));
}

/// The value DCISW and its kin take (B2.2.7): the way in the top two bits, the set from bit 5.
fn set_way(set: u32, way: u32) -> u32 {
    way << 30 | set << 5
}

#[test]
fn a_reset_empties_it() {
    let mut cache = Cache::new();
    cache.fill(line(0), true);
    cache.reset();
    assert!(!cache.hit(line(0), false));
}

/// Which line a full set gives up depends on every fill, not on the set's own.
#[test]
fn one_counter_stepped_by_each_fill_picks_the_way_in_every_set() {
    let mut cache = Cache::new();
    for n in 0..4 {
        cache.fill(line(n), false);
        cache.hit(line(n), true);
    }
    // the fifth fill: counter 4, way 0
    assert_eq!(cache.fill(line(4), false), Some(line(0)));
    // a fill of another set steps the counter too
    cache.fill(line(0) + LINE, false);
    // counter 6, way 2
    assert_eq!(cache.fill(line(5), false), Some(line(2)));
}

/// The share of loads that miss in a walk round `bytes` of memory at a stride of 1024, from an
/// empty cache, once it has settled.
fn missed_at_stride_1024(bytes: u32) -> (u32, u32) {
    let mut cache = Cache::new();
    let (mut loads, mut misses) = (0, 0);
    for turn in 0..64 {
        for address in (0..bytes).step_by(1024) {
            let hit = cache.hit(address, false);
            if !hit {
                cache.fill(address, false);
            }
            if turn >= 32 {
                loads += 1;
                misses += u32::from(!hit);
            }
        }
    }
    (misses, loads)
}

// The board's chase at this stride misses 0.50, 0.62, 0.81 and 0.95 of its loads at 24, 32, 64
// and 256 KB.
#[test]
fn a_walk_from_an_empty_cache_misses_as_often_as_on_the_board() {
    for (kb, share) in [(24, 0.500), (32, 0.625), (64, 0.8125), (256, 0.953_125)] {
        let (misses, loads) = missed_at_stride_1024(kb * 1024);
        assert_eq!(f64::from(misses) / f64::from(loads), share, "{kb} KB");
    }
}

/// The share of loads that miss in the last of five passes over `lines` lines 1 KB apart.
fn missed_in_a_pass(cache: &mut Cache, lines: u32) -> (u32, u32) {
    let mut misses = 0;
    for _ in 0..5 {
        misses = 0;
        for address in (0..lines).map(|n| 0xD010_0000 + n * 1024) {
            if !cache.hit(address, false) {
                cache.fill(address, false);
                misses += 1;
            }
        }
    }
    (misses, lines)
}

// A block that fits can stay stuck. Lines 1 KB apart go to four sets, 0, 32, 64 and 96, so 12 of
// them are three to a set and 16 four. After a walk of 256 KB every way holds a line and the
// counter stands at way 0. Fills come in turn to the four sets, so line n goes to set n % 4 and,
// the counter having been stepped n times, to way n % 4: every line of a set to the same way,
// each pushing out the one before. The next pass finds the same state, and misses all of them.
//
// One other line filled, into a set the chase does not use, moves the counter on by one, and the
// lines of a set find the next way. The lines that the last passes left in the ways before stay.
// So 12 lines, three to a set, miss all, then 2 in 3, then none; and 16, four to a set, all, 3
// in 4, half, none. The board's chase shows the same: from the array in MODE 1,8 its slowest run
// misses every load at 8, 12 and 16 KB, and its slowest run of twice the turns 0.65 and 0.74 or
// 0.75 of them at 12 and 16 KB.
#[test]
fn a_block_that_fits_misses_every_pass_until_another_fill_moves_the_counter() {
    for (lines, steps) in [(12, &[12, 8, 0, 0][..]), (16, &[16, 12, 8, 0, 0])] {
        let mut cache = Cache::new();
        for address in (0..256 * 1024).step_by(LINE as usize) {
            cache.fill(address, false);
        }
        for (other, &misses) in (0..).zip(steps) {
            assert_eq!(
                missed_in_a_pass(&mut cache, lines),
                (misses, lines),
                "{lines} lines, {other} other fills"
            );
            // set 1
            cache.fill(0xD020_0000 + other * 1024 + LINE, false);
        }
    }
}
