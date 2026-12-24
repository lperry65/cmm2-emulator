//! The timing programs of tools/timing, run on the real firmware.
//!
//! The emulator charges each instruction a cost that I can read in its source, so it proves the
//! programs before a board is asked: each figure has to be the one its kernel's instructions add
//! up to, and nothing may be written that a program does not own.

mod common;

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use cmm2_core::{
    CORE_HZ, Console, Cpu, DTCM_BASE, DTCM_SIZE, FLASH_BASE, FLASH_SIZE, Firmware, Irqs, REGIONS,
    Stop, cmm2_memory_with_rng_seed,
};
use common::*;

const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/timing/");

/// The cycles that `zmu_cortex_m` charges, by the kind of instruction (`executor/`). A
/// conditional instruction that is not carried out costs one.
mod cost {
    pub const PLAIN: u64 = 1; // data processing, MUL, UMULL, NOP, and all the floating point
    pub const MLA: u64 = 2;
    pub const UDIV: u64 = 2;
    pub const IT: u64 = 4;
    pub const BRANCH: u64 = 3; // B, taken or with no condition, and BX
    pub const NOT_TAKEN: u64 = 1;
    pub const BL: u64 = 4;
    pub const ACCESS: u64 = 2; // LDR, STR, LDRD, STRD and the narrow ones
    pub const VACCESS: u64 = 1; // VLDR and VSTR
    pub const MULTIPLE: u64 = 1; // LDM, STM, PUSH and POP: this and one for each register
}

/// What a kernel is: its operations a turn, the bytes a turn goes over (0 if it does not walk),
/// and the cycles of two turns, as one kernel does two things in turn.
struct Kernel {
    ops: u64,
    bytes: u64,
    two_turns: u64,
}

/// Works a kernel's cost out from the instructions its name stands for.
fn kernel(name: &str, stride: u64) -> Kernel {
    use cost::*;
    let again = PLAIN + BRANCH; // SUBS, BNE
    let plain = |ops, each| Kernel {
        ops,
        bytes: 0,
        two_turns: 2 * (ops * each + again),
    };
    // SUBS, ITT and its two, and then SUBS, BNE. A copy has a pointer more to put back.
    let walk = |ops, bytes, body| Kernel {
        ops,
        bytes,
        two_turns: 2 * (body + PLAIN + IT + 2 * PLAIN + again),
    };
    let copy = |ops, body| Kernel {
        ops,
        bytes: 64,
        two_turns: 2 * (body + PLAIN + IT + 3 * PLAIN + again),
    };
    let eight = MULTIPLE + 8;
    match name {
        "loop_empty" => Kernel {
            ops: 1,
            bytes: 0,
            two_turns: 2 * again,
        },
        "mla_dep" | "mla_ind" => plain(32, MLA),
        "udiv_small" | "udiv_large" => plain(16, UDIV),
        // All three have a compare a turn.
        "b_taken" | "bcc_taken" | "bcc_not" => {
            let each = if name == "bcc_not" { NOT_TAKEN } else { BRANCH };
            Kernel {
                ops: 16,
                bytes: 0,
                two_turns: 2 * (PLAIN + 16 * each + again),
            }
        }
        "bcc_same" => plain(1, PLAIN + BRANCH),
        // Three EORs and an ANDS, and the branch always taken. bcc_rand has the same operations
        // and bytes, but its branch is not always taken: `cycles` works that out.
        "bcc_rand" | "bcc_rand_same" => plain(1, 4 * PLAIN + BRANCH),
        // Once taken, and once not, which runs the NOP it would have jumped over.
        "bcc_alt" => Kernel {
            ops: 1,
            bytes: 0,
            two_turns: 2 * (PLAIN + again) + BRANCH + NOT_TAKEN + PLAIN,
        },
        "call_ret" => plain(8, BL + BRANCH),
        "it_true" | "it_false" => Kernel {
            ops: 8,
            bytes: 0,
            two_turns: 2 * (PLAIN + 8 * (IT + 2 * PLAIN) + again),
        },
        "ldr_use" | "ldr_nouse" => plain(16, ACCESS + PLAIN),
        "push_pop" => plain(8, 2 * (MULTIPLE + 4)),
        // The chain starts again with a VMOV each turn.
        "vsqrt_f64_dep" | "vsqrt_f32_dep" => Kernel {
            ops: 8,
            bytes: 0,
            two_turns: 2 * (PLAIN + 8 * PLAIN + again),
        },
        "cvt_i32_f64" => plain(8, 4 * PLAIN),
        "line_8k" => plain(2048, PLAIN),
        "line_48k" => plain(12288, PLAIN),
        "loop_chase" => walk(1, 4 * stride, 4 * 2 * PLAIN),
        "chase" => walk(4, 4 * stride, 4 * (ACCESS + 2 * PLAIN)),
        "loop_seq" => walk(1, 64, PLAIN),
        "ldrb" | "strb" => walk(64, 64, 64 * ACCESS + PLAIN),
        "ldrh" | "strh" => walk(32, 64, 32 * ACCESS + PLAIN),
        "ldr" | "str" => walk(16, 64, 16 * ACCESS + PLAIN),
        "ldrd" | "strd" => walk(8, 64, 8 * ACCESS + PLAIN),
        "vldr64" | "vstr64" => walk(8, 64, 8 * VACCESS + PLAIN),
        "ldm8" | "stm8" => walk(2, 64, 2 * eight),
        "str_line" => walk(8, 256, 8 * ACCESS + PLAIN),
        "copy_ldr" => copy(16, 16 * 2 * ACCESS + 2 * PLAIN),
        "copy_ldm" => copy(2, 2 * 2 * eight),
        name if name.starts_with("vdiv") || name.starts_with("vsqrt") => plain(8, PLAIN),
        name if name.starts_with('v') => plain(32, PLAIN),
        "add_dep" | "add_ind" | "add_lsl_dep" | "add_lsl_ind" | "lsl_reg_dep" | "mul_dep"
        | "mul_ind" | "umull_dep" | "umull_ind" => plain(32, PLAIN),
        _ => panic!("no rule for {name}"),
    }
}

/// The cycles that the operations of a figure add up to: what 2N turns of the kernel cost, less
/// what N do.
fn cycles(name: &str, stride: u64, ops: u64) -> u64 {
    if name == "bcc_rand" {
        return random_branch(2 * ops) - random_branch(ops);
    }
    let rule = kernel(name, stride);
    ops / rule.ops * rule.two_turns / 2
}

/// `turns` turns of bcc_rand, which is not the same from one turn to the next: three EORs make the
/// next number of a xorshift, and the branch is taken where its lowest bit is 0. Not taken, it
/// runs the NOP it would have jumped over.
fn random_branch(turns: u64) -> u64 {
    use cost::*;
    let mut x: u32 = 0x2545_F491;
    let mut total = 0;
    for _ in 0..turns {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        let branch = if x & 1 == 0 {
            BRANCH
        } else {
            NOT_TAKEN + PLAIN
        };
        total += 4 * PLAIN + branch + PLAIN + BRANCH;
    }
    total
}

/// What one figure is to be of: what the program has to ask the CSUB for, and to print.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    mode: &'static str,
    kernel: &'static str,
    memory: &'static str,
    size: u64,
    stride: u64,
    passes: u64, // the turns, for a kernel with no size
    before: u64, // 1 to flush the data cache, 2 to read the block in after that
}

impl Row {
    /// The turns of the shorter run.
    fn turns(&self) -> u64 {
        match kernel(self.kernel, self.stride).bytes {
            0 => self.passes,
            bytes => self.size / bytes * self.passes,
        }
    }

    fn writes(&self) -> bool {
        self.kernel.starts_with("st") || self.kernel == "vstr64" || self.kernel.starts_with("copy")
    }

    /// The RESULT line up to the figures, with its mode.
    fn printed(&self) -> String {
        let Row {
            mode,
            kernel: name,
            memory,
            size,
            stride,
            ..
        } = self;
        let ops = self.turns() * kernel(name, *stride).ops;
        format!("{mode} {name},{memory},{size},{stride},{ops}")
    }
}

/// The rows of tm_core: each kernel and its turns.
fn core_rows() -> Vec<Row> {
    let mut rows = Vec::new();
    let mut add = |turns, names: &[&'static str]| {
        rows.extend(names.iter().map(|kernel| Row {
            mode: "1.8",
            kernel,
            memory: "-",
            size: 0,
            stride: 0,
            passes: turns,
            before: 0,
        }));
    };
    add(2000, &["loop_empty"]);
    add(
        500,
        &[
            "add_dep",
            "add_ind",
            "add_lsl_dep",
            "add_lsl_ind",
            "lsl_reg_dep",
        ],
    );
    add(
        400,
        &[
            "mul_dep",
            "mul_ind",
            "mla_dep",
            "mla_ind",
            "umull_dep",
            "umull_ind",
        ],
    );
    add(200, &["udiv_small", "udiv_large"]);
    add(500, &["b_taken", "bcc_taken", "bcc_not"]);
    add(1000, &["bcc_same", "bcc_alt", "bcc_rand", "bcc_rand_same"]);
    add(
        500,
        &["call_ret", "it_true", "it_false", "ldr_use", "ldr_nouse"],
    );
    add(300, &["push_pop"]);
    add(
        200,
        &[
            "vadd_f64_dep",
            "vadd_f64_ind",
            "vmul_f64_dep",
            "vmul_f64_ind",
        ],
    );
    add(200, &["vmla_f64_dep", "vmla_f64_ind"]);
    add(
        150,
        &[
            "vdiv_f64_dep",
            "vdiv_f64_ind",
            "vsqrt_f64_dep",
            "vsqrt_f64_ind",
        ],
    );
    add(
        200,
        &[
            "vadd_f32_dep",
            "vadd_f32_ind",
            "vmul_f32_dep",
            "vmul_f32_ind",
        ],
    );
    add(200, &["vmla_f32_dep", "vmla_f32_ind"]);
    add(
        150,
        &[
            "vdiv_f32_dep",
            "vdiv_f32_ind",
            "vsqrt_f32_dep",
            "vsqrt_f32_ind",
        ],
    );
    add(300, &["cvt_i32_f64"]);
    add(10, &["line_8k"]);
    add(1, &["line_48k"]);
    rows
}

const READS: [&str; 6] = ["ldrb", "ldrh", "ldr", "ldrd", "ldm8", "vldr64"];
const WRITES: [&str; 7] = ["strb", "strh", "str", "strd", "stm8", "vstr64", "str_line"];

/// The rows of tm_mem: both modes, and then the SRAM.
fn mem_rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for (mode, page_0, page_size) in [("1.8", "axi", 480_000), ("8.12", "shown", 614_400)] {
        let mut add = |kernel, memory, size, stride, passes, before| {
            rows.push(Row {
                mode,
                kernel,
                memory,
                size,
                stride,
                passes,
                before,
            });
        };
        add("loop_chase", "-", 1024, 32, 32, 0);
        add("loop_seq", "-", 4096, 0, 4, 0);
        for memory in ["array", "page", page_0] {
            chases(&mut add, memory, 262_144);
            for kernel in READS {
                add(kernel, memory, 4096, 0, 4, 1);
                add(kernel, memory, 65_536, 0, 1, 1);
            }
            for kernel in WRITES {
                add(kernel, memory, 4096, 0, 4, 2);
                add(kernel, memory, 65_536, 0, 1, 1);
            }
        }
        chases(&mut add, "flash", 262_144);
        for kernel in READS {
            add(kernel, "flash", 4096, 0, 4, 1);
            add(kernel, "flash", 65_536, 0, 1, 1);
        }
        chases(&mut add, "dtcm", 1024);
        for kernel in READS {
            add(kernel, "dtcm", 1024, 0, 16, 1);
        }
        for kernel in WRITES {
            add(kernel, "dtcm", 1024, 0, 16, 0);
        }
        for memory in ["array>array", "array>page", "page>array"] {
            add("copy_ldr", memory, 65_536, 0, 1, 1);
            add("copy_ldm", memory, 65_536, 0, 1, 1);
        }
        for memory in ["page", page_0] {
            for kernel in ["strh", "str", "strd", "stm8", "ldr"] {
                add(kernel, memory, page_size, 0, 1, 1);
            }
        }
    }
    let mut add = |kernel, memory, size, stride, passes, before| {
        rows.push(Row {
            mode: "8.12",
            kernel,
            memory,
            size,
            stride,
            passes,
            before,
        });
    };
    chases(&mut add, "sram", 262_144);
    for kernel in READS {
        add(kernel, "sram", 4096, 0, 4, 1);
        add(kernel, "sram", 65_536, 0, 1, 1);
    }
    for kernel in &WRITES[..6] {
        add(kernel, "sram", 256, 0, 32, 2);
    }
    rows
}

/// Every size up to `most` with every stride that gives it at least four loads, in fours.
fn chases(
    add: &mut impl FnMut(&'static str, &'static str, u64, u64, u64, u64),
    memory: &'static str,
    most: u64,
) {
    for size in [1, 4, 8, 12, 16, 24, 32, 64, 256].map(|kb| kb * 1024) {
        for stride in [4, 32, 64, 1024, 4096] {
            let loads = size / stride;
            if size <= most && loads >= 4 && loads.is_multiple_of(4) {
                add("chase", memory, size, stride, (1024 / loads).max(1), 1);
            }
        }
    }
}

/// One RESULT line.
#[derive(Debug)]
struct Figure {
    row: String,
    kernel: String,
    stride: u64,
    ops: u64,
    /// The lowest, the middle and the highest run of N turns, and of 2N.
    once: [u64; 3],
    twice: [u64; 3],
}

impl Figure {
    /// The lowest, middle or highest run of 2N turns less that of N.
    fn of_the_operations(&self, which: usize) -> i64 {
        self.twice[which] as i64 - self.once[which] as i64
    }
}

fn figures(file: &str) -> Vec<Figure> {
    let mut mode = "";
    let mut figures = Vec::new();
    for line in file.lines() {
        if let Some(now) = line.strip_prefix("MODE,") {
            mode = now;
        }
        let Some(result) = line.strip_prefix("RESULT,") else {
            continue;
        };
        let field: Vec<&str> = result.split(',').collect();
        assert_eq!(field.len(), 12, "{line}");
        let number = |i: usize| field[i].parse().unwrap_or_else(|_| panic!("{line}"));
        figures.push(Figure {
            row: format!("{mode} {}", field[1..6].join(",")),
            kernel: field[1].to_string(),
            stride: number(4),
            ops: number(5),
            once: [number(6), number(7), number(8)],
            twice: [number(9), number(10), number(11)],
        });
    }
    figures
}

/// A run of a kernel, as the CSUB timed it: the cycles between its two reads of the cycle
/// counter, how many interrupts were taken in between, and the cycles that went to them.
#[derive(Debug, Clone, Copy)]
struct Run {
    cycles: u64,
    taken: u64,
    away: u64,
}

/// The step that takes an interrupt runs an instruction too, and its cycles are counted with the
/// interrupt's. No instruction between the two reads costs more than this.
const SLACK: u64 = 20;

/// The lines that miss in a figure's difference, the least and the most, as a part of the lines of
/// a run of N turns, for a cached block of 64 KB or more. Such a block is four times the cache or
/// more. A pass over it meets each line once, so it can hit only what the cache held when it
/// began, at most 4 lines of each set's 16 or more: at least 3 lines in 4 miss, at most all. A
/// figure is a run of 2N less a run of N, and the two may find the cache in different states, so
/// their difference has at least 2 x 3/4 - 1 of N's lines and at most 2 - 3/4 of them.
const MISSED: (f64, f64) = (0.5, 1.25);

/// The same for a cached block over 4 KB and under 64 KB, as a part of the most that a run of N
/// turns can wait: the cache may hold any of it or none of it for either run. The run of N turns
/// may miss all through and the run of 2N hit all through, or the run of 2N, twice as long, miss
/// all through and the run of N hit all through.
const MAY_BE_HELD: (i64, i64) = (-1, 2);

/// MODE 8,12's pixel clock, as each firmware sets it.
const RC6_PIXEL_HZ: i64 = 25_212_121;
const B5_PIXEL_HZ: i64 = 31_384_615;

fn pixel_hz(version: &str) -> i64 {
    if version == "7.000056" {
        RC6_PIXEL_HZ
    } else {
        B5_PIXEL_HZ
    }
}

/// What the display of MODE 8,12 can add to what a run waits for the SDRAM, where the run takes
/// `cycles` with no display. It asks for two bursts of 128 bytes, one a layer, each time 64
/// pixels have been shown, which at `pixel_hz` is 1,219 cycles for RC6 and 979 for b5. A burst
/// takes the memory 272 cycles and the change to its row 16, and the core pays 16 for its own row
/// after them: 592 of each such stretch, so a time grows by at most 592 / (stretch - 592) of
/// itself, and two such pairs more at the ends. It can add nothing: a run can fall between two
/// frames, where it meets no burst.
fn display_in(cycles: i64, pixel_hz: i64) -> i64 {
    const PAIR: i64 = 2 * (272 + 16) + 16;
    // the core's cycles while 64 pixels are shown, the part of one rounded up
    let every = (64 * CORE_HZ as i64 + pixel_hz - 1) / pixel_hz;
    cycles * PAIR / (every - PAIR) + 2 * PAIR
}

#[test]
fn the_whole_pages_are_held_to_the_board_where_it_was_measured() {
    // the microseconds in MODE 1,8 and in MODE 8,12 of the set, the copy and the page copy
    let wrong = |version, pages: [[u64; 2]; 3]| {
        let tests = ["memory_set", "memory_copy", "page_copy"];
        let figures: Vec<Figure> = tests
            .iter()
            .zip(pages)
            .flat_map(|(test, [alone, shown])| {
                [("1.8", 480_000, alone), ("8.12", 614_400, shown)].map(|(mode, size, took)| {
                    Figure {
                        row: format!("{mode} {test},-,{size},0,1"),
                        kernel: String::new(),
                        stride: 0,
                        ops: 1,
                        once: [0; 3],
                        twice: [took; 3],
                    }
                })
            })
            .collect();
        let wrong = whole_pages(version, &figures);
        wrong
            .iter()
            .map(|line| line.split(' ').next().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let (rc6, b5) = ("7.000056", "7.000005");
    let none: [&str; 0] = [];
    let copies = ["memory_copy", "page_copy"];
    // what the model takes on each: b5's pixel clock is faster, so the display takes more of it
    let of_rc6 = [[2049, 3850], [7091, 13_814], [7083, 13_805]];
    let of_b5 = [[2051, 4583], [7087, 16_059], [7084, 16_023]];
    assert_eq!(wrong(rc6, of_rc6), none);
    assert_eq!(wrong(b5, of_b5), none);
    assert_eq!(wrong(rc6, of_b5), copies);
    // the board's limits by the byte: 12,163 us over 5,570, and 12,136 over 5,542
    let at = |more: u64| [of_rc6[0], [5570, 12_163 + more], [5542, 12_136 + more]];
    assert_eq!(wrong(rc6, at(0)), none);
    assert_eq!(wrong(rc6, at(1)), copies);
    // the set has the board's longest run for its limit, which again is RC6's alone
    let slow_set = [[2049, 4609], of_rc6[1], of_rc6[2]];
    assert_eq!(wrong(rc6, slow_set), ["memory_set"]);
    assert_eq!(wrong(b5, slow_set), none);
    // with no display a byte takes no longer in MODE 8,12, and nothing is quicker than the bus
    let alone = [[2049, 2620], [7089, 9068], [7083, 9062]];
    let quick = [[1000, 2578], of_rc6[1], of_rc6[2]];
    for version in [rc6, b5] {
        assert_eq!(
            wrong(version, alone),
            ["memory_set", "memory_copy", "page_copy"]
        );
        assert_eq!(wrong(version, quick), ["memory_set"]);
    }
}

#[test]
fn the_display_can_add_the_bursts_that_fit_in_a_figures_time() {
    // 16 stores to a row of 4 KB of the array wait at most 33 each, and the run of N turns is
    // 2,304 cycles without them, so with them the figure is at most 2,832: twice that, 592 of
    // every 627 more, and two pairs
    let mut row = Row {
        mode: "8.12",
        kernel: "str",
        memory: "array",
        size: 4096,
        stride: 0,
        passes: 4,
        before: 2,
    };
    let (least, most) = waits(&row, 16, RC6_PIXEL_HZ);
    row.mode = "1.8";
    let (least_alone, alone) = waits(&row, 16, RC6_PIXEL_HZ);
    let time = cycles("str", 0, 16) as i64 + alone;
    assert_eq!(alone, 528);
    assert_eq!(most - alone, 2 * time * 592 / 627 + 2 * 592);
    // and the run of N turns can have met them where the run of 2N met none
    assert_eq!(least_alone - least, time * 592 / 627 + 2 * 592);
    // b5's pixel clock is faster: 64 pixels are 979 cycles, so 592 of every 387 more
    row.mode = "8.12";
    let (least, most) = waits(&row, 16, B5_PIXEL_HZ);
    assert_eq!(most - alone, 2 * time * 592 / 387 + 2 * 592);
    assert_eq!(least_alone - least, time * 592 / 387 + 2 * 592);
    // nothing where nothing goes to the SDRAM
    row.mode = "8.12";
    row.memory = "flash";
    row.kernel = "ldr";
    assert_eq!(waits(&row, 16, RC6_PIXEL_HZ).1, 0);
}

/// Whether a figure is what the runs, its rule and the memory's waits give. Its six numbers have
/// to be the lowest, the middle and the highest of the runs of N turns, and then of 2N. The lowest
/// of 2N less the lowest of N has to be the rule and the waits: where there is nothing to wait
/// for, the rule to the cycle where neither of the two met an interrupt, and where one did it is
/// off by what the interrupts took. Where there is, the waits lie between `waits`, the least and
/// the most.
fn as_the_rule(figure: &Figure, runs: &[Run], waits: (i64, i64)) -> bool {
    let cycles = cycles(&figure.kernel, figure.stride, figure.ops);
    // The runs are N and 2N in turn. Of two that took as long, the less disturbed comes first.
    let sorted = |first| {
        let mut of_a_length: Vec<Run> = runs.iter().skip(first).step_by(2).copied().collect();
        of_a_length.sort_by_key(|run| (run.cycles, run.away));
        of_a_length
    };
    let (once, twice) = (sorted(0), sorted(1));
    let picked = |runs: &[Run]| [0, runs.len() / 2 - 1, runs.len() - 1].map(|at| runs[at].cycles);
    let over = figure.of_the_operations(0) - cycles as i64;
    let interrupts = twice[0].away as i64 - once[0].away as i64;
    let slack = SLACK * (once[0].taken + twice[0].taken);
    figure.once == picked(&once)
        && figure.twice == picked(&twice)
        && (waits.0 - slack as i64..=waits.1 + slack as i64).contains(&(over - interrupts))
}

#[test]
fn a_figure_is_held_to_its_rule_and_to_what_the_interrupts_took() {
    // 1,000 turns of the empty loop are 4,000 cycles. Sixteen runs of each length: the lowest of N
    // is 4,000 and what one interrupt added to it, the lowest of 2N is `over` more than that, and
    // each of the others is a cycle longer than the one before.
    let runs = |over: u64, once: u64, twice: u64| -> Vec<Run> {
        let run = |cycles, away: u64| Run {
            cycles,
            taken: u64::from(away > 0),
            away,
        };
        (0..16)
            .rev()
            .flat_map(|i| {
                [
                    run(4000 + once + i, once),
                    run(4000 + once + over + i, twice),
                ]
            })
            .collect()
    };
    let figure = |over: u64, once: u64| Figure {
        row: String::new(),
        kernel: "loop_empty".to_string(),
        stride: 0,
        ops: 1000,
        once: [0, 7, 15].map(|i| 4000 + once + i),
        twice: [0, 7, 15].map(|i| 4000 + once + over + i),
    };
    let holds =
        |over, once, twice| as_the_rule(&figure(over, once), &runs(over, once, twice), (0, 0));
    assert!(holds(4000, 0, 0));
    assert!(!holds(4001, 0, 0));
    assert!(holds(3900, 900, 800), "a costlier interrupt in the N run");
    assert!(!holds(3900 + 2 * SLACK + 1, 900, 800));
    for (group, which) in (0..2).flat_map(|group| (0..3).map(move |which| (group, which))) {
        let mut wrong = figure(4000, 0);
        [&mut wrong.once, &mut wrong.twice][group][which] += 1;
        assert!(
            !as_the_rule(&wrong, &runs(4000, 0, 0), (0, 0)),
            "number {which} of group {group} is not the run's"
        );
    }
}

#[test]
fn a_figure_with_memory_to_wait_for_is_held_between_the_least_and_the_most() {
    let runs: Vec<Run> = (0..32)
        .map(|i| Run {
            cycles: 4000 + 4300 * (i % 2),
            taken: 0,
            away: 0,
        })
        .collect();
    // 1,000 turns of the empty loop are 4,000 cycles, and these took 300 more
    let figure = Figure {
        row: String::new(),
        kernel: "loop_empty".to_string(),
        stride: 0,
        ops: 1000,
        once: [4000; 3],
        twice: [8300; 3],
    };
    for (waits, holds) in [
        ((300, 300), true),
        ((200, 400), true),
        ((0, 0), false),
        ((301, 400), false),
        ((0, 299), false),
    ] {
        assert_eq!(as_the_rule(&figure, &runs, waits), holds, "{waits:?}");
    }
}

#[test]
fn a_block_that_the_cache_may_or_may_not_hold_can_cost_either_run_more() {
    let row = |size| Row {
        mode: "1.8",
        kernel: "chase",
        memory: "flash",
        size,
        stride: 32,
        passes: 0,
        before: 0,
    };
    // 1,024 lines a run of N turns, 20 cycles the most for each: 20,480. The run of N turns may
    // have missed every line and the run of 2N none, or the run of 2N, twice as long, every line
    // and the run of N none
    let (least, most) = waits(&row(16_384), 1024, RC6_PIXEL_HZ);
    assert!((least..=most).contains(&30_000), "{least}..={most}");
    assert!(!(least..=most).contains(&40_961), "{least}..={most}");
    assert_eq!((least, most), (-20_480, 40_960));
    // a small block is in the cache for both, and one far too large for both is not
    assert_eq!(waits(&row(1024), 1024, RC6_PIXEL_HZ), (0, 0));
    assert!(waits(&row(65_536), 1024, RC6_PIXEL_HZ).0 > 0);
}

#[test]
fn a_block_of_memory_that_is_not_cached_is_held_the_same_at_every_size() {
    let row = |mode, memory, size| Row {
        mode,
        kernel: "chase",
        memory,
        size,
        stride: 32,
        passes: 0,
        before: 0,
    };
    for size in [4096, 8192, 16_384, 32_768, 65_536] {
        // the AXI RAM's 5 cycles a load, and for the shown SDRAM from a beat to a row and a word
        let held = |mode, memory| waits(&row(mode, memory, size), 1024, RC6_PIXEL_HZ);
        assert_eq!(held("1.8", "axi"), (5_120, 5_120), "{size}");
        // and the display's bursts, for a time of 6,912 cycles by the rule and those 39,936: the
        // run of N turns may have met all that fit in it, the run of 2N all that fit in twice it
        assert_eq!(held("8.12", "shown"), (-41_320, 129_585), "{size}");
    }
}

#[test]
fn a_long_load_stream_may_find_more_in_the_cache_for_one_run_than_for_the_other() {
    let row = |kernel| Row {
        mode: "1.8",
        kernel,
        memory: "flash",
        size: 65_536,
        stride: 0,
        passes: 0,
        before: 0,
    };
    // 2,048 lines a pass, 13 cycles the least and 20 the most for each: what two runs on a board
    // of this emulator's waited, the run of 2N less the run of N
    for (kernel, ops, waited) in [("ldrb", 65_536, 19_886), ("ldm8", 2048, 19_645)] {
        let (least, most) = waits(&row(kernel), ops, RC6_PIXEL_HZ);
        assert!(
            (least..=most).contains(&waited),
            "{kernel} {least}..={most}"
        );
        // half the lines of one pass at the least, and five quarters of them at the most
        assert_eq!((least, most), (1024 * 13, 2560 * 20), "{kernel}");
    }
}

#[test]
fn a_store_on_a_block_that_does_not_fit_cannot_come_free() {
    let row = |kernel, memory, size| Row {
        mode: "1.8",
        kernel,
        memory,
        size,
        stride: 0,
        passes: 0,
        before: 0,
    };
    // eight words to the SDRAM are 64 cycles of the bus, and the rule is a fraction of that
    for memory in ["array", "page"] {
        // half of 32 bytes at 2 cycles a byte, 1,024 times, less 256 for the buffer and the
        // 14,848 of the rule
        assert_eq!(
            waits(&row("stm8", memory, 65_536), 1024, RC6_PIXEL_HZ).0,
            17_664
        );
        assert_eq!(waits(&row("stm8", memory, 4096), 1024, RC6_PIXEL_HZ).0, 0);
    }
    // a byte at a time is slower in the core than on the bus: nothing need be waited
    assert_eq!(
        waits(&row("strb", "array", 65_536), 16_384, RC6_PIXEL_HZ).0,
        0
    );
    assert_eq!(waits(&row("stm8", "dtcm", 65_536), 1024, RC6_PIXEL_HZ).0, 0);
}

/// What the memory can make the operations of a figure wait, the least and the most, in all. The
/// cycles are what the emulator charges beyond its flat cost of each instruction; the flat cost
/// is the rule's.
fn waits(row: &Row, ops: u64, pixel_hz: i64) -> (i64, i64) {
    let (source, destination) = row
        .memory
        .split_once('>')
        .unwrap_or((row.memory, row.memory));
    let copy = row.kernel.starts_with("copy");
    let loads =
        copy || !row.writes() && !row.kernel.ends_with("loop_seq") && row.kernel != "loop_chase";
    let stores = row.writes();
    // the memory the program does not cache: the AXI RAM it shows on, and the shared SDRAM
    let uncached = |memory: &str| memory == "axi" || memory == "shown";
    // the core's own, or a kernel with no block
    let free = |memory: &str| memory == "-" || memory == "dtcm";
    // accesses and bytes of an operation
    let (accesses, bytes) = match row.kernel {
        "chase" => (1, 4),
        "ldrb" | "strb" => (1, 1),
        "ldrh" | "strh" => (1, 2),
        "ldrd" | "strd" | "vldr64" | "vstr64" => (2, 8),
        "ldm8" | "stm8" | "copy_ldm" => (8, 32),
        _ => (1, 4),
    };
    // lines that an operation goes on to
    let lines = match row.kernel {
        "chase" => (row.stride as f64 / 32.0).min(1.0),
        "str_line" => 1.0,
        _ => bytes as f64 / 32.0,
    };
    let (mut least, mut most) = (0.0, 0.0);
    if loads && !free(source) {
        if uncached(source) && row.mode == "1.8" {
            // the AXI RAM's figures of the board, to the word
            let each = match row.kernel {
                "ldrb" => 8.3,
                "ldrh" => 6.3,
                "ldrd" | "vldr64" => 10.0,
                "ldm8" | "copy_ldm" => 13.3,
                _ => 5.0,
            };
            least += each;
            most += each;
        } else if uncached(source) {
            // shared SDRAM: at least a beat each; at most, for each, a row opened (16 cycles)
            // and a word read (22), with the refresh's share
            least += 4.0 * accesses as f64;
            most += 39.0 * accesses as f64;
        } else if row.size > 4096 {
            // What a line missed makes its loads wait, the least (its first part) and the most
            // (all four, or the memory's time if that is longer): SDRAM, the first part 51.9
            // without a row to open, the line 94.7 with one and the way 21.7; flash 13.4 and
            // three parts of 2; SRAM 15.5, and 22.0 and three parts of 4.
            let (first, line) = match source {
                "flash" => (13.0, 20.0),
                "sram" => (15.0, 35.0),
                _ => (51.0, 117.0),
            };
            if row.size >= 65536 {
                least += MISSED.0 * lines * first;
                most += MISSED.1 * lines * line;
            } else {
                most += lines * line;
            }
        }
    }
    let mut floor = 0;
    if stores && !free(destination) {
        // a store waits for nothing until the bus is behind. The most it can is what every store
        // on its own, in a row of its own, takes the SDRAM: 33 cycles a store. A small cached
        // block is not held to 0 here: loads from flash between the read-in and the kernel can
        // push lines of it out, and the SDRAM does not allocate on a write, so stores to those
        // lines go to memory in every pass. The core's own tests hold the exact rule
        most += 33.0 * accesses as f64;
        // The bytes take the bus this long whatever the core does: the SDRAM 2 cycles a byte, the
        // AXI RAM 14.3 for 32. Of a cached block that does not fit, the lines that are held need
        // not be written back (`MISSED`). The store buffer holds four of at most a line.
        if row.size >= 65536 {
            let axi = destination == "axi" || destination == "shown" && row.mode == "1.8";
            let a_byte = if axi { 14.3 / 32.0 } else { 2.0 };
            let share = if uncached(destination) { 1.0 } else { MISSED.0 };
            let on_the_bus = (share * bytes as f64 * a_byte * ops as f64) as u64;
            floor = on_the_bus.saturating_sub(4 * 32 * 2 + cycles(row.kernel, row.stride, ops));
        }
    }
    let mut most = (most * ops as f64).ceil() as i64;
    let mut least = ((least * ops as f64) as i64).max(floor as i64);
    let sdram = |memory: &str| matches!(memory, "array" | "page" | "shown");
    if row.mode == "8.12" && most > 0 && (sdram(source) || sdram(destination)) {
        // A figure is a run of 2N turns less a run of N, each with anything from none of the
        // display's share to all that fits in its time. What the least gives up by that: a run of
        // N can have met nearly as many cycles of the display's as it took without it, so the
        // least holds these figures to little, and for some, like the uncached chase of the shown
        // page, to nothing at all. A model that charged them too little would pass here. The
        // board's figures in the core's own tests are what hold that.
        let run = cycles(row.kernel, row.stride, ops) as i64 + most;
        least -= display_in(run, pixel_hz);
        most += display_in(2 * run, pixel_hz);
    }
    // a block that the cache may or may not hold: none of it where it caches neither memory
    let cached = !(uncached(source) && uncached(destination));
    if cached && (4097..65_536).contains(&row.size) {
        (MAY_BE_HELD.0 * most, MAY_BE_HELD.1 * most)
    } else {
        (least, most)
    }
}

/// Registers of the core that the CSUB could reach and must leave as they were: ACTLR, SysTick's
/// reload, the interrupt enables, VTOR, AIRCR, SCR, CCR, the priorities, SHCSR, DEMCR, CPACR,
/// FPCCR, the counter's control, and the protection table and cache registers.
const CORE_REGISTERS: [u32; 27] = [
    0xE000_E008,
    0xE000_E014,
    0xE000_E100,
    0xE000_E104,
    0xE000_E108,
    0xE000_E10C,
    0xE000_E110,
    0xE000_ED08,
    0xE000_ED0C,
    0xE000_ED10,
    0xE000_ED14,
    0xE000_ED18,
    0xE000_ED1C,
    0xE000_ED20,
    0xE000_ED24,
    0xE000_EDFC,
    0xE000_ED88,
    0xE000_EF34,
    0xE000_1000,
    0xE000_ED84,
    0xE000_ED90,
    0xE000_ED94,
    0xE000_ED98,
    0xE000_ED9C,
    0xE000_EDA0,
    0xE000_EF9C,
    0xE000_EF90,
];

fn words(cpu: &mut Cpu, base: u32, size: usize) -> Vec<u32> {
    let end = base + size as u32;
    // The flash and the DTCM are the core's, and the rest is the map's.
    if (FLASH_BASE..FLASH_BASE + FLASH_SIZE as u32).contains(&base)
        || (DTCM_BASE..DTCM_BASE + DTCM_SIZE as u32).contains(&base)
    {
        return (base..end).step_by(4).map(|at| cpu.read32(at)).collect();
    }
    let mut memory = cpu.memory();
    (base..end).step_by(4).map(|at| memory.read32(at)).collect()
}

/// Everything a call of the CSUB must leave alone, but for what it is asked to write: the
/// flash, all the RAM of the map, the callers' part of the stack, and the core's registers.
/// The DTCM below the stack is left out, as the interrupts keep their counts there.
struct Snapshot {
    memories: Vec<(u32, Vec<u32>)>,
    registers: Vec<u32>,
}

impl Snapshot {
    fn take(cpu: &mut Cpu, sp: u32) -> Snapshot {
        let stack = (DTCM_BASE + DTCM_SIZE as u32 - sp) as usize;
        let spans = REGIONS
            .iter()
            .map(|region| (region.base, region.size))
            .chain([(FLASH_BASE, FLASH_SIZE), (sp, stack)]);
        Snapshot {
            memories: spans.map(|(at, n)| (at, words(cpu, at, n))).collect(),
            registers: CORE_REGISTERS.iter().map(|&at| cpu.read32(at)).collect(),
        }
    }

    /// The addresses of the words that differ.
    fn changes(&self, later: &Snapshot) -> Vec<u32> {
        let mut changed = Vec::new();
        for ((base, before), (_, after)) in self.memories.iter().zip(&later.memories) {
            if before != after {
                let pairs = before.iter().zip(after).enumerate();
                changed.extend(
                    pairs
                        .filter(|(_, (a, b))| a != b)
                        .map(|(i, _)| base + 4 * i as u32),
                );
            }
        }
        let pairs = self.registers.iter().zip(&later.registers);
        changed.extend(
            pairs
                .zip(CORE_REGISTERS)
                .filter(|((a, b), _)| a != b)
                .map(|(_, at)| at),
        );
        changed
    }
}

/// The end of the part of the SDRAM that the firmware marks as shared in MODE 8,12. In MODE 1,8
/// no SDRAM is shared.
const SHARED_END: u32 = 0xD018_0000;

/// A call of the CSUB: where its blocks were, how many words it changed, if it was watched, and
/// its runs.
struct Call {
    p: u32,
    q: u32,
    changed: Option<usize>,
    runs: Vec<Run>,
}

impl Call {
    /// Holds the call to its row. `file` says where the arrays and the pages are.
    fn check(&self, row: &Row, file: &str) {
        let after = |text: &str, name: &str| {
            let at = line_after(text, name).unwrap_or_else(|| panic!("no {name}"));
            u32::from_str_radix(at, 16).unwrap()
        };
        let section = &file[file.find(&format!("MODE,{}\r\n", row.mode)).unwrap()..];
        let place = |memory: &str| match memory {
            "flash" => FLASH_BASE,
            "array" => after(file, "ARRAY,src,"),
            "page" => after(section, "PAGE,3,"),
            "axi" | "shown" => after(section, "PAGE,0,"),
            "sram" if row.writes() => after(file, "ARRAY,tiny,"),
            "sram" => 0x3000_0000,
            _ => panic!("{memory}"),
        };
        let (p, q) = match row.memory {
            "-" if row.size == 0 => (0, 0),
            "-" => (place("array"), 0),
            "dtcm" => (0, 0),
            "array>page" => (place("array"), place("page")),
            "array>array" => (place("array"), after(file, "ARRAY,dst,")),
            "page>array" => (place("page"), after(file, "ARRAY,dst,")),
            memory => (place(memory), 0),
        };
        assert_eq!((self.p, self.q), (p, q), "{row:?}");

        let size = row.size as u32;
        let shared = row.mode == "8.12" && p < SHARED_END;
        match row.memory {
            "page" => assert!(p >= 0xD000_0000 && !shared, "{row:?} at {p:#x}"),
            "axi" => assert_eq!(p >> 24, 0x24, "{row:?}"),
            "shown" => assert!(
                p >= 0xD000_0000 && p + size <= SHARED_END,
                "{row:?} at {p:#x}"
            ),
            "sram" => assert!(
                p >= 0x3000_0000 && p + size <= 0x3004_0000,
                "{row:?} at {p:#x}"
            ),
            _ => {}
        }

        assert!(
            self.changed.is_some() || !row.writes(),
            "{row:?} was not watched"
        );
    }
}

struct Machine {
    cpu: Cpu,
    console: Console,
    sd: cmm2_core::SdSlot,
}

const PROGRAMS: [&str; 4] = ["tm_facts", "tm_core", "tm_mem", "tm_basic"];

/// What is in a tm_basic.dat that the program did not write.
const SOMEBODYS: &[u8] = b"not yours";

/// The name of a file as a directory holds it.
fn stored(program: &str, extension: &str) -> [u8; 11] {
    let name = format!("{:<8}{extension}", program.to_uppercase());
    name.as_bytes().try_into().unwrap()
}

/// A board at the prompt with the four programs on its card.
fn board(firmware: &Firmware, name: &str) -> Machine {
    let mut image = fat32_image(name);
    for program in PROGRAMS {
        let bytes = std::fs::read(format!("{FOLDER}{program}.bas")).expect("the program is built");
        fat32_add(&mut image, &stored(program, "BAS"), &bytes);
    }
    fat32_add(&mut image, &stored("tm_basic", "DAT"), SOMEBODYS);
    let irqs = Irqs::new();
    let memory = cmm2_memory_with_rng_seed(&irqs, 1);
    let (console, sd) = (memory.console(), memory.sd_slot());
    sd.insert(image).unwrap();
    let mut cpu = Cpu::new(firmware, memory, irqs).unwrap();
    boot_to_second_prompt(&mut cpu, &console);
    Machine { cpu, console, sd }
}

/// The rest of the first line of `text` that starts with `start`, once the whole line is there.
fn line_after<'a>(text: &'a str, start: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(start)?;
    rest.split_once("\r\n").map(|(line, _)| line)
}

/// The kernels' table in the CSUB at `code`: its first rows are the operations and the bytes of a
/// turn of the first kernels, which nothing else looks like.
fn table(cpu: &mut Cpu, code: u32) -> u32 {
    let words = words(cpu, code, 0x2_0000);
    let first: Vec<(u32, u32)> = core_rows()[..12]
        .iter()
        .map(|row| (kernel(row.kernel, 0).ops as u32, 0))
        .collect();
    let at = (0..words.len() - 36)
        .find(|&i| (0..12).all(|n| (words[i + 3 * n + 1], words[i + 3 * n + 2]) == first[n]));
    code + 4 * at.expect("the table of kernels") as u32
}

/// The runs that have been timed, and the one that is being timed.
#[derive(Default)]
struct Timed {
    start: Option<u32>,
    taken: u64,
    away: u64,
    runs: Vec<Run>,
}

/// Where the next instruction loads from, and its first register, if it is a load. The text of
/// the instruction says which registers and which number make the address. It leaves a shift
/// out, so an address with one is right only as to which memory it is in. It does not see a
/// `vldr` or a `pld`, nor a `vldm` or an `ldmdb` with a base that is written back, as their
/// texts are of another shape. The harness, which is what comes before the table of kernels,
/// has none of those.
fn load(cpu: &mut Cpu) -> Option<(u32, usize)> {
    let text = cpu.describe_next().to_lowercase();
    if !["ldr", "ldm", "vld"]
        .iter()
        .any(|name| text.starts_with(name))
    {
        return None;
    }
    let number = |word: &str| match word {
        "sp" => Some(13),
        "lr" => Some(14),
        "pc" => Some(15),
        _ => word.strip_prefix('r')?.parse::<usize>().ok(),
    };
    let mut words = text.split([' ', ',']).filter(|word| !word.is_empty());
    let first = number(words.nth(1)?)?;
    let Some((_, rest)) = text.split_once('[') else {
        return Some((cpu.reg(first), first));
    };
    let inside = rest.split(']').next()?;
    let mut at = 0u32;
    for word in inside.split([' ', ',', '{', '}', '#']) {
        if let Some(n) = number(word) {
            at = at.wrapping_add(cpu.reg(n));
        } else if let Ok(offset) = word.parse::<i64>() {
            at = at.wrapping_add(offset as u32);
        }
    }
    Some((at, first))
}

/// What of the harness is looked at between the kernels: where the CSUB and its array are.
#[derive(Clone, Copy)]
struct Harness {
    code: u32,
    array: u32,
}

/// Steps until the CSUB is at `to`, and adds to `timed` the interrupts taken between two reads of
/// the cycle counter. With a `harness` to look at, its reads of the counter go to `timed` too,
/// and it gives what else it read from the memories a block can be in: the flash past the CSUB,
/// and the RAM but for the array.
fn follow(
    cpu: &mut Cpu,
    harness: Option<Harness>,
    to: u32,
    timed: &mut Timed,
    row: &Row,
) -> Vec<u32> {
    const CYCCNT: u32 = 0xE000_1004;
    let mut reads = Vec::new();
    let limit = cpu.instruction_count() + 100_000_000;
    while cpu.pc() & !1 != to & !1 {
        assert!(
            cpu.instruction_count() < limit,
            "{row:?} never came to {to:#x}"
        );
        let pc = cpu.pc() & !1;
        let mut counter = None;
        if let Some(Harness { code, array }) = harness
            && (code..code + 0x2_0000).contains(&pc)
            && let Some((at, rt)) = load(cpu)
        {
            let flash = (FLASH_BASE..FLASH_BASE + FLASH_SIZE as u32).contains(&at)
                && !(code..code + 0x2_0000).contains(&at);
            let ram = REGIONS
                .iter()
                .any(|region| at.wrapping_sub(region.base) < region.size as u32)
                && !(array..array + 8 * 48).contains(&at);
            if flash || ram {
                reads.push(at);
            } else if at == CYCCNT {
                counter = Some(rt);
            }
        }
        let (before, was) = (cpu.cycle_count(), cpu.mask_state().handler_mode);
        let fault = cpu.step();
        assert_eq!(fault, None, "{row:?}");
        let is = cpu.mask_state().handler_mode;
        if let Some(rt) = counter {
            let now = cpu.reg(rt);
            match timed.start.take() {
                None => (timed.start, timed.taken, timed.away) = (Some(now), 0, 0),
                Some(start) => timed.runs.push(Run {
                    cycles: now.wrapping_sub(start).into(),
                    taken: timed.taken,
                    away: timed.away,
                }),
            }
        }
        if timed.start.is_some() && (was || is) {
            timed.taken += u64::from(!was);
            timed.away += cpu.cycle_count() - before;
        }
    }
    reads
}

/// Runs a call of the CSUB from its first instruction to its return, and checks on the way that it
/// does what `row` says: the reads that fill the cache, none between one run and the next, and at
/// each of the sixteen pairs of runs the turns and the block that the kernel is given. It gives
/// the runs as the CSUB timed them.
fn run_call(cpu: &mut Cpu, code: u32, entry: u32, row: &Row, blocks: [u32; 2]) -> Vec<Run> {
    let (array, back, sp) = (cpu.reg(0), cpu.reg(14), cpu.sp());
    let kept: Vec<u32> = (4..12).map(|n| cpu.reg(n)).collect();

    let harness = Some(Harness { code, array });
    let mut timed = Timed::default();
    let reads = follow(cpu, harness, entry, &mut timed, row);
    let given = cpu.reg(1);
    let block: Vec<u32> = (0..5).map(|i| cpu.read32(given + 4 * i)).collect();
    let mut wanted: Vec<u32> = Vec::new();
    if row.before != 0 {
        wanted.extend((0..0x4_0000 / 32).map(|i| FLASH_BASE + 32 * i));
    }
    if row.before == 2 {
        wanted.extend((0..row.size as u32 / 32).map(|i| block[0] + 32 * i));
    }
    assert!(
        reads == wanted,
        "{row:?} made {} reads first, not the {} it should",
        reads.len(),
        wanted.len()
    );

    let (turns, size) = (row.turns() as u32, row.size as u32);
    let groups = if size == 0 {
        0
    } else {
        turns / row.passes as u32
    };
    assert_eq!(block[2..], [size, groups, row.stride as u32], "{row:?}");
    if row.memory == "dtcm" {
        let inside = block[0] >= DTCM_BASE && block[0] + size <= sp;
        assert!(
            inside && block[0].is_multiple_of(32),
            "{row:?} at {:#x}",
            block[0]
        );
    } else {
        assert_eq!(block[..2], blocks, "{row:?}");
    }
    for run in 0..32 {
        assert_eq!(cpu.reg(0), turns * (1 + run % 2), "{row:?}, run {run}");
        let again: Vec<u32> = (0..5).map(|i| cpu.read32(cpu.reg(1) + 4 * i)).collect();
        assert_eq!(again, block, "{row:?}, run {run}");
        let returns = cpu.reg(14);
        follow(cpu, None, returns, &mut timed, row);
        let next = if run < 31 { entry } else { back };
        let between = follow(cpu, harness, next, &mut timed, row);
        assert!(
            between.is_empty(),
            "{row:?} made {} reads after run {run}",
            between.len()
        );
    }
    let after: Vec<u32> = (4..12).map(|n| cpu.reg(n)).collect();
    assert_eq!(
        (after, cpu.sp()),
        (kept, sp),
        "{row:?} did not put back r4 to r11 and sp"
    );
    assert_eq!(timed.runs.len(), 32, "{row:?}: runs timed");
    timed.runs
}

/// Runs a program to its end and returns what the console showed. It must end without a fault, an
/// error or an access to nothing. Each call of the CSUB that measures is held to its row, every
/// access of its code to a peripheral is looked at, and what a call changes is watched: for every
/// call that writes, and for one that reads, once for each kernel, memory and size.
fn run(machine: &mut Machine, program: &str, rows: &[Row]) -> (String, Vec<Call>) {
    let Machine { cpu, console, .. } = machine;
    cpu.memory().take_unmapped();
    let touched = Rc::new(RefCell::new(Vec::new()));
    let start = (cpu.cycle_count(), cpu.instruction_count());
    console.push_input(format!("RUN \"{program}.bas\"\r").as_bytes());

    let (mut output, mut calls, mut seen) = (String::new(), Vec::new(), HashSet::new());
    let (mut code, mut kernels) = (None, 0);
    while !output.ends_with(".csv is written\r\n\x1b[?25h\x1b[37m\x1b[m\r\n> ") {
        assert!(
            cpu.instruction_count() - start.1 < 20_000_000_000,
            "{output}"
        );
        assert!(!output.contains("rror"), "{output}");
        assert!(!output.contains("STOPPED"), "{output}");
        let stop = cpu.run_until(100_000, code);
        assert!(!matches!(stop, Stop::Fault(_)), "{stop:?} in {output}");
        if let (Stop::Address(_), Some(code)) = (stop, code) {
            let (array, back, sp) = (cpu.reg(0), cpu.reg(14), cpu.sp());
            let field: Vec<u32> = (0..8).map(|i| cpu.read32(array + 8 * i)).collect();
            if field[0] == 1 {
                let row = rows.get(calls.len()).expect("a figure more than the rows");
                let asked: Vec<u64> = field[4..].iter().map(|&n| n.into()).collect();
                let wanted = [row.size, row.stride, row.passes, row.before];
                assert_eq!(asked, wanted, "{row:?} was asked for");
                let line = kernels + 12 * field[1];
                let entry = (kernels + cpu.read32(line)) & !1;
                let rule = kernel(row.kernel, row.stride);
                let chase = row.kernel.ends_with("chase");
                let bytes = if chase { 0 } else { rule.bytes as u32 };
                let turn = (cpu.read32(line + 4), cpu.read32(line + 8));
                assert_eq!(turn, (rule.ops as u32, bytes), "{row:?}");

                let (p, q) = (field[2], field[3]);
                let watch = row.writes() || seen.insert((field[1], p >> 24, field[4]));
                // A snapshot reads registers too, and is not the program.
                let snapshot = |cpu: &mut Cpu| {
                    let count = touched.borrow().len();
                    let taken = Snapshot::take(cpu, sp);
                    touched.borrow_mut().truncate(count);
                    taken
                };
                let before = watch.then(|| snapshot(cpu));
                let runs = run_call(cpu, code, entry, row, [p, q]);
                let changed = before.map(|before| before.changes(&snapshot(cpu)));
                let written = if row.kernel.starts_with("copy") { q } else { p };
                for &at in changed.iter().flatten() {
                    let answer = (array + 8 * 8..array + 16 * 8).contains(&at);
                    let asked = row.writes() && (written..written + field[4]).contains(&at);
                    assert!(answer || asked, "{row:?} wrote to {at:#010x}");
                }
                let changed = changed.map(|changed| changed.len());
                calls.push(Call {
                    p,
                    q,
                    changed,
                    runs,
                });
            } else {
                let stop = cpu.run_until(1_000_000_000, Some(back));
                assert!(matches!(stop, Stop::Address(_)), "{stop:?}");
            }
        }
        output.push_str(&String::from_utf8_lossy(&console.take_output()));
        if code.is_none()
            && let Some(at) = line_after(&output, "CODE,")
        {
            let at = u32::from_str_radix(at, 16).unwrap();
            code = Some(at);
            kernels = if rows.is_empty() { 0 } else { table(cpu, at) };
            let touched = touched.clone();
            cpu.memory()
                .set_peripheral_trace(Some(Box::new(move |access| {
                    if (at..at + 0x2_0000).contains(&access.pc) {
                        touched.borrow_mut().push(*access);
                    }
                })));
        }
    }
    cpu.memory().set_peripheral_trace(None);
    println!(
        "{program}: {:.1} s of the board's time, {} million instructions",
        (cpu.cycle_count() - start.0) as f64 / 480e6,
        (cpu.instruction_count() - start.1) / 1_000_000
    );
    assert_eq!(cpu.memory().take_unmapped(), []);
    for access in touched.borrow().iter() {
        // The other programs touch the cycle counter's registers and no more.
        let counter = [0xE000_EDFC, 0xE000_1000, 0xE000_1004, 0xE000_1FB0].contains(&access.addr);
        let allowed = if program == "tm_facts" {
            !access.write
        } else {
            counter
        };
        assert!(allowed, "{program}: {access:x?}");
    }
    (output, calls)
}

/// The file of results that a program left on the card, which must be what the console showed.
fn results(image: &[u8], program: &str, output: &str) -> String {
    let file = fat32_file(image, &stored(program, "CSV")).expect("the file of results");
    let file = String::from_utf8(file).unwrap();
    assert!(output.contains(&file), "{output}");
    if let Ok(folder) = std::env::var("CMM2_TIMING_RESULTS") {
        let version = line_after(&file, "FIRMWARE,").unwrap();
        std::fs::write(format!("{folder}/{program}-{version}.csv"), &file).unwrap();
    }
    file
}

/// Checks the shape of a file: what it starts with, and an END that counts its lines.
fn check_shape(file: &str, program: &str, version: &str, lines: usize) {
    let head = format!("FORMAT,2\r\nPROGRAM,{program}\r\n");
    assert!(file.starts_with(&head), "{file}");
    assert_eq!(line_after(file, "FIRMWARE,"), Some(version));
    assert_eq!(line_after(file, "CPU,"), Some("480000000"));
    let counted = file
        .lines()
        .filter(|line| line.starts_with("RESULT,") || line.starts_with("FACT,"))
        .count();
    assert_eq!(counted, lines, "{program}");
    assert!(file.ends_with(&format!("\r\nEND,{lines}\r\n")), "{file}");
}

/// The flash but for what the firmware itself writes: the stored program, which `RUN` replaces,
/// and its options.
fn firmware_flash(cpu: &mut Cpu) -> Vec<u32> {
    let mut flash = words(cpu, FLASH_BASE, FLASH_SIZE);
    for region in cpu.profile().expect("a firmware I know").regions {
        let start = (region.addr - FLASH_BASE) as usize / 4;
        flash[start..start + region.len as usize / 4].fill(0);
    }
    flash
}

/// What is wrong with the whole pages of MODE 8,12 in tm_basic's figures, from firmware
/// `version`: a page of 640 by 480 of 16 bits, 614,400 bytes, against MODE 1,8's of 480,000.
///
/// Every firmware: the bus to the SDRAM takes 2 cycles a byte and the refresh its share, 2,579 us
/// for the page's writes, and nothing can be quicker than that. And the display is in the SDRAM
/// in MODE 8,12 and not in MODE 1,8, so a byte takes longer there.
///
/// RC6 too: no more than the board, which ran it on 22 December 2026, twice. Another firmware is
/// not held to that: b5's pixel clock in MODE 8,12 is 31.38 MHz to RC6's 25.21, so its display
/// takes more of the SDRAM than the one measured.
///
/// - The set: the board's longest run of one pass, in microseconds.
/// - The copies are slow here in both modes, so the board's microseconds are no limit for them:
///   the model takes 7,091 us for the copy in MODE 1,8, where the board takes 5,518, 28% more,
///   and 13,814 in MODE 8,12 against 11,941, 16% more. The firmware's copy stores words out of
///   the order of their addresses, and each such store is charged as a write of its own. What can
///   be held is what the display adds: the time by the byte in MODE 8,12 over that in MODE 1,8 is
///   no more than the board's, its longest run of one pass in MODE 8,12 over the middle one of
///   the same run of the program in MODE 1,8. The bytes of the two pages cancel out of that.
fn whole_pages(version: &str, figures: &[Figure]) -> Vec<String> {
    let measured = version == "7.000056";
    let mut wrong = Vec::new();
    // the board's run of one pass: the longest in MODE 8,12 and, of the copies, the one in 1,8
    for (test, longest, alone) in [
        ("memory_set", 4608, None),
        ("memory_copy", 12_163, Some(5570)),
        ("page_copy", 12_136, Some(5542)),
    ] {
        let took = |mode, size| {
            let row = format!("{mode} {test},-,{size},0,1");
            let figure = figures.iter().find(|f| f.row == row).unwrap();
            figure.of_the_operations(1) as u64
        };
        let (narrow, wide) = (took("1.8", 480_000), took("8.12", 614_400));
        let too_long = measured
            && match alone {
                None => wide > longest,
                // wide / 614,400 over narrow / 480,000 against longest / 614,400 over alone /
                // 480,000
                Some(alone) => wide * alone > longest * narrow,
            };
        if wide < 2579 || wide * 480_000 <= narrow * 614_400 || too_long {
            wrong.push(format!("{test} takes {wide} us, and {narrow} in MODE 1,8"));
        }
    }
    wrong
}

fn runs_the_timing_programs(firmware: &Firmware, version: &str, name: &str) {
    let mut machine = board(firmware, name);
    let flash = firmware_flash(&mut machine.cpu);

    // A tm_basic.dat that is there already is somebody's: the program stops and leaves it.
    let refused = answer_to(&mut machine.cpu, &machine.console, "RUN \"tm_basic.bas\"");
    assert!(
        refused.contains("STOPPED,tm_basic.dat is there"),
        "{refused}"
    );
    let rename = "RENAME \"tm_basic.dat\" AS \"kept.dat\"";
    say_all(&mut machine.cpu, &machine.console, &[rename]);

    let (core_rows, mem_rows) = (core_rows(), mem_rows());
    let mut run = |program, rows| run(&mut machine, program, rows);
    let (facts_shown, _) = run("tm_facts", &[]);
    let (core_shown, core_calls) = run("tm_core", &core_rows);
    let (mem_shown, mem_calls) = run("tm_mem", &mem_rows);
    let (basic_shown, _) = run("tm_basic", &[]);
    let mode = answer_to(&mut machine.cpu, &machine.console, "PRINT MM.INFO(MODE)");
    assert!(mode.contains("1.8"), "{mode:?}");
    assert!(
        firmware_flash(&mut machine.cpu) == flash,
        "the firmware's flash changed"
    );

    // The card comes out once, at the end: the firmware does not look for another.
    let image = machine.sd.eject().unwrap();
    assert_eq!(fat32_file(&image, &stored("tm_basic", "DAT")), None);
    let kept = fat32_file(&image, &stored("kept", "DAT"));
    assert_eq!(kept.as_deref(), Some(SOMEBODYS));

    let facts = results(&image, "tm_facts", &facts_shown);
    check_shape(&facts, "tm_facts", version, 42);
    for at in [0xE000_ED00, 0xE000_ED14, 0x5200_2000] {
        let value = machine.cpu.read32(at);
        assert!(
            facts.contains(&format!(",{at:08X},{value:08X}\r\n")),
            "{facts}"
        );
    }

    for (program, shown, calls, rows) in [
        ("tm_core", core_shown, core_calls, core_rows),
        ("tm_mem", mem_shown, mem_calls, mem_rows),
    ] {
        let file = results(&image, program, &shown);
        check_shape(&file, program, version, rows.len());
        let figures = figures(&file);
        for (figure, row) in figures.iter().zip(&rows) {
            assert_eq!(figure.row, row.printed());
        }
        assert_eq!(calls.len(), rows.len());
        let wrong: Vec<&Figure> = figures
            .iter()
            .zip(&calls)
            .zip(&rows)
            .filter(|((figure, call), row)| {
                let (least, most) = waits(row, figure.ops, pixel_hz(version));
                // the fraction of a cycle carried over is a cycle either way
                let fraction = i64::from(most > 0);
                !as_the_rule(figure, &call.runs, (least - fraction, most + fraction))
            })
            .map(|((figure, _), _)| figure)
            .collect();
        assert!(wrong.is_empty(), "{} are wrong: {wrong:#?}", wrong.len());
        for (call, row) in calls.iter().zip(&rows) {
            call.check(row, &file);
        }
        let watched: Vec<_> = calls.iter().filter_map(|c| c.changed).collect();
        // Else nothing was compared.
        assert!(watched.iter().any(|&changed| changed > 0));
        println!(
            "{program}: {} figures, {} calls watched",
            rows.len(),
            watched.len()
        );
    }

    let basic = results(&image, "tm_basic", &basic_shown);
    check_shape(&basic, "tm_basic", version, 16);
    let figures = figures(&basic);
    let mut wanted = Vec::new();
    for (mode, page) in [("1.8", 480_000), ("8.12", 614_400)] {
        for (test, size, count) in [
            ("for_loop", 0, 20_000),
            ("int_sum", 0, 2000),
            ("float_sum", 0, 2000),
            ("memory_set", page, 1),
            ("memory_copy", page, 1),
            ("page_copy", page, 1),
            ("save_data", 0, 16_384),
            ("load_data", 0, 16_384),
        ] {
            wanted.push(format!("{mode} {test},-,{size},0,{count}"));
        }
    }
    let rows: Vec<&String> = figures.iter().map(|figure| &figure.row).collect();
    assert_eq!(rows, wanted.iter().collect::<Vec<_>>());
    for figure in &figures {
        let ordered = |runs: [u64; 3]| runs[0] <= runs[1] && runs[1] <= runs[2];
        assert!(
            ordered(figure.once)
                && ordered(figure.twice)
                && figure.of_the_operations(0) > 0
                && figure.of_the_operations(1) > 0,
            "{figure:?}"
        );
    }
    let wrong = whole_pages(version, &figures);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "needs the real firmware: CMM2_FIRMWARE=<path> cargo test --release -- --ignored"]
fn real_firmware_b5_runs_the_timing_programs() {
    runs_the_timing_programs(&firmware(), "7.000005", "timing-b5");
}

#[test]
#[ignore = "needs the RC6 firmware: CMM2_FIRMWARE_RC6=<path> cargo test --release -- --ignored"]
fn real_firmware_rc6_runs_the_timing_programs() {
    let path = std::env::var("CMM2_FIRMWARE_RC6")
        .expect("CMM2_FIRMWARE_RC6 must be set to the path of CMM2_MMBasic_7.00.00RC6.bin");
    runs_the_timing_programs(&Firmware::load(path).unwrap(), "7.000056", "timing-rc6");
}
