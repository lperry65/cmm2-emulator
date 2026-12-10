# The JIT (issue 74)

The emulator needs an x86-64 translation of the guest's code so that it can run at the board's
speed. The decision and the evidence for it are in
[decisions/0002-jit-first.md](decisions/0002-jit-first.md); the design note and the spike are kept
locally and are not in the repository. This page covers what is built so far.

## M0: the seam and the comparison harness

M0 builds no code generator. It builds what every later milestone stands on:

- A seam in `Cpu` where a translator plugs in. `Cpu::run_until_with` runs the guest's code through
  an `ExecutionStrategy`, and the strategy `Cpu::run_until`, `run` and `run_traced` use is the
  interpreter, one instruction per block. The run loop keeps its own work: the instruction limit,
  `stop_at`, the lockup check and the trace. Nothing in the core behaves differently.
- A new crate, `cmm2-jit`, over the core's public API. It has two strategies. `Stub` hands every
  instruction back to the interpreter with `Cpu::step`. `Jit` is the translating one: on Linux
  x86-64 a host module maps executable memory under the write-then-execute discipline its module
  docs state (every use of `unsafe` in the crate lives inside it), emits x86-64 for the
  data-processing instructions and for the branch that ends a block, and runs one such block over
  a machine, which the test suite checks against the interpreter instruction by instruction. A
  `BX` or `BLX` to an address with bit 0 clear is left to the interpreter, which sets EPSR.T from
  that bit. A translated `BX` or `BLX` to an odd address does not write T at all, which is
  correct only while T is 1 at block entry, so `Jit` checks at every block entry that it is.
  `Jit` also checks that nothing timed or interrupt-driven can fire inside the block, and keeps a
  cache of the blocks it has built; every instruction it does not run natively, and every moment
  the check refuses, is one `Cpu::step`. `cmm2_jit::available()` reports true on Linux x86-64 and
  false on every other host, which keeps the interpreter; the Linux x86-64 configuration sits
  behind its own `cfg` gate. Nothing in the emulator itself uses `Jit` yet: the front end still
  runs the interpreter.
- A lockstep harness, `cmm2_core::oracle::Lockstep`, which runs two machines built from the same
  firmware in lockstep, one under the interpreter and one under a JIT strategy. It compares the
  registers, the flags and the IT state, the FP registers and FPSCR, the instruction and cycle
  counts, the SysTick and DWT counters, the pending-exception count, the fault registers, the
  sleeping and running flags, the reset request, the execution priority, the masks, CONTROL and
  the mode, and the device access log after every block (one instruction by default,
  configurable), and the whole of RAM and the set of pending exceptions byte for byte every few
  blocks and at the end, because about 34 MB is too much to compare at every instruction of a
  boot. The first difference is reported with the instruction number and both values.

PRIMASK, FAULTMASK, BASEPRI, the CONTROL bits (the stack selection, the privilege bit and the FP
context bit) and the processor mode are compared too, through one read-only export,
`Processor::mask_state`. Nothing writes them through it: it exists so the harness can see what a
translated block must leave alone. Because both machines are read through that one byte, a fault
in it would make a real divergence read as equal, so the export is also pinned against a second
route: `tests/exports.rs` in `zmu_cortex_m` writes CONTROL with an instruction and reads it back
with `mrs r0, control`, which shares no code with the packing.

## Running the harness

The small programs are in `crates/cmm2-jit/tests/lockstep.rs` and need nothing but the source:

    cargo test -p cmm2-jit

That file has 36 tests: five run a program under both machines with no planted change, and the
other 31 plant one difference for every comparison the harness makes — 29 kinds of change, one of
them at two RAM addresses, and a test strategy for the stop comparison — so that removing any
single comparison turns a test red. Between them they cover a register, a flag, the IT state, the
FP registers and FPSCR, the stack pointers and PC, the instruction and cycle counts, SysTick and
DWT, the pending exceptions, the fault registers, the run's flags, a RAM byte in DTCM and one in a
memory region, an extra device access and a changed one.

The real firmware test is ignored like the core's other real-firmware tests. It runs the first 50
million boot instructions of 7.00.00b5 through both machines:

    CMM2_FIRMWARE=<path to CMM2_MMBasic_7.00.00b5.bin> \
        cargo test -p cmm2-jit --release --test firmware -- --ignored --nocapture

It prints the instruction count, the blocks, the cycle count, the device accesses and the host
time, and where in the run the core's FP lazy stacking first set CONTROL's FPCA bit — the bit the
harness compares, shown being set by the firmware's own code rather than by the test. On this
machine the run took 5.0 to 5.2 s of host time with other work on the machine at a load average
of about 3; the host time moves with how busy the machine is, and the counts do not.

That run asks for a whole-RAM comparison every 100,000 blocks, which is every 100,000
instructions there. The default is every block, and one whole-RAM comparison costs about 0.8 ms
on this machine, so the strict setting costs about 0.8 ms for each instruction of the run: the
test `real_firmware_and_the_stub_jit_agree_at_every_block_with_ram_compared_every_time`, in the
same file, runs 100,000 boot instructions with the whole of RAM compared at every block, with no
difference (100,000 blocks, 179,720 cycles, in 75.4 s and in 81.7 s on two runs).

A throttled run reports a RAM difference at the next comparison, up to `ram_every` blocks late.
The end of every run compares the whole of RAM, so a difference is never missed altogether; the
throttle costs latency, not the check. The test
`a_planted_ram_byte_is_named_at_once_with_ram_every_one_and_later_with_the_throttle`, in the same
file, plants one RAM byte and has it named at instruction 5 with `ram_every` 1 and at instruction
8 with `ram_every` 8.

## The four exports from the core

The JIT will keep its own register context and copy it to and from the `Processor` at a block
boundary; for that the core exports four small things, all of them documented in
`crates/zmu_cortex_m/NOTICE.md`:

- `Processor::set_itstate` puts back the IT state of code a JIT hands to the interpreter.
- `Processor::account_cycles` charges a block's cycles in one call.
- `Processor::catch_up_counters` charges cycles and advances DWT and SysTick in closed form, with
  the result the interpreter's per-cycle loop gives.
- `Processor::mask_state` returns PRIMASK, FAULTMASK, BASEPRI, the CONTROL bits and the mode,
  read-only, so the harness can compare them.

## What comes next

M1 translates the integer instructions and branches it can and calls the interpreter for the
rest, with the same harness as its acceptance test. M2 adds memory and the slow path for device
and code accesses, M3 time and interrupts, M4 floating point, and M5 chaining, tuning and Windows.
The interpreter stays the fallback everywhere, and it stays the oracle the harness compares
against.
