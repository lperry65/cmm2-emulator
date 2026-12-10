//! Blocks of several instructions, and the lockstep harness over native blocks.

use super::*;

#[test]
fn a_block_of_several_instructions_leaves_what_the_same_steps_leave() {
    let _guard = pool::test_lock();
    let mut pair = pair();
    let mut rng = Lcg(0x5EED_CAFE);
    let chains = chains();
    for (index, chain) in chains.iter().enumerate() {
        let pc = CHAIN_START + CHAIN_SLOT * index as u32;
        let mut at = state_of(&mut pair.native);
        at.regs[15] = pc;
        set_state(&mut pair.native, &at);
        let plan = pair.native.plan_block(chain.len());
        let block = build_with(&plan, 32).expect("a chain builds");
        assert_eq!(block.instructions.len(), chain.len(), "chain {index}");
        assert!(
            block
                .instructions
                .iter()
                .all(|p| p.coverage == Coverage::Covered),
            "chain {index}"
        );
        assert_eq!(block.static_cycles as usize, chain.len());
        let native_block = compile(&mut pair.pool, &block).expect("a chain compiles");
        for _ in 0..4 {
            let mut set = Vec::new();
            for reg in 0..15u8 {
                if reg != 13 {
                    let value = if rng.next().is_multiple_of(3) {
                        EDGES[rng.next() as usize % EDGES.len()]
                    } else {
                        rng.next() as u32 ^ (rng.next() as u32) << 20
                    };
                    set.push((reg, value));
                }
            }
            let case = Case {
                set,
                flags: (rng.next() % 16) as u8,
            };
            let before = state_for(&case, pc);
            set_state(&mut pair.interpreter, &before);
            set_state(&mut pair.native, &before);
            for _ in 0..chain.len() {
                assert_eq!(pair.interpreter.step(), None, "chain {index}");
            }
            native_block.run(&mut pair.native).unwrap();
            if let Err(difference) = agree(&mut pair.interpreter, &mut pair.native) {
                panic!("chain {index} {chain:x?} from {before:x?}:\n    {difference}");
            }
        }
    }
}

/// A strategy that runs the leading covered data-processing instructions of each block as one
/// native block, and hands the rest back to the interpreter one step at a time.
struct Native {
    pool: CodePool,
    native_instructions: std::rc::Rc<std::cell::Cell<u64>>,
}

impl ExecutionStrategy for Native {
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
        let cap = budget.min(32) as usize;
        let plan = cpu.plan_block(cap);
        let block = build_with(&plan, cap).expect("an instruction");
        let native = block
            .instructions
            .iter()
            .take_while(|p| p.coverage == Coverage::Covered && p.instr.operands().is_some())
            .count();
        if native == 0 {
            return cpu.step();
        }
        let prefix = BuiltBlock {
            instructions: block.instructions[..native].to_vec(),
            end: BlockEnd::Cap,
            static_cycles: native as u32,
            needs_thread_mode: false,
        };
        run_native_block(cpu, &prefix, &mut self.pool).expect("a native block");
        self.native_instructions
            .set(self.native_instructions.get() + native as u64);
        None
    }
}

#[test]
fn the_lockstep_harness_sees_no_difference_in_any_xpsr_bit_over_native_blocks() {
    // Q and the GE bits are set first, so a native block that disturbed them would show.
    const PROGRAM: [u16; 38] = [
        0xF240, 0x0100, 0xF6C0, 0x010F, 0xF381, 0x8C00, 0x207F, 0x0600, 0x1802, 0xEB52, 0x0300,
        0x1A1C, 0x41A4, 0x4265, 0x4285, 0xEB15, 0x0FC0, 0xEA15, 0x16F0, 0xEA76, 0x0605, 0xEA96,
        0x0F35, 0xF05F, 0x4700, 0xFA37, 0xF706, 0xFA57, 0xF806, 0xEA4F, 0x0938, 0xEA7F, 0x0909,
        0xF2C1, 0x2934, 0xE7FE, 0xE7FE, 0xE7FE,
    ];
    let _guard = pool::test_lock();
    let mut words = vec![0u32; 64];
    words[0] = SP;
    words[1] = CODE | 1;
    let mut bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    bytes.extend(PROGRAM.iter().flat_map(|h| h.to_le_bytes()));
    let firmware = Firmware::from_bytes(bytes).unwrap();
    let native_instructions = std::rc::Rc::new(std::cell::Cell::new(0));
    let strategy = Native {
        pool: CodePool::new(1 << 16).unwrap(),
        native_instructions: native_instructions.clone(),
    };
    let mut lockstep = Lockstep::new(
        machine(&firmware),
        machine(&firmware),
        strategy,
        Config {
            block: 32,
            ram_every: 1,
        },
    );
    let report = lockstep.run(21).expect("no difference");
    assert_eq!(report.stop, Stop::InstructionLimit);
    assert_eq!(report.instructions, 21);
    // The movw/movt pair, then everything between the msr and the rrx move, then the
    // last two: the rrx move and the msr are the interpreter's.
    assert!(
        native_instructions.get() == 19,
        "{} instructions ran natively, not 19",
        native_instructions.get()
    );
    assert_eq!(lockstep.jit().reg(9), lockstep.interpreter().reg(9));
}
