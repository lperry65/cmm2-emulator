//! What the rows reach: every form of the covered list, as the descriptors say.

use super::*;

/// The descriptors of every row, read through a machine's plan.
fn described_rows(cpu: &mut Cpu) -> Vec<DataOperands> {
    (0..ROWS.len())
        .map(|i| {
            let block = one_instruction_block(cpu, CODE + SLOT * i as u32);
            block.instructions[0]
                .instr
                .operands()
                .expect("a described row")
        })
        .collect()
}

#[test]
fn the_rows_reach_every_form_the_sweep_claims_to_cover() {
    let mut cpu = machine(&image());
    let rows = described_rows(&mut cpu);
    let ops: BTreeSet<String> = rows.iter().map(|d| format!("{:?}", d.op)).collect();
    for op in [
        "Mov", "Mvn", "Add", "Sub", "Rsb", "Adc", "Sbc", "And", "Orr", "Eor", "Bic", "Orn", "Tst",
        "Teq", "Cmp", "Cmn", "Movt", "Nop",
    ] {
        assert!(ops.contains(op), "no row for {op}");
    }
    // Both lengths, with and without the flags, for the operations that have the choice.
    let has = |op: &str, size: u8, flags: bool| {
        rows.iter()
            .any(|d| format!("{:?}", d.op) == op && d.size == size && d.set_flags == flags)
    };
    for op in [
        "Add", "Sub", "Rsb", "Adc", "Sbc", "And", "Orr", "Eor", "Bic", "Orn", "Mov", "Mvn",
    ] {
        for flags in [true, false] {
            assert!(
                has(op, 4, flags),
                "no 4-byte {op} row with set_flags {flags}"
            );
        }
    }
    for op in [
        "Add", "Sub", "Rsb", "Adc", "Sbc", "And", "Orr", "Eor", "Bic", "Mov", "Mvn",
    ] {
        assert!(has(op, 2, true), "no 2-byte {op} row that sets the flags");
    }
    assert!(
        has("Mov", 2, false) && has("Add", 2, false),
        "the 16-bit forms that leave the flags"
    );
    // The operand shapes and the five shifts, immediate and by register.
    let mut kinds = BTreeSet::new();
    let mut by_register = BTreeSet::new();
    let (mut fixed_true, mut fixed_false, mut unchanged) = (false, false, false);
    for d in &rows {
        match d.operand {
            Operand::Reg { shift, .. } if shift.amount != 0 => {
                kinds.insert(format!("{:?}", shift.kind));
            }
            Operand::ShiftedByReg { kind, .. } => {
                by_register.insert(format!("{kind:?}"));
            }
            Operand::Imm { carry, .. } if d.set_flags => match carry {
                CarryOut::Fixed(true) => fixed_true = true,
                CarryOut::Fixed(false) => fixed_false = true,
                CarryOut::Unchanged => unchanged = true,
            },
            _ => {}
        }
    }
    assert_eq!(
        kinds,
        BTreeSet::from(["Lsl", "Lsr", "Asr", "Ror", "Rrx"].map(String::from))
    );
    assert_eq!(
        by_register,
        BTreeSet::from(["Lsl", "Lsr", "Asr", "Ror"].map(String::from))
    );
    assert!(
        fixed_true && fixed_false && unchanged,
        "the modified-immediate carries"
    );
    // Shift amounts of 32 for the right shifts.
    for kind in [ShiftKind::Lsr, ShiftKind::Asr] {
        assert!(
            rows.iter().any(|d| matches!(d.operand,
                Operand::Reg { shift, .. } if shift.kind == kind && shift.amount == 32)),
            "no {kind:?} by 32"
        );
    }
    // The register positions that can differ.
    let regs = |d: &DataOperands| match d.operand {
        Operand::Reg { rm, .. } => Some(rm),
        _ => None,
    };
    assert!(
        rows.iter().any(|d| d.rd.is_some() && d.rd == d.rn),
        "rd = rn"
    );
    assert!(
        rows.iter().any(|d| d.rd.is_some() && d.rd == regs(d)),
        "rd = rm"
    );
    assert!(
        rows.iter().any(|d| d.rn.is_some() && d.rn == regs(d)),
        "rn = rm"
    );
    assert!(
        rows.iter().any(|d| {
            let r = [d.rd, d.rn, regs(d)];
            r.iter().flatten().any(|n| *n == 14) && r.iter().flatten().any(|n| (8..13).contains(n))
        }),
        "high registers and lr"
    );
}
