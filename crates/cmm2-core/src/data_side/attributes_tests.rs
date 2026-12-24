use super::*;

const RC6_REGIONS: [(u32, u32); 16] = [
    (0xD040_0000, 0x1303_002B),
    (0xD000_0000, 0x1303_0025),
    (0xD008_0000, 0x1303_0025),
    (0xD010_0000, 0x1303_0025),
    (0xD018_0000, 0x1303_0025),
    (0xD020_0000, 0x1303_0025),
    (0xD028_0000, 0x1303_0025),
    (0xD030_0000, 0x1303_0027),
    (0xD180_0000, 0x0303_002D),
    (0xD070_0000, 0x0303_0025),
    (0x3800_0000, 0x130B_001F),
    (0x3004_0000, 0x130B_001D),
    (0x2400_0000, 0x1307_0025),
    (0xD080_0000, 0x1303_002D),
    (0xD100_0000, 0x1303_002D),
    (0xD178_0000, 0x0303_0025),
];

const WT: Memory = Memory::Cached {
    write_back: false,
    write_allocate: false,
};
const WB: Memory = Memory::Cached {
    write_back: true,
    write_allocate: false,
};
const WBWA: Memory = Memory::Cached {
    write_back: true,
    write_allocate: true,
};

/// Writes region `n` the way the firmware does, with the number in RNR.
fn region(mpu: &mut Mpu, n: u32, base: u32, rasr: u32) {
    mpu.write(MPU_RNR, n);
    mpu.write(MPU_RBAR, base);
    mpu.write(MPU_RASR, rasr);
}

/// RASR for a region of `2^(size + 1)` bytes with TEX, S, C and B.
fn rasr(size: u32, tex: u32, s: u32, c: u32, b: u32) -> u32 {
    tex << 19 | s << 18 | c << 17 | b << 16 | size << 1 | 1
}

fn rc6() -> Mpu {
    let mut mpu = Mpu::new();
    for (n, &(base, attributes)) in RC6_REGIONS.iter().enumerate() {
        region(&mut mpu, n as u32, base, attributes);
    }
    mpu.write(MPU_CTRL, 5);
    mpu
}

#[test]
fn with_no_region_the_default_memory_map_holds() {
    let mut mpu = Mpu::new();
    for (address, memory) in [
        (0x0000_0000, WT),
        (0x0800_0000, WT),
        (0x1FFF_FFFF, WT),
        (0x2000_0000, WBWA),
        (0x3000_0000, WBWA),
        (0x4000_0000, Memory::Device),
        (0x6000_0000, WBWA),
        (0x8000_0000, WT),
        (0xA000_0000, Memory::Device),
        (0xD000_0000, Memory::Device),
        (0xE000_ED00, Memory::Device),
        (0xFFFF_FFFF, Memory::Device),
    ] {
        assert_eq!(mpu.memory(address), memory, "{address:#010x}");
    }
}

#[test]
fn the_firmwares_table_says_what_is_cached() {
    let mut mpu = rc6();
    // SDRAM: write-back, no write-allocate
    assert_eq!(mpu.memory(0xD000_0000), WB);
    assert_eq!(mpu.memory(0xD173_E700), WB);
    // the AXI RAM is shared, so it is not cached
    assert_eq!(mpu.memory(0x2400_0000), Memory::NonCacheable);
    assert_eq!(mpu.memory(0x2407_FFFF), Memory::NonCacheable);
    assert_eq!(mpu.memory(0x2408_0000), WBWA);
    // SRAM1 and 2 have no region: the default map
    assert_eq!(mpu.memory(0x3000_0000), WBWA);
    assert_eq!(mpu.memory(0x3004_0000), WBWA);
    assert_eq!(mpu.memory(0x0800_0000), WT);
}

#[test]
fn a_disabled_mpu_leaves_the_default_map() {
    let mut mpu = rc6();
    mpu.write(MPU_CTRL, 4);
    assert_eq!(mpu.memory(0xD000_0000), Memory::Device);
}

#[test]
fn tex_c_b_and_s_make_the_memory_type() {
    let cases = [
        ((0, 0, 0, 0), Memory::Device),
        ((0, 0, 0, 1), Memory::Device),
        ((0, 0, 1, 0), WT),
        ((0, 0, 1, 1), WB),
        ((1, 0, 0, 0), Memory::NonCacheable),
        ((1, 0, 1, 1), WBWA),
        ((2, 0, 0, 0), Memory::Device),
        // cached memory given by 1BB AA: the data cache takes the inner policy, AA
        ((4, 0, 0, 0), Memory::NonCacheable),
        ((4, 0, 0, 1), WBWA),
        ((4, 0, 1, 0), WT),
        ((4, 0, 1, 1), WB),
        // shared Normal memory is not cached
        ((0, 1, 1, 1), Memory::NonCacheable),
        ((1, 1, 1, 1), Memory::NonCacheable),
        ((0, 1, 1, 0), Memory::NonCacheable),
    ];
    for ((tex, s, c, b), memory) in cases {
        let mut mpu = Mpu::new();
        region(&mut mpu, 0, 0x2000_0000, rasr(19, tex, s, c, b));
        mpu.write(MPU_CTRL, 1);
        assert_eq!(
            mpu.memory(0x2000_0000),
            memory,
            "TEX {tex} S {s} C {c} B {b}"
        );
    }
}

#[test]
fn a_region_covers_its_size_and_the_highest_number_wins() {
    let mut mpu = Mpu::new();
    region(&mut mpu, 1, 0xD000_0000, rasr(19, 0, 0, 1, 1)); // 1 MB, WB
    region(&mut mpu, 5, 0xD004_0000, rasr(17, 1, 0, 1, 1)); // 256 KB, WBWA
    mpu.write(MPU_CTRL, 5);
    assert_eq!(mpu.memory(0xD003_FFFF), WB);
    assert_eq!(mpu.memory(0xD004_0000), WBWA);
    assert_eq!(mpu.memory(0xD007_FFFF), WBWA);
    assert_eq!(mpu.memory(0xD008_0000), WB);
    assert_eq!(mpu.memory(0xD010_0000), Memory::Device);
}

#[test]
fn a_base_below_the_size_is_cut_to_it() {
    let mut mpu = Mpu::new();
    region(&mut mpu, 0, 0xD004_0000, rasr(19, 0, 0, 1, 1));
    mpu.write(MPU_CTRL, 1);
    assert_eq!(mpu.memory(0xD000_0000), WB);
}

#[test]
fn a_disabled_subregion_falls_through() {
    let mut mpu = Mpu::new();
    region(
        &mut mpu,
        0,
        0x2000_0000,
        rasr(9, 0, 0, 1, 0) | 0b0000_0010 << 8,
    ); // 1 KB, WT
    mpu.write(MPU_CTRL, 1);
    assert_eq!(mpu.memory(0x2000_007F), WT);
    assert_eq!(mpu.memory(0x2000_0080), WBWA);
    assert_eq!(mpu.memory(0x2000_00FF), WBWA);
    assert_eq!(mpu.memory(0x2000_0100), WT);
}

#[test]
fn a_change_of_the_table_is_seen_at_once() {
    let mut mpu = rc6();
    assert_eq!(mpu.memory(0xD000_0000), WB);
    region(&mut mpu, 1, 0xD000_0000, 0x1307_0025);
    assert_eq!(mpu.memory(0xD000_0000), Memory::NonCacheable);
    region(&mut mpu, 1, 0xD000_0000, 0);
    assert_eq!(mpu.memory(0xD000_0000), Memory::Device);
}

#[test]
fn the_registers_read_back_as_the_board_has_them() {
    let mut mpu = rc6();
    assert_eq!(mpu.read(MPU_TYPE), Some(0x1000));
    mpu.write(MPU_RNR, 14);
    assert_eq!(mpu.read(MPU_RNR), Some(14));
    // the low bits of RBAR give the region
    assert_eq!(mpu.read(MPU_RBAR), Some(0xD100_000E));
    assert_eq!(mpu.read(MPU_RASR), Some(0x1303_002D));
    mpu.write(MPU_RNR, 3);
    assert_eq!(mpu.read(MPU_RBAR), Some(0xD010_0003));
    assert_eq!(mpu.read(MPU_CTRL), Some(5));
}

#[test]
fn rbar_with_valid_picks_the_region_and_the_aliases_are_the_same_registers() {
    let mut mpu = Mpu::new();
    mpu.write(MPU_RBAR, 0xD000_0000 | 1 << 4 | 6);
    assert_eq!(mpu.read(MPU_RNR), Some(6));
    mpu.write(MPU_RASR, rasr(19, 0, 0, 1, 1));
    mpu.write(MPU_CTRL, 1);
    assert_eq!(mpu.memory(0xD000_0000), WB);
    for alias in 1..=3 {
        assert_eq!(mpu.read(MPU_RBAR + 8 * alias), Some(0xD000_0006));
        assert_eq!(mpu.read(MPU_RASR + 8 * alias), mpu.read(MPU_RASR));
    }
    mpu.write(MPU_RBAR + 16, 0xD010_0000 | 1 << 4 | 7);
    mpu.write(MPU_RASR + 16, rasr(19, 1, 0, 1, 1));
    assert_eq!(mpu.memory(0xD010_0000), WBWA);
}

#[test]
fn a_reset_clears_the_table() {
    let mut mpu = rc6();
    mpu.reset();
    assert_eq!(mpu.memory(0xD000_0000), Memory::Device);
    assert_eq!(mpu.read(MPU_CTRL), Some(0));
    assert_eq!(mpu.read(MPU_RASR), Some(0));
}

#[test]
fn an_address_outside_the_registers_is_not_one() {
    assert_eq!(Mpu::new().read(0xE000_EDC0), None);
}

#[test]
fn a_region_under_256_bytes_has_no_subregions() {
    let mut mpu = Mpu::new();
    // 128 bytes, WT, with every subregion marked off
    region(&mut mpu, 0, 0x2000_0000, rasr(6, 0, 0, 1, 0) | 0xFF << 8);
    mpu.write(MPU_CTRL, 1);
    assert_eq!(mpu.memory(0x2000_0000), WT);
}

#[test]
fn a_region_of_a_reserved_size_is_not_there() {
    let mut mpu = Mpu::new();
    // 16 bytes
    region(&mut mpu, 0, 0x2000_0000, rasr(3, 0, 0, 1, 0));
    mpu.write(MPU_CTRL, 1);
    assert_eq!(mpu.memory(0x2000_0000), WBWA);
}

#[test]
fn a_table_that_shrinks_is_looked_up_from_its_start() {
    let mut mpu = rc6();
    // the last piece of the long table, which the short one does not have
    assert_eq!(mpu.memory(0xFFFF_FFFF), Memory::Device);
    mpu.write(MPU_CTRL, 0);
    for n in 0..16 {
        region(&mut mpu, n, 0, 0);
    }
    assert_eq!(mpu.memory(0xFFFF_FFFF), Memory::Device);
}
