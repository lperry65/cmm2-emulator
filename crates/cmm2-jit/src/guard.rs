//! The entry guard, as pure functions over facts read from the machine, so each term can be
//! pinned on its own. A guard that fails costs one interpreter step.

/// The facts about the machine that do not depend on the block, read at every entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MachineFacts {
    /// The run set `stop_at`.
    pub(crate) stop_at: bool,
    pub(crate) it_state: u8,
    pub(crate) irq_line_waiting: bool,
    pub(crate) pending_exceptions: u32,
    pub(crate) sleeping: bool,
    pub(crate) locked_up: bool,
    pub(crate) thumb: bool,
}

/// What the block needs and what the machine says about time, for the terms that depend on the
/// block: the mode, and the cycles against the next event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockFacts {
    /// The block names `BX` or `BLX` register.
    pub(crate) needs_thread_mode: bool,
    pub(crate) handler_mode: bool,
    /// The most cycles the block can charge.
    pub(crate) max_cycles: u32,
    /// The core's cycle count now.
    pub(crate) cycle_count: u64,
    /// Cycles until the running SysTick counter reaches zero, if it runs.
    pub(crate) systick_expiry: Option<u64>,
    /// The cycle of the earliest device wake asked for.
    pub(crate) next_wake: Option<u64>,
}

/// The term of the guard that said no.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    StopAt,
    ItState,
    Interrupt,
    ThumbClear,
    HandlerMode,
    SysTick,
    Wake,
}

/// The terms that read the machine alone, in the order they are asked.
pub(crate) fn machine_refusal(facts: &MachineFacts) -> Option<Refusal> {
    if facts.stop_at {
        Some(Refusal::StopAt)
    } else if facts.it_state != 0 {
        Some(Refusal::ItState)
    } else if facts.irq_line_waiting
        || facts.pending_exceptions != 0
        || facts.sleeping
        || facts.locked_up
    {
        Some(Refusal::Interrupt)
    } else if !facts.thumb {
        Some(Refusal::ThumbClear)
    } else {
        None
    }
}

/// The terms that read the block against the machine: the mode, then time. All the cycle
/// arithmetic saturates, so a far counter, a zero reload or a far wake can make the guard
/// refuse, and never wrap round and allow.
pub(crate) fn block_refusal(facts: &BlockFacts) -> Option<Refusal> {
    if facts.needs_thread_mode && facts.handler_mode {
        return Some(Refusal::HandlerMode);
    }
    let cycles = u64::from(facts.max_cycles);
    // A counter that reaches zero inside the block, or at its last cycle, sets COUNTFLAG and may
    // pend the exception, which the interpreter takes at instruction granularity. A counter
    // already at zero reads zero here, whatever its reload, and refuses.
    if facts.systick_expiry.is_some_and(|expiry| cycles >= expiry) {
        return Some(Refusal::SysTick);
    }
    // The interpreter ticks the devices at the start of an instruction whose cycle has reached
    // the wake, so the whole block must end before it.
    if facts
        .next_wake
        .is_some_and(|wake| facts.cycle_count.saturating_add(cycles) >= wake)
    {
        return Some(Refusal::Wake);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear() -> MachineFacts {
        MachineFacts {
            stop_at: false,
            it_state: 0,
            irq_line_waiting: false,
            pending_exceptions: 0,
            sleeping: false,
            locked_up: false,
            thumb: true,
        }
    }

    fn block() -> BlockFacts {
        BlockFacts {
            needs_thread_mode: false,
            handler_mode: false,
            max_cycles: 5,
            cycle_count: 1_000,
            systick_expiry: None,
            next_wake: None,
        }
    }

    #[test]
    fn a_quiet_machine_is_clear() {
        assert_eq!(machine_refusal(&clear()), None);
        assert_eq!(block_refusal(&block()), None);
    }

    #[test]
    fn each_machine_term_refuses_on_its_own() {
        let cases: [(MachineFacts, Refusal); 8] = [
            (
                MachineFacts {
                    stop_at: true,
                    ..clear()
                },
                Refusal::StopAt,
            ),
            (
                MachineFacts {
                    it_state: 0x08,
                    ..clear()
                },
                Refusal::ItState,
            ),
            (
                MachineFacts {
                    irq_line_waiting: true,
                    ..clear()
                },
                Refusal::Interrupt,
            ),
            (
                MachineFacts {
                    pending_exceptions: 1,
                    ..clear()
                },
                Refusal::Interrupt,
            ),
            (
                MachineFacts {
                    sleeping: true,
                    ..clear()
                },
                Refusal::Interrupt,
            ),
            (
                MachineFacts {
                    locked_up: true,
                    ..clear()
                },
                Refusal::Interrupt,
            ),
            (
                MachineFacts {
                    thumb: false,
                    ..clear()
                },
                Refusal::ThumbClear,
            ),
            (
                MachineFacts {
                    pending_exceptions: u32::MAX,
                    ..clear()
                },
                Refusal::Interrupt,
            ),
        ];
        for (facts, refusal) in cases {
            assert_eq!(machine_refusal(&facts), Some(refusal), "{facts:?}");
        }
    }

    #[test]
    fn the_stop_address_is_asked_first_and_the_it_state_before_the_rest() {
        let all = MachineFacts {
            stop_at: true,
            it_state: 1,
            irq_line_waiting: true,
            pending_exceptions: 1,
            sleeping: true,
            locked_up: true,
            thumb: false,
        };
        assert_eq!(machine_refusal(&all), Some(Refusal::StopAt));
        let all = MachineFacts {
            stop_at: false,
            ..all
        };
        assert_eq!(machine_refusal(&all), Some(Refusal::ItState));
        let all = MachineFacts { it_state: 0, ..all };
        assert_eq!(machine_refusal(&all), Some(Refusal::Interrupt));
        let all = MachineFacts {
            irq_line_waiting: false,
            pending_exceptions: 0,
            sleeping: false,
            locked_up: false,
            ..all
        };
        assert_eq!(machine_refusal(&all), Some(Refusal::ThumbClear));
    }

    #[test]
    fn handler_mode_refuses_only_a_block_that_needs_thread_mode() {
        let in_handler = BlockFacts {
            handler_mode: true,
            ..block()
        };
        assert_eq!(block_refusal(&in_handler), None);
        let needing = BlockFacts {
            needs_thread_mode: true,
            ..in_handler
        };
        assert_eq!(block_refusal(&needing), Some(Refusal::HandlerMode));
        let in_thread = BlockFacts {
            handler_mode: false,
            ..needing
        };
        assert_eq!(block_refusal(&in_thread), None);
    }

    #[test]
    fn a_block_must_end_strictly_before_the_systick_expiry() {
        // Five cycles: an expiry five cycles away is reached by the block's last cycle.
        for (expiry, refused) in [
            (Some(0), true),
            (Some(1), true),
            (Some(5), true),
            (Some(6), false),
        ] {
            let facts = BlockFacts {
                systick_expiry: expiry,
                ..block()
            };
            let want = refused.then_some(Refusal::SysTick);
            assert_eq!(block_refusal(&facts), want, "expiry {expiry:?}");
        }
        let far = BlockFacts {
            systick_expiry: Some(u64::MAX),
            ..block()
        };
        assert_eq!(block_refusal(&far), None);
    }

    #[test]
    fn a_block_must_end_strictly_before_the_next_wake() {
        // The machine is at cycle 1000 and the block takes five.
        for (wake, refused) in [
            (Some(0), true),
            (Some(1_000), true),
            (Some(1_005), true),
            (Some(1_006), false),
            (None, false),
        ] {
            let facts = BlockFacts {
                next_wake: wake,
                ..block()
            };
            let want = refused.then_some(Refusal::Wake);
            assert_eq!(block_refusal(&facts), want, "wake {wake:?}");
        }
    }

    #[test]
    fn the_cycle_arithmetic_saturates_and_never_wraps_into_a_yes() {
        // A wrapping sum would be 3, which is before the wake and would allow the block.
        let late = BlockFacts {
            cycle_count: u64::MAX - 2,
            next_wake: Some(u64::MAX),
            ..block()
        };
        assert_eq!(block_refusal(&late), Some(Refusal::Wake));
        let at_the_end = BlockFacts {
            cycle_count: u64::MAX,
            next_wake: Some(7),
            ..block()
        };
        assert_eq!(block_refusal(&at_the_end), Some(Refusal::Wake));
        // The most a block can charge is a u32, which added to a count near the top still
        // saturates.
        let long = BlockFacts {
            max_cycles: u32::MAX,
            cycle_count: u64::MAX,
            next_wake: Some(u64::MAX),
            ..block()
        };
        assert_eq!(block_refusal(&long), Some(Refusal::Wake));
    }

    #[test]
    fn the_mode_is_asked_before_time_and_systick_before_the_wake() {
        let facts = BlockFacts {
            needs_thread_mode: true,
            handler_mode: true,
            systick_expiry: Some(0),
            next_wake: Some(0),
            ..block()
        };
        assert_eq!(block_refusal(&facts), Some(Refusal::HandlerMode));
        let facts = BlockFacts {
            handler_mode: false,
            ..facts
        };
        assert_eq!(block_refusal(&facts), Some(Refusal::SysTick));
        let facts = BlockFacts {
            systick_expiry: None,
            ..facts
        };
        assert_eq!(block_refusal(&facts), Some(Refusal::Wake));
    }
}
