//! Every 16-bit encoding that decodes to a covered data-processing form, run natively against
//! the interpreter on a few states each. The rows are the labelled forms; this is the rest of
//! the ground, so a defect that depends on a register or an immediate the rows do not name
//! still shows. The 32-bit encodings are too many to run whole: the rows, the chains and the
//! descriptor's own test over a sample of them stand for those.

use super::*;

const RAM: u32 = 0x2400_0000;
/// States per encoding.
const STATES: usize = 6;

#[test]
fn every_covered_16_bit_encoding_runs_natively_as_the_interpreter_runs_it() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut rng = Lcg(0x16B1_7B17);
    let (mut encodings, mut states) = (0usize, 0usize);
    for opcode in 0..=0xFFFFu32 {
        if matches!(opcode >> 11, 0b11101..=0b11111) {
            continue; // the first halfword of a 32-bit encoding
        }
        let bytes = [(opcode as u16).to_le_bytes(), 0xE7FEu16.to_le_bytes()].concat();
        for cpu in [&mut pair.interpreter, &mut pair.native] {
            cpu.memory().load(RAM, &bytes).unwrap();
        }
        let mut at = state_of(&mut pair.native);
        at.regs[15] = RAM;
        set_state(&mut pair.native, &at);
        let plan = pair.native.plan_block(1);
        let Some(block) = build_with(&plan, 1) else {
            continue;
        };
        let instr = block.instructions[0].instr;
        let Some(described) = instr.operands() else {
            continue;
        };
        if block.instructions[0].coverage != Coverage::Covered {
            continue; // names SP or PC: the interpreter's
        }
        let native_block = compile(&mut pair.pool, &block)
            .unwrap_or_else(|e| panic!("{opcode:#06x} ({instr}) did not compile: {e}"));
        encodings += 1;
        for _ in 0..STATES {
            let set = (0..15u8)
                .filter(|r| *r != 13)
                .map(|r| {
                    let value = if rng.next().is_multiple_of(3) {
                        rng.next() as u32 ^ (rng.next() as u32) << 20
                    } else {
                        EDGES[rng.next() as usize % EDGES.len()]
                    };
                    // Register amounts for the shifts by register are best at the edges.
                    (
                        r,
                        if r < 4 && rng.next().is_multiple_of(2) {
                            AMOUNTS[rng.next() as usize % AMOUNTS.len()]
                        } else {
                            value
                        },
                    )
                })
                .collect();
            let case = Case {
                set,
                flags: (rng.next() % 16) as u8,
            };
            let before = state_for(&case, RAM);
            let seed = SEEDS[rng.next() as usize % SEEDS.len()];
            seed_both(&mut pair.interpreter, &mut pair.native, seed);
            set_state(&mut pair.interpreter, &before);
            set_state(&mut pair.native, &before);
            assert_eq!(pair.interpreter.step(), None, "{opcode:#06x} ({instr})");
            native_block.run(&mut pair.native).unwrap();
            if let Err(difference) = agree(&mut pair.interpreter, &mut pair.native) {
                panic!(
                    "{opcode:#06x} ({instr}) from {before:x?}:\n    {difference}\n    \
                     described {described:?}"
                );
            }
            check_apsr(
                &mut pair.interpreter,
                &mut pair.native,
                seed,
                &format!("{opcode:#06x} ({instr})"),
            );
            states += 1;
        }
    }
    eprintln!("sixteen: {encodings} encodings, {states} states");
    assert!(encodings > 10_000, "only {encodings} encodings");
}
