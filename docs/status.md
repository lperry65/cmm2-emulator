# Status

The detailed status of the emulator: what works, what the CPU core has had done to it, the speed
figures and which of them are measured, and the open gaps. The short version is in the
[README](../README.md).

The status list below is current to 2026-11-25. The CPU list under it includes the fifth batch of
the DSP work (`ed25797`, 2026-11-24), which came after 208c7fb; the game-run and speed figures date
from e3e8936 (2026-11-18) and have not been re-measured since. The open-issue list under "Known
gaps" is the one taken at 208c7fb (2026-11-20).

As of 2026-11-25 the emulator boots the unmodified 7.00.00b5 firmware through its first-boot setup
and a system reset to the `>` prompt and runs BASIC there. 7.00.00RC6 now boots with its own
settings layout (issue 82, level 2), and a board of either firmware keeps its settings in the new
v2 file, which names the firmware it was written for by a hash of its bytes (issue 82, level 3,
"Settings file v2" below). Progress is tracked in the GitHub issues and milestones.

## What works

- The Cortex-M7 (a vendored and changed copy of the zmu core, see "The CPU core" below) and the
  peripherals the firmware waits on, checked against the real firmware: clocks and power, the RTC,
  the flash controller (erase and program, so the options and a stored program persist), GPIO,
  USART1 as the console, the timers TIM5 and TIM16, the RNG, and the LTDC.
- `TIMER` and `PAUSE` count properly: TIM5 and TIM16 raise their update interrupts (issues 28 and
  70, see [timers.md](timers.md)). The timer clock is a fixed 240 MHz and does not follow the RCC
  (issue 76).
- The RNG is modelled ([rng.md](rng.md)), so `RND` gives different numbers from run to run, as on
  the board, and a fresh boot no longer prints a false `Error:1` (issues 22 and 46).
- Video in every mode and colour depth, with layers, blending and page flips, in an SDL window
  (`--window`) or as a PPM file (`--screenshot`).
- A USB keyboard, driven from the window through the firmware's real USB host stack, so
  `KEYDOWN()`, `INKEY$` and Ctrl-C work as on the board. The console over a terminal also works.
- An SD card on a disk image (`--sd`), in the firmware's default SPI mode.
- A board that remembers itself between runs: its firmware, its settings, the DS3231 clock chip
  and the SD card in its socket (see [the board](usage.md#the-board); `--flash` and `--sd` still
  name files of their own).
- Real-time pacing at the machine's 480 MHz clock (built; it has no effect while the host is
  slower than the machine).

## Settings file v2

Issue 82 level 3 changed what a board writes into its settings file. The format, and every rule
about what a reader accepts, are the contract in
[settings-format.md](settings-format.md); this is the short account of what shipped and why.

- **The format.** A fixed 48-byte header naming the firmware image the file was written for, then
  only the 32-byte flash rows that differ from that image, then the clock and the DS3231's state,
  then a CRC-32. A board's file is a few KB instead of the ~900 KB raw dump, and a load leaves the
  machine as the raw dump left it.
- **The gate is narrow.** A board writes v2 only when the firmware burned onto it is one that
  `Profile::identify` recognised from its bytes. A scratch run (`--firmware`) keeps the raw layout,
  and so does a board whose layout was named for an image I cannot recognise: a named layout is an
  assumption, and the header states the image as fact.
- **The hash is the gate.** The header holds the length of the image and its SHA-256. `sha2` is the
  one dependency this added, and CI builds and tests with `--locked`, so `Cargo.lock` carries it. A
  file whose header does not name the image running is refused, with the length of both images and
  the first 12 hex digits of each hash, and a release is named only where the hash itself matches: a
  file lying about its length cannot tell me which firmware to burn.
- **The migration.** The first board start that finds an old raw file loads it as v1 and then writes
  v2. The raw bytes are kept first, beside the file, at `<name>.v1` or the next free name of
  `<name>.v1.2` to `<name>.v1.99`. A copy is written to a temporary file and hard-linked into place,
  so a name that appears in the gap is never replaced; a name that holds a link, a directory or
  anything else that is not a plain file is refused; a plain file whose bytes cannot be read is left
  exactly as it is, the backup goes to the next name, and that is said on standard error; the copy
  is made with the mode of the file it copies, narrowed by the umask, and without its setuid, setgid
  or sticky bits; and a copy whose bytes are already there exactly is reused rather than written
  again. A refusal writes nothing, and a copy that is kept is never deleted.
- **The bound on size.** The longest file either format can be is a fact about the format, not about
  the file: 1,146,990 bytes. Anything larger is refused on its size before a byte of it is read, in
  every run, scratch runs included.

## The game run

Galactic Raiders, the game I am writing for the CMM2, loads and draws all its sprites and colours
(my report). It is far too slow to play yet (speed, issue 74).

It used to stop at an ARMv7E-M DSP instruction that the core did not have, at 0x08146b6c. An
earlier reading took that instruction as UQADD8. It was UQSUB8 (A7.7.210), and the whole DSP
extension was missing, not one instruction (issue 77). All five batches of the work on it are
committed (see "The CPU core").

I tested commit aafbce9 (2026-11-18): it ran through a pty, with a card built
from the game's real files, and no keys were sent to the game. The game ran for the whole 470 s of
host time with no fault trap and no error line other than the quit-key line, and the run was ended
with the quit key. On the emulated clock the game printed `sheet loaded ms=335.3`,
`raiders loaded ms=363.5` and `startup_load_ms=1571.3`. On the board I measured 751 ms for a 1 MB
`LOAD DATA` and 1,740 ms for the whole start-up (issue 70).

I do not know that the emulated figures measure the same things as the board's. If they do, the
emulator is faster than the board in emulated time, which would fit the missing memory wait states
(issue 65); that is a hypothesis on issue 77 and I have not checked it. My reading of why it
differs from the empty `FOR` loop in "Speed" below, where the emulated machine is slower than the
board: that figure compares CPU cycle counts on a loop that runs in fast memory, and the load
figures involve SDRAM and file reads, so they are different measurements. That is a reading, not a
measurement.

A screenshot at the end of the run showed the HUD (`SCORE 000300`, `HI 020000`,
`WAVE 3`), a starfield, six empty outline boxes and a white dot, which looks like the game's demo
or attract mode (my reading; I did not check the game's code). I make no claim about whether the
boxes are the game's own.

My own first run returned straight to the shell. The fix for silent ends is in (issue 71,
closed): every end of a live run now says why. I still do not know what ended that first run, and
the issue says it was not reproduced.

## The CPU core

The core is my changed copy of zmu, and the changes are listed in
`crates/zmu_cortex_m/NOTICE.md`, which is the detailed record; the decision to use it is
[decisions/0001-cpu-engine.md](decisions/0001-cpu-engine.md). This is the short list of what it
has now, from the commits and that file.

Checked against the ARMv7-M manual since the first boot:

- Exceptions that arise while another is entered are derived exceptions as the manual has them. An
  exception entry counts 12 cycles and a tail-chained entry 6 (the 6 is ARM's figure for the
  Cortex-M3 and M4, which I have not verified for the M7).
- A lockup is a state of its own with the priorities the manual gives, and a reset loads the
  vector table from a boot address.
- SMULL, which multiplied unsigned, is fixed (issue 64).
- Alignment UsageFaults are modelled (8260358, issues 68 and 67, closed): the instructions that
  always fault on an unaligned address do so, LDR, STR, LDRH, LDRSH, STRH and TBH only with
  `CCR.UNALIGN_TRP` set, the fault is precise, and `CFSR.UNALIGNED` is recorded, with escalation
  to a HardFault. The same commit stops the DWT cycle counter in sleep unless `DBGSLEEP_D1` is
  set (the emulator does not sleep on WFI yet, issue 72) and fixes two reset-related bugs.

The ARMv7E-M DSP extension and the base instructions that were missing (issue 77, in five
batches; batches 1 to 4 are commits 001a7bf, aafbce9, 8fc5d97 and e3e8936, and the last batch
adds the floating-point instructions; the core fixes in the last bullet are from 4bd964d):

- The 36 parallel add and subtract instructions; QADD, QSUB, QDADD and QDSUB; SMMUL, SMMLA and
  SMMLS with their R forms; USAD8 and USADA8; SXTB16, SXTAB16, UXTB16 and UXTAB16; SSAT16 and
  USAT16 (they used to decode as SSAT and USAT, so they ran with a wrong result); SMULW and SMLAW;
  SMUAD, SMUSD, SMLAD and SMLSD with their X forms; SMLALD and SMLSLD; SMLALBB, SMLALBT, SMLALTB
  and SMLALTT; UMAAL; and LDMDB, also written LDMEA.
- The floating-point additions, the last batch: VMLA, VMLS, VNMLA and VNMLS in F32 and F64; VCVTB
  and VCVTT between half precision and single or double precision, both directions; and FLDMX and
  FSTMX, the odd-word-count forms of VLDM and VSTM.
- Each batch was compared with an independent emulator (Unicorn, which is QEMU underneath) and with
  an independent hand-derived model (issue 77). One difference is left on purpose: for SMLAD I
  follow the manual's rule for the Q flag, which differs from the older QEMU inside Unicorn
  (details in NOTICE.md). Real silicon was not available to decide it.
- Decodes that ran wrong are fixed. CSDB and the unallocated hints no longer decode as a branch,
  and every DBG option executes as a NOP. The unprivileged loads and stores (LDRT, LDRBT, LDRHT,
  LDRSBT, LDRSHT, STRT, STRBT and STRHT) exist; the core has no MPU model, so they act as
  ordinary accesses. A coprocessor instruction for a coprocessor other than 10 and 11 raises
  NOCP, and CDP is no longer decoded as MCR. MSR and MRS refuse their UNPREDICTABLE shapes.
- The local exclusive monitor is modelled: LDREX tags the word, STREX passes only to the tagged
  word, and CLREX, exception entry, exception return and reset open the monitor. Before, STREX
  always succeeded.
- Core fixes (commit 4bd964d): the IT state after an exception return (issue 79), the order of
  the write back in LDM before a load of PC (issue 80), SP bits 1:0 read as zero and ignore
  writes (issue 78, ARM B1.4.1), and one cycle rule for LDM, LDMDB and POP (1 + N, plus 3 for a
  load of PC).

What is still missing: an MPU model, and the Device and Strongly-ordered memory types, as the
core has none.

## Speed

Speed is the main thing that is not done. The full profile - how I measured, where the host time
goes, ten things I looked at and what each was worth, and what I could not measure - is
[speed.md](speed.md). These are the headline figures, and which of them I measured:

- Measured: the core runs about 54.5 million instructions a second at the prompt (2026-11-13,
  release build; [usb-host.md](usb-host.md) section 12), and about 24 to 25 million in the BASIC
  interpreter (`FOR i=1 TO 100000:a=a+1:NEXT`, a quiet machine; the working is in
  [speed.md](speed.md) section 2).
- Estimated, not measured: the board runs about 220 million instructions a second (zmu's cycle
  estimate, as in [checkpoint-iteration-3.md](checkpoint-iteration-3.md)). By that estimate the
  host is about four times too slow. That "about four times" is an estimate from instruction
  counts.
- Measured on a program: an empty `FOR` loop of 400,000 iterations takes 255.7 ms on the emulated
  machine's clock (read with `TIMER`, on 2026-11-14), and the board takes 44.944 ms for 100,000
  (my measurement on the board, issue 70). So the emulated machine takes about 1.4 times as long
  as the board on that loop. This compares the machine's clock with the board's, not the host's
  speed.
- Pacing: one boot run (200 million instructions, an unpaced `--run` of the first-boot text) took
  about 6 s of CPU time on 2026-11-14, on a loaded machine. That is slower than the 70 to 77
  million a second that I measured for the boot in [speed.md](speed.md) section 2, so the two
  disagree, and I do not know which is right.

I decided on 2026-11-14 to build an x86-64 JIT directly, with no interim steps, because the
interim steps (an estimate of about 2.7 to 2.8 times together; two of the five were measured on
prototypes; the working is in [speed.md](speed.md) section 4.8) cannot reach the board's speed. See
[decisions/0002-jit-first.md](decisions/0002-jit-first.md) (issue 74).

The JIT study is done (2026-11-18): a design note and a spike exist locally and are not in the
repository. Its recommendation is a hand-written x86-64 emitter behind a block IR that does not
depend on the host, with the interpreter as the fallback; Cranelift stays an option for aarch64.
The recommendation and the nine questions it left are on issue 74, and I answered all nine there on
2026-11-25. The answers keep the hand-written emitter and narrow the host to Linux x86-64 for now,
with nothing built now that rules out Windows x86-64 or an ARM host later. On floating point the
answer goes against the study's recommendation: exact-but-slow is not good enough to ship, so
native SSE2 floating point with Arm's exact results is part of milestone 4. I have built M0, the
seam and the comparison harness: the interpreter and a JIT strategy run the same firmware in
lockstep and are compared. I have built M1 too: `cmm2-jit`'s `Jit` strategy translates the
data-processing instructions and the branches, checks at every block entry that nothing timed or
interrupt-driven can fire inside the block, keeps a cache of blocks that it drops when their
bytes change, and hands every other instruction back to the interpreter. The first 50 million boot
instructions of 7.00.00b5 and of 7.00.00RC6 run under it with no difference from the
interpreter, and about 63 and 65% of them run natively. M1 makes no claim about speed, and the
emulator itself still runs the interpreter. Loads and stores, memory and device access, time and
interrupts, and floating point are for milestones 2 to 4. A later step of this milestone adds the
multiplies and divides once their cost is shown to be fixed. [jit.md](jit.md) has the
measurements.

## Windows

The project is cross-platform Rust. I have built and run it on Linux only so far (CI runs on
Ubuntu). Windows is planned (issue 75): several parts of the front end are Unix-only now (the
signal handling, the terminal's raw mode, file locks and `/proc`), and the SDL2 build and a
Windows CI job are not done. The JIT design has to weigh portability for the same reason.

## Memory timing

A load or a store costs what the memory it reaches costs (issue 65, in part). The protection table
as the firmware writes it says what is cached; the data cache is modelled by its tags, with the
way that a full set gives up picked by one counter for the whole cache; a line arrives in four
parts, the wanted one first, and the next line is started when the memory is done with the one
before. The SDRAM's time for a line comes from its controller's registers and clock, with one
measured figure for the way from the core and back; flash's and SRAM's are measured on the board.
Values never change, only time. The code is in
`crates/cmm2-core/src/data_side.rs`, and its tests compare the model, fed at the board's own pace,
with what `tools/timing` measured on the board, row by row, naming the rows that stay out. Not
among those rows: the loops and the DTCM, the copies from one block to another, blocks of 4 KB
and less, the loads of AXI RAM, and in `MODE 8,12` the whole pages, and the loads by their size
and the chases of the shown page.

The display takes its share of the SDRAM (`data_side/display_bursts.rs`). From the registers of the
LTDC, each layer in the SDRAM asks for a burst of 128 bytes each time it has shown as much, in the
lines of its window. RM0433 gives only the size of the FIFO and of the burst; that a layer asks as
soon as a burst fits, that both ask at the same moment, that layer 1 goes first then, and that the
core's turn is one access are choices here, which the manual does not say. A burst keeps the memory
busy and can close the row the core had open, and the two take turns when both wait, as the AXI
interconnect does with masters of equal priority. No figure of the board's goes into it. Its share
is compared with the board in `MODE 8,12` only. There, on blocks of 64 KB and more, plain stores
come out 2 to 4% quicker than on the board, stores of one word a line 6 to 11% quicker, chases that
miss at strides of 32 bytes and more 6 to 14% quicker, and the chases of 256 KB at a stride of 4
bytes 15 to 20% slower; the loads of the array and the page by their size lie between 11% quicker
and 2% slower, and the shown page's `ldr` is 9% quicker. In `MODE 1,8` the layer is in the AXI RAM,
whose figures are the board's own with the display at work, so nothing is added there.

The whole programs do not agree with the board yet, because the instructions' own costs are still
flat. Not modelled:

- the instruction fetch and the instruction cache;
- lines that the core fetches ahead on a wrong guess (most likely a load begun past the end of a
  loop, which I have not proved); without them a block that fits in the cache can miss for longer
  than on the board;
- the display's FIFOs: a layer reads ahead of the picture by what its FIFO holds, and fills it
  before a frame, where here a burst reads what has just been shown;
- a burst that is asked for and still waits for the memory when what the display reads changes
  (a new address, a new mode or a new pixel clock): it is dropped, where the controller would
  finish it;
- a change of the SDRAM's settings or of its clock: it counts from the next access on, also for
  the bursts that were due before it;
- exception stacking and unstacking, the lazy saving of the floating-point registers and the
  vector reads, which wait for nothing;
- memories that work at the same time: the bus here does what it was given in order, so work
  for one memory waits for the work before it on another (a load from the AXI RAM behind a store
  to the SDRAM), and with the display that wait is longer;
- stores out of the order of their addresses: each is charged as a write of its own. The
  firmware copies a page so, and on RC6 that comes out 28% slower than on the board in `MODE 1,8`
  and 16% slower in `MODE 8,12`;
- DMA other than the display's reads, and `DSB` waiting for the stores still on their way;
- a load on its own from the AXI RAM, which costs more than one in a stream;
- the way from the core to the SDRAM and back, for a load that is not cached;
- SRAM4, the backup RAM, and SRAM or flash that is not cached, which cost nothing; SRAM3 is given
  the figures of SRAM1 and 2;
- the cost of a store to a held line by its size and by where it goes: on the board, a word
  stored to each line of a held 4 KB block takes about twice what it takes on the DTCM, and
  byte and halfword stores take about half; the emulator charges all of them the same;
- dynamic read allocate mode (which `ACTLR.DISRAMODE` turns off): on a long run of stores that
  miss, the core can stop allocating lines; here it always allocates;
- PLL2's fraction latch.

## Known gaps

The open issues, listed at 208c7fb and corrected since for the ones that have closed, from
`gh issue list --state open --limit 100`:

- Speed and timing: 74 (the JIT), 15 (the speed of the machine's bus path), 16 (zmu fidelity gaps
  found while integrating), 65 (memory wait states: data accesses are timed, see "Memory
  timing"), 72 (WFI never sleeps), 76 (timer clocks do not follow the RCC).
- The CPU core: 59 (zmu follow-ups after dec44de, to check against the ARMv7-M manual), 17 (readable
  disassembly in the trace).
- Console and input: 66 (console input arrives faster than the baud rate), 48 (pasted lines are
  joined), 47 (a hard fault on `ESC O D`, the SS3 left arrow), 53 (USB
  mouse), 54 (gamepad), 81 (the live-run end line: the cursor tracker cannot know where an escape
  moves the cursor, and the window-closed end has no end-to-end test).
- Storage and the board's state: 63 (SPI3 for the SD card, `OPTION SD TIMING FAST`), 44 (a host
  folder as the SD card), 41 (the guest's 32-byte write into the firmware region of flash: the
  firmware's own first-start write, which the settings file now keeps, so only whether the
  hardware would accept that write remains).
- Window and platform: 39 (scaling, full screen and aspect controls), 75 (Windows).
- Firmware and end-to-end: 82 (support for firmware versions: 7.00.00b5 and 7.00.00RC6 have
  settings layouts, 8.00.00b2 and any other release do not), 57 (firmware 5.07, the version the
  Gen 2 shipped with), 49 (run Galactic Raiders as an end-to-end test: a run goes on for minutes
  with no fault, but the hash test is not done).
- Not in an issue: sound (the DAC) and a GDB option (the vendored core has a GDB server, but the
  front end does not start it).

Two more came out of the list today. **77**, the ARMv7E-M DSP extension and the base instructions
that were missing, closed on 2026-11-25 with all five batches in; that work is recorded under the
CPU core above, with its commit hashes and the independent emulator each batch was compared
against. **62**, the keyboard follow-ups left by the review of the #61 fixes, closed on
2026-11-26: all four items are fixed, each with a test that names the scenario it came from.

Issue 25 (boot to the MMBasic idle loop) closed on 2026-11-26, and measuring it corrected this
document and [boot-trace.md](boot-trace.md). The test is `real_firmware_settles_in_the_idle_loop`
in `crates/cmm2-core/tests/boot.rs`: it boots each image to the prompt, warms up five million
instructions (the firmware may wait a whole frame before the loop), and requires each of that
image's two loop heads at least 10 times in a 4,000-instruction window. The loop is per-image -
b5's heads are `0x0807A7EC` and `0x0809A352`, RC6's `0x08078400` and `0x08098870`, and neither
image's heads occur in the other. Its body polls
`USART1_CR1` (toggling `RXNEIE`) and the RTC once
per iteration; `TIM5_CNT`, `GPIOH_IDR` and `GPIOD_IDR` are read once per ~1 kHz tick by the
interrupt path, 37 (or 36) times per 8 million instructions, **not** by the loop, which is what the
issue and both documents had said. The tables are in [boot-trace.md](boot-trace.md) under "The idle
loop at the prompt". Its third point - how much faster peripheral reads need to be - is answered in
[speed.md](speed.md) section 4.7: the peripheral models are below 0.5 percent of host time in every
profile, so the cost to chase is the memory path, issue 65.

## Target

- Colour Maximite 2 Generation 2: STM32H743 (Cortex-M7, 480 MHz), 32 MB SDRAM, LTDC video.
- Official MMBasic firmware: my target is 7.00.00RC6 (`MM.VER` 7.000056), the firmware my board
  runs now. 7.00.00b5 (`MM.VER` 7.000005) is still supported. b5 and RC6 have settings layouts.
- CMM2 only. PicoMite emulation is out of scope for now.
