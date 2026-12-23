# Timing programs

Four BASIC programs that measure what things cost on a Colour Maximite 2: instructions, memory and
plain BASIC. I run them on the board and in the emulator and put the two files side by side.

| Program | What it measures |
| --- | --- |
| `tm_facts.bas` | nothing: it reads how the caches, the memory protection and the flash are set up |
| `tm_core.bas` | instructions, in cycles |
| `tm_mem.bas` | reads, writes and copies by memory, width, size and stride, in cycles |
| `tm_basic.bas` | loops, sums, `MEMORY SET`, `MEMORY COPY`, `PAGE COPY`, `SAVE DATA` and `LOAD DATA`, in microseconds |

## Running them

**`RUN` puts a program in the program memory, as it always does, so it replaces the program that is
stored there.** Save yours to the card first.

Copy the four `.bas` files to the SD card, go to that folder, and run one at a time:

    RUN "tm_facts.bas"
    RUN "tm_core.bas"
    RUN "tm_mem.bas"
    RUN "tm_basic.bas"

Each shows its lines on the console and writes the same lines to a file of its own name, such as
`tm_core.csv`, in the same folder. An older file of that name is written over. A program that has
finished says that its file is written. The display changes mode and shows rubbish on the way, and
goes back to the mode it was in.

To run them in the emulator, put them on a card image and do the same.

What they write to: `tm_facts` writes to no register. `tm_core` and `tm_mem` switch the cycle
counter on and put its control registers back. The counter's lock (`DWT_LAR`) is left open, which
changes nothing else. `tm_mem` writes to its own arrays, to pages 0 and 3 of the display mode, and
to a buffer on the stack. `tm_basic` writes to its own array, to page 3, and to `tm_basic.dat`,
which it deletes. None of them writes to the flash, does cache maintenance or touches the protection
table, and a program checks each block of memory against the memories there are before it uses it.

`tm_basic` stops if there is a `tm_basic.dat` in the folder already, and does not touch it. If a
run of `tm_basic` was interrupted, the file is what that run left: `KILL "tm_basic.dat"` and run it
again. If it is yours, rename it first.

`tm_core` or `tm_mem` stops with "the code is at ... of a cache line" when it was edited, or runs on
a firmware that puts it somewhere else. The measured loops have to start on a cache line. Put the
number it gives in `PROGRAMS` in `build.py`, build again, and run it again, as the size can change
by a few bytes. `tm_facts` measures nothing and goes on from any place.

## Comparing

    python3 compare.py board/tm_core.csv emulator/tm_core.csv

gives one table: mode, kernel, memory, size, stride, the cost of one operation in the first file and
in the second, and the first divided by the second. If a file is cut or has no result, a line is
missing, or the firmware or the format is not the same in both, it says so and gives no table. If
the code, an array or a page was at another address in the other file, a `note:` line above the
table says so. A cost that is zero or less measured nothing: it shows as `<=0`, and the ratio as
`none`.

## The lines of a file

| Line | Meaning |
| --- | --- |
| `FORMAT,2` | the version of this format |
| `PROGRAM` `UNIT` `FIRMWARE` `CPU` `DATE` | the program, the unit of its figures, `MM.INFO(VERSION)`, the clock in Hz, the date |
| `CODE,<address>` | where the CSUB ran |
| `ARRAY,<name>,<address>` | where an array of the program is |
| `MODE,<mode>` | what follows was measured in this mode: `8.12` is `MODE 8,12` |
| `PAGE,<n>,<address>` | where a display page is |
| `RESULT,<program>,<kernel>,<memory>,<size>,<stride>,<operations>,<n_low>,<n_mid>,<n_high>,<2n_low>,<2n_mid>,<2n_high>` | the figures of one measurement |
| `FACT,<name>,<address>,<value>` | a register or an address, in hexadecimal |
| `NOTE,...` `STOPPED,...` | something was left out, or the program gave up |
| `END,<count>` | the last line, with the number of `RESULT` and `FACT` lines |

Each is measured with N turns and with 2N, sixteen times each. `n_low`, `n_mid` and `n_high` are the
lowest, the middle (the eighth of the sixteen) and the highest run of N turns, and `2n_low`,
`2n_mid` and `2n_high` the same of 2N. They are whole runs, as measured, with nothing taken off.

The cost of the `operations`, all together, is `2n_mid` less `n_mid`: what is around the loop is in
both and drops out. Divide for the cost of one. `compare.py` does both.

The middle, because the display reads its memory during most of a frame. Where a block is in memory
that the display reads, those reads are part of what it costs, and so part of the middle run; a run
that met few of them is not the usual one. N and 2N are both taken from the middle, as the middle of
one less the lowest of the other would count those reads twice. The lowest and highest are there to
show how far the runs of one length are apart: how much a figure can be disturbed.

A short measurement can fall as a whole in the time between two frames, when the display reads
nothing, and then the three figures of N agree with each other, and so do the three of 2N, and
nothing shows it. So a short figure for `axi` or `shown` that is out of line with its neighbours is
worth a second run of the program.

A whole-page line is a long run, about a third of a frame or more on the board, so a run of 2N takes
in the time between two frames more often than one of N does. I estimate that this moves such a
figure by a few per cent at most. If one run of N and one of 2N together take about a whole number
of frames, all sixteen see the same part of the frame, and the three figures of N agree with each
other, and so do the three of 2N.

Interrupts stay on. A run longer than a millisecond always has a timer interrupt in it. The serial
console sends by interrupt too, at 115200 baud, about one character every 87 us, so a program waits
40 ms before each measurement for the lines before it to be sent.

A kernel's figure still has its loop in it. The loop to take away is:

- `loop_empty` for all of `tm_core`: a subtraction and a taken branch, once a turn. `b_taken`,
  `bcc_taken`, `bcc_not`, `it_true` and `it_false` have one compare a turn as well, `bcc_same` and
  `bcc_alt` an exclusive or, `bcc_rand` and `bcc_rand_same` three of them and an and, and the
  `vsqrt_*_dep` one register move.
- `loop_chase` for `chase`: what is left is the load, and the wait for it. One operation of
  `loop_chase` is one turn, with four steps, and one operation of `chase` is one load, so take it
  away once for each four loads.
- `loop_seq` for `ldrb`, `ldrh`, `ldr`, `ldrd`, `vldr64` and the same stores, once for each 64
  bytes, and for `str_line`, once for each 256. It is one addition to step on, a subtraction to
  count the groups, an `itt` and its two instructions to go back to the front, a subtraction to
  count the turns, and the branch.
- `ldm8` and `stm8` have the same without the addition, as the instruction steps on by itself. Take
  `loop_seq` away as a bound.
- `copy_ldr` has one addition more than `loop_seq`, and one more in the block that goes back to the
  front, as there are two places to keep. `copy_ldm` has that last one and no additions.

On the real chip two instructions can go together, so a loop does not always add its own cost.
Where a figure and its loop are close, take the difference as a bound.

### Kernels of tm_core

One operation is one instruction, except where it says so. In a `_dep` kernel each instruction
needs the result of the one before, and gives the latency. In an `_ind` kernel it does not, and
gives the rate.

| Kernel | One operation |
| --- | --- |
| `loop_empty` | one turn of the loop |
| `add` `mul` `mla` `umull` | the instruction. `mla_dep` goes through the sum, `umull_dep` through the low word |
| `add_lsl_dep` `add_lsl_ind` | an add with an operand shifted by 3; `_dep` goes through the shift |
| `lsl_reg_dep` | a shift by a register |
| `udiv_small` `udiv_large` | 7 / 3, and &HFFFFFFFF / 1 |
| `b_taken` | a branch over one instruction |
| `bcc_taken` `bcc_not` | the same with a condition, always and never taken |
| `bcc_same` `bcc_alt` | one turn of the same loop, with one branch in it that is always taken, or taken every other time |
| `bcc_rand_same` `bcc_rand` | one turn of the same loop, with one branch in it that is always taken, or taken or not on a pseudo-random bit |
| `call_ret` | `bl` and `bx lr` |
| `it_true` `it_false` | an `itt` and its two adds, carried out or not |
| `ldr_use` `ldr_nouse` | a load from the stack and an add, which uses it or does not |
| `push_pop` | a push and a pop of four registers |
| `vadd` `vmul` `vmla` `vdiv` `vsqrt` | in doubles (`f64`) and singles (`f32`) |
| `cvt_i32_f64` | integer to double and back: two moves and two conversions |
| `line_8k` `line_48k` | an add of straight-line code of that length: against `add_dep` it is the cost of fetching |

`bcc_alt` against `bcc_same` shows what a changing branch costs. If the branch predictor learns to
alternate, that is nothing, and it does not mean that a wrong guess is free.

`bcc_rand` is the branch that cannot be learned. The bits are those of a 32-bit xorshift, which
does not come round again within a run, and `bcc_rand_same` is the same instructions with the bit
taken out. About half of the branches of `bcc_rand` can be expected to be guessed wrong. So twice
the difference of the two, for one turn, is about what a wrong guess costs, together with what the
way through the `nop` costs over the taken branch, which may be less than nothing. The emulator
guesses nothing and shows only the latter.

### Kernels of tm_mem

| Kernel | One operation | Bytes |
| --- | --- | --- |
| `chase` | a load whose address needs the load before it, `stride` bytes on | 4 |
| `ldrb` `strb` | one after the other through the block | 1 |
| `ldrh` `strh` | | 2 |
| `ldr` `str` | | 4 |
| `ldrd` `strd` `vldr64` `vstr64` | | 8 |
| `ldm8` `stm8` | eight registers | 32 |
| `str_line` | one word every 32 bytes, so one a cache line | 4 |
| `copy_ldr` | a load and a store | 4 |
| `copy_ldm` | a load and a store of eight registers | 32 |

Memories: `array` is a BASIC array in SDRAM, `page` is display page 3 in SDRAM, `axi` is page 0
where that is in the chip's own RAM (`MODE 1,8`), `shown` is page 0 where it is in SDRAM (`MODE
8,12`), `sram` is SRAM1 and 2, `dtcm` is a buffer on the stack, and `flash` is the start of the
firmware, which is only read.

Display memory is of two kinds. The firmware marks some of it as shared in the protection table,
and the Cortex-M7 normally does not cache shared memory. In `MODE 1,8` that is the AXI RAM, where
page 0 is, and no SDRAM. In `MODE 8,12` it is the SDRAM up to &HD017FFFF: pages 0 and 1, and a part
of page 2. So `axi` and `shown` are shared, and page 3 is not in either mode. `tm_basic` uses pages
3 and 4 for the same reason. Both firmware versions I looked at, 7.00.00b5 and 7.00.00RC6, do this.

Before each block is measured, but for the writes to `dtcm` and the two empty loops, 256 KB of flash
are read to push everything else out of the data cache. Then a walk of 4 KB fits in the 16 KB data
cache and one of 64 KB does not. For the writes of 4 KB, and those to `sram`, the block is read into
the cache first. The runs of one figure follow one another, so a block that fits is in the cache
from the second run on, if that memory is cached at all. `tm_facts` says whether the cache is on
(`CCR`, bit 16).

A way of the data cache is 4 KB and there are four, so the loads of a `chase` with a stride of 4096
all go to one set. It still holds four of them, which is 16 KB, as with the other strides.

A barrier after each run waits for the stores to finish, so they are in the time.

`sram` comes once, at the very end, and the file is closed and opened again before it. Most of that
memory has not been written since the board was switched on: about 85% of the 256 KB at that point
on 7.00.00RC6, more than 55,000 of its 65,536 words, as counted in the emulator. The error check
bits of such a word are random. The reference manual (RM0433, chapter 3) has a bad word raise an
interrupt only if that is switched on, and I found nothing in either firmware that does so. If the
board stops there all the same, every other figure is on the card, in a file with no `END`, which
`compare.py` refuses. To use them, work on copies: take the `sram` lines out of both files, and end
each with `END,<count>`, the number of `RESULT` lines left in it.

What is not here: a write miss in `sram`, as I own only a small array there; and the whole
protection table. `MPU_RBAR` and `MPU_RASR` are those of the one region that `MPU_RNR` names, and to
see another I would have to write to that register.

### Tests of tm_basic

The six figures of a line are in microseconds. `operations` is loop turns for `for_loop`, `int_sum`
and `float_sum`, page operations of `size` bytes for `memory_set`, `memory_copy` and `page_copy`,
and bytes for `save_data` and `load_data`. The two sums have a `FOR` loop in them, so take
`for_loop` away.

## Building

    python3 build.py            # writes the four .bas files
    python3 build.py --check    # says whether they are what the sources give

The kernels are in `kernels.S`, what times them is in `harness.c`, and the BASIC around them is in
the `.in` files. It needs clang-21, lld-21 and llvm-21 in `/usr/lib/llvm-21`.

    python3 -m unittest discover -s tools/timing -v

checks the disassembly of each measured loop against its name, the packing, the four `.bas` files
and `compare.py`. It is not part of `discover -s tools`. The programs themselves are run on both
firmware images by the ignored tests in `crates/cmm2-core/tests/timing_programs.rs`.
