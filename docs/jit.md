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

The first 36 tests in that file run the stub: five run a program under both machines with no
planted change, and the other 31 plant one difference for every comparison the harness makes — 29
kinds of change, one of them at two RAM addresses, and a test strategy for the stop comparison —
so that removing any single comparison turns a test red. Between them they cover a register, a
flag, the IT state, the FP registers and FPSCR, the stack pointers and PC, the instruction and
cycle counts, SysTick and DWT, the pending exceptions, the fault registers, the run's flags, a
RAM byte in DTCM and one in a memory region, an extra device access and a changed one. The other
26 tests in the file run `Jit` (see M1 below).

The real firmware tests are ignored like the core's other real-firmware tests. Three of them run
the stub, and the first runs the first 50 million boot instructions of 7.00.00b5 through both
machines, one under the interpreter and one under the stub:

    CMM2_FIRMWARE=<path to CMM2_MMBasic_7.00.00b5.bin> \
        cargo test -p cmm2-jit --release --test firmware -- --ignored --nocapture \
        stub_jit_agree_for_fifty

That command selects that one test. It prints the instruction count, the blocks, the cycle count,
the device accesses and the host time, and where in the run the core's FP lazy stacking first set
CONTROL's FPCA bit — the bit the harness compares, shown being set by the firmware's own code
rather than by the test. On this machine the run took 5.0 to 5.2 s of host time with other work on
the machine at a load average of about 3; the host time moves with how busy the machine is, and
the counts do not.

That run asks for a whole-RAM comparison every 100,000 blocks, which is every 100,000
instructions there. The default is every block, and one whole-RAM comparison costs about 0.8 ms
on this machine, so the strict setting costs about 0.8 ms for each instruction of the run: the
test `real_firmware_and_the_stub_jit_agree_at_every_block_with_ram_compared_every_time`, in the
same file, runs 100,000 boot instructions with the whole of RAM compared at every block, with no
difference (100,000 blocks, 179,720 cycles, in 75.4 s and in 81.7 s on two runs).

A throttled run reports a RAM difference at the next comparison, up to `ram_every` blocks late.
The end of every run compares the whole of RAM, so a difference is never missed altogether; the
throttle costs latency, not the check. The test
`a_planted_ram_byte_is_named_at_once_and_later_with_the_throttle_under_the_stub`, in the same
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

## M1: the translating strategy

M1 makes `Jit` choose blocks, run them natively and hand back to the interpreter, and it checks
the result against the interpreter on the real firmware. It makes no claim about speed: the
emulator still runs the interpreter, and the host times below include the interpreter's own
machine and every comparison, so they say nothing about how fast translated code runs.

**What is translated.** The data-processing instructions (`MOV`, `MOVW`, `MOVT`, `MVN`, `ADD`,
`SUB`, `RSB`, `ADC`, `SBC`, `AND`, `ORR`, `EOR`, `BIC`, `ORN`, `TST`, `TEQ`, `CMP`, `CMN`, the
shifts and `NOP`), and the branches `B`, `B<cond>`, `BL`, `BX`, `BLX` (register) and `CBZ` and
`CBNZ`, each of which ends its block. A form that names SP or PC as an operand is not
translated. Everything else is the interpreter's: loads and stores, multiplies and divides,
`PUSH` and `POP`, the system instructions, floating point, and every instruction inside an IT
block. A fetch from DTCM, from a device window or from unmapped space is not translated either:
no counter sees a store to DTCM, so a block there could not be invalidated. A block holds at most
32 instructions.

**The entry check.** Before every block the strategy looks at the machine, and if any one of
these is true, the next instruction is one interpreter step instead:

- the run set a stop address;
- the IT state is not zero;
- an interrupt line is waiting, an exception is pended, or the core is asleep or locked up;
- EPSR.T is clear, because a translated `BX` to an odd address does not write T;
- the block holds a `BX` or `BLX` with a register and the core is in handler mode, because such
  a branch can be an exception return, which only the interpreter does;
- the block's cycles could reach the SysTick counter's next expiry;
- the block's cycles could reach the next time a device wants to be ticked.

The last two make the interpreter take the event at the instruction where it happens. Each step
is counted against the first of these that was true.

**The cache and invalidation.** The cache holds a block per guest address, and each entry records
the generation of the machine's memory it was built under. The generation moves on every write the
memory map takes, except to DTCM, and on every change to flash. A change of generation drops the
whole cache. Each translation takes a region of the 4 MiB pool (192 bytes an instruction and 16
over, rounded up to whole 4 KiB pages, so a block of 32 instructions takes two pages and a short
one takes one), and a flush frees no page, so a pool that fills is replaced by a new mapping (a
rotation; the b5 boot run averages about 1,027 translations to one), which drops the cache too,
because the old slots mean nothing in the new mapping. A flush never unmaps anything: the old
mapping goes at a rotation, when the host refuses memory (the pool is dropped) and when the `Jit`
is dropped. There is one place that drops the cache, so that a finer rule can replace it.

**The per-instruction fallback.** A block that reaches an instruction it does not translate runs
the part before it natively, and the interpreter steps that instruction on the next call. A block
longer than the number of instructions the run has left is stepped, so that a native block never
runs past a point the caller looks at. A `BX` or `BLX` to an address with bit 0 clear is stepped,
because the interpreter sets T from that bit.

**`available()`.** `cmm2_jit::available()` is true on Linux x86-64 and false everywhere else. On
another host `Jit` steps every instruction, as `Stub` does, and its counters say so. On Linux
x86-64 the host may still refuse executable memory: `Jit` is then the interpreter for the rest of
the run (`Jit::is_interpreter()` says so).

**What it counts.** `Jit::counters()` gives the translations, the native blocks and instructions,
the interpreter steps by reason (an uncovered instruction, a bail, the run's budget, the refusal
of memory, and each term of the entry check), the cache flushes, the pool rotations, and the time
spent in the pool and in the emitter. The native instructions and the steps always add up to the
instructions run, and `internal_errors` (blocks the code got wrong) is always zero; every run of
the tests checks both.

### Running the acceptance tests

The runs on the real firmware are ignored. They need `CMM2_FIRMWARE` (7.00.00b5) and
`CMM2_FIRMWARE_RC6` (7.00.00RC6):

    CMM2_FIRMWARE=<b5 path> CMM2_FIRMWARE_RC6=<RC6 path> \
        cargo test -p cmm2-jit --release --test firmware -- --ignored --nocapture

That runs the three tests for the stub and the six for `Jit`. To run only the six for `Jit`, add
the filter `under_the_jit` after `--nocapture`; no other test has it in its name. There are three
kinds, and each of the six prints a line of what the strategy did:

- the first 50 million boot instructions at a block of 32, with the whole of RAM compared every
  100,000 blocks (3.2 million instructions), on each image;
- 100,000 boot instructions with the whole of RAM compared at every block, at a block of 32 on
  each image and at a block of 1 on 7.00.00b5;
- the planted RAM byte, named at instruction 5 with `ram_every` 1 and at 8 with `ram_every` 8 at
  a block of 1, and at 160 and 256 at a block of 32.

Each asserts that the run agrees with the interpreter, that `internal_errors` is 0, that the
counts add up, and that native blocks ran. The 50 million runs also assert that the pool rotated
and the cache was flushed, so the real firmware exercises both. The loop that stores in every
turn (below) is in `crates/cmm2-jit/tests/lockstep.rs`, with a 20,000-instruction check that
runs with the ordinary tests and a 20-million-instruction measurement that is ignored and needs
no firmware:

    cargo test -p cmm2-jit --release --test lockstep -- --ignored --nocapture twenty_million

### What I measured

All of these ran on 2026-12-21 on a 12-core machine with other work on it at a load average of
about 2. The counts did not move between runs and the host time did, as in M0. None of the
runs showed a difference from the interpreter.

| Run | Instructions | Native share | Translations | Flushes | Rotations | Host time |
|---|---|---|---|---|---|---|
| 7.00.00b5, block 32 | 50,000,000 | 63.3% (31,663,697) | 130,437 | 149,624 | 127 | 3.4 s |
| 7.00.00RC6, block 32 | 50,000,000 | 64.7% (32,335,082) | 135,260 | 151,716 | 132 | 3.3 s |
| store loop, block 32 | 20,000,000 | 70.7% (14,147,729) | 7,670,453 | 5,462,035 | 7,490 | 47 s |

The stub's run of the same 50 million b5 instructions took 5.9 s at a load average of about 2;
the M0 run above took 5.0 to 5.2 s at about 3. Both are host times at different loads: the counts
do not move and the host time does. That is the cost of the stub and the comparisons, not a
measure of the JIT, which here runs next to the interpreter.

The native share is a number I report; M1 does not depend on it. It is the share of the first 50
million instructions of each boot, which include the firmware's first-boot wait, so it describes
that stretch and not BASIC in general; I have not measured how much of the stretch is the wait. In
the boot runs 17.9 million of the 50 million instructions on b5 were interpreter steps for an
uncovered instruction (17.2 million on RC6), and another 0.4 and 0.5 million were stepped because
the block was longer than what the run had left. The entry check refused 5,144 blocks on b5 and
5,774 on RC6, mostly for an IT state (3,978 and 4,258) or for handler mode (926 and 1,214). I have
not broken the uncovered steps down by instruction. At a block of 1, 37.7% of 100,000 boot
instructions were native, and at a block of 32, 57.3%: those runs are the first 100,000
instructions only.

The pool and the emitter, from the same two 50 million runs: the time in the pool was 0.23 s,
which is 6.6 to 7.2% of the host time, and 1.73 microseconds for each translation, against 1.63
microseconds for each translation in the emitter. I had set two limits to watch: pool time above
about 10% of host time, or pool cost for each translation above about twice the emit cost. The
boot runs are under both.

The store-heavy workload is a guest program that never ends and stores three words to AXI SRAM
in every turn, between runs of ALU instructions
(`STORE_LOOP` in `crates/cmm2-jit/tests/lockstep/programs.rs`). I chose it because both machines
then run the same code with no input to keep in step: typing a BASIC program through the console
would mean delivering the same keystrokes to both machines at the same cycle. Every store is
the interpreter's and moves the generation, so every turn translates its four blocks again,
which is the worst case for the pool and for the cache. In 20 million instructions it made
7,670,453 translations and 7,490 rotations. The pool took 13.1 s of the 47.4 s of host time,
27.5%, and 1.70 microseconds for each translation, against 1.56 for the emitter. So the share
crosses the first limit and the cost for each translation stays under the second. The share is of
a host time that includes the interpreter's machine, so it would be higher with the translator
alone. That puts packing translated code into dual-mapped pages on the list for M5; the boot
runs alone would not have.

The two planted-byte tests took 0.6 s together. The 100,000-instruction runs took about 2.5 s at
a block of 32 and 77.6 s at a block of 1, where the stub took 78.6 s: the whole-RAM comparison at
every block is nearly all of that time.

## What comes next

M2 adds memory and the slow path for device and code accesses, M3 time and interrupts, M4
floating point, and M5 chaining, tuning and Windows. Until M1 to M3 pass their acceptance runs the
emulator does not use `Jit`. The interpreter stays the fallback everywhere, and it stays the
oracle the harness compares against.
