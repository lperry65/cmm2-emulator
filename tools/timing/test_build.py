import collections
import os
import re
import tempfile
import unittest

import build

HERE = os.path.dirname(os.path.abspath(__file__))
MAX_LINE = 230  # MMBasic on the board refused a line of 246 characters

# What the measured loop of each kernel holds, written out by hand from the kernel's name, and
# not taken from the source: the instructions that are measured, the operations a turn is said
# to be, and the bytes it moves along. The loop's own instructions are added below.
LOOP = {"subs": 1, "bne": 1}
WALK = {"subs": 2, "bne": 1, "itt": 1, "subeq": 1, "moveq": 1}
COPY = {"subs": 2, "bne": 1, "ittt": 1, "subeq": 2, "moveq": 1, "add": 2}

CORE = {
    "loop_empty": (1, {}),
    "add_dep": (32, {"add": 32}),
    "add_ind": (32, {"add": 32}),
    "add_lsl_dep": (32, {"add": 32}),
    "add_lsl_ind": (32, {"add": 32}),
    "lsl_reg_dep": (32, {"lsl": 32}),
    "mul_dep": (32, {"mul": 32}),
    "mul_ind": (32, {"mul": 32}),
    "mla_dep": (32, {"mla": 32}),
    "mla_ind": (32, {"mla": 32}),
    "umull_dep": (32, {"umull": 32}),
    "umull_ind": (32, {"umull": 32}),
    "udiv_small": (16, {"udiv": 16}),
    "udiv_large": (16, {"udiv": 16}),
    "b_taken": (16, {"b": 16, "nop": 16, "cmp": 1}),
    "bcc_taken": (16, {"beq": 16, "nop": 16, "cmp": 1}),
    "bcc_not": (16, {"beq": 16, "cmp": 1}),
    "bcc_same": (1, {"eors": 1, "beq": 1, "nop": 1}),
    "bcc_alt": (1, {"eors": 1, "beq": 1, "nop": 1}),
    "bcc_rand": (1, {"eor": 3, "ands": 1, "beq": 1, "nop": 1}),
    "bcc_rand_same": (1, {"eor": 3, "ands": 1, "beq": 1, "nop": 1}),
    "call_ret": (8, {"bl": 8}),
    "it_true": (8, {"cmp": 1, "itt": 8, "addeq": 16}),
    "it_false": (8, {"cmp": 1, "itt": 8, "addne": 16}),
    "ldr_use": (16, {"ldr": 16, "add": 16}),
    "ldr_nouse": (16, {"ldr": 16, "add": 16}),
    "push_pop": (8, {"push": 8, "pop": 8}),
    "cvt_i32_f64": (8, {"vmov": 16, "vcvt.f64.s32": 8, "vcvt.s32.f64": 8}),
    "line_8k": (2048, {"add": 2048}),
    "line_48k": (12288, {"add": 12288}),
}
for size in ("f64", "f32"):
    for op in ("vadd", "vmul", "vmla"):
        for kind in ("dep", "ind"):
            CORE[f"{op}_{size}_{kind}"] = (32, {f"{op}.{size}": 32})
    for op in ("vdiv", "vsqrt"):
        for kind in ("dep", "ind"):
            # The square roots start again from a large number each turn, or the chain would
            # settle at 1.
            start = {f"vmov.{size}": 1} if (op, kind) == ("vsqrt", "dep") else {}
            CORE[f"{op}_{size}_{kind}"] = (8, {f"{op}.{size}": 8, **start})

MEM = {
    "loop_chase": (1, 0, {"and": 4, "add": 4}),
    "chase": (4, 0, {"ldr": 4, "and": 4, "add": 4}),
    "loop_seq": (1, 64, {"add": 1}),
    "ldrb": (64, 64, {"ldrb": 64, "add": 1}),
    "ldrh": (32, 64, {"ldrh": 32, "add": 1}),
    "ldr": (16, 64, {"ldr": 16, "add": 1}),
    "ldrd": (8, 64, {"ldrd": 8, "add": 1}),
    "ldm8": (2, 64, {"ldm": 2}),
    "vldr64": (8, 64, {"vldr": 8, "add": 1}),
    "strb": (64, 64, {"strb": 64, "add": 1}),
    "strh": (32, 64, {"strh": 32, "add": 1}),
    "str": (16, 64, {"str": 16, "add": 1}),
    "strd": (8, 64, {"strd": 8, "add": 1}),
    "stm8": (2, 64, {"stm": 2}),
    "vstr64": (8, 64, {"vstr": 8, "add": 1}),
    "str_line": (8, 256, {"str": 8, "add": 1}),
    "copy_ldr": (16, 64, {"ldr": 16, "str": 16}),
    "copy_ldm": (2, 64, {"ldm": 2, "stm": 2}),
}


# How a walk begins: the block, its groups and the stride come from the request, and nothing else.
WALK_SETUP = [
    "ldrd r2, r3, [r1, #4]",
    "ldrd lr, r4, [r1, #12]",
    "ldr r1, [r1]",
    "mov r12, lr",
    "movs r5, #0x0",
]
# How its loop ends, after the step: at the last group it goes back to the front of the block.
WALK_TAIL = ["subs r12, r12, #0x1", "itt eq", "subeq r1, r1, r3", "moveq r12, lr"]
COPY_TAIL = WALK_TAIL[:1] + ["ittt eq", "subeq r1, r1, r3", "subeq r2, r2, r3", "moveq r12, lr"]

# Every kernel as it has to be, operands and all, as counting mnemonics does not see a shift that
# is gone or a condition that no longer holds: what is set before the loop, and what the loop
# repeats how many times. A branch is written by where it goes.
INTEGERS = ["movw r2, #0x5a71", "movs r3, #0x3", "movs r4, #0x7", "movs r5, #0x1"]
EIGHT = range(4, 12)


def exact_core():
    udivs = [f"udiv r{n}, r2, r3" for n in EIGHT]
    skipped = ["beq +8", "nop"]  # over the one NOP
    out = {
        "loop_empty": ([], [], 0),
        "add_dep": (INTEGERS, ["add r4, r4, r2"], 32),
        "add_ind": (INTEGERS, [f"add r{n}, r2, r3" for n in EIGHT], 4),
        "add_lsl_dep": (INTEGERS, ["add r4, r2, r4, lsl #3"], 32),
        "add_lsl_ind": (INTEGERS, [f"add r{n}, r2, r3, lsl #3" for n in EIGHT], 4),
        "lsl_reg_dep": (INTEGERS, ["lsl r4, r4, r5"], 32),
        "mul_dep": (INTEGERS, ["mul r4, r4, r2"], 32),
        "mul_ind": (INTEGERS, [f"mul r{n}, r2, r3" for n in EIGHT], 4),
        "mla_dep": (INTEGERS, ["mla r4, r2, r3, r4"], 32),
        "mla_ind": (INTEGERS, [f"mla r{n}, r2, r3, r3" for n in EIGHT], 4),
        "umull_dep": (INTEGERS, ["umull r4, r5, r4, r2"], 32),
        "umull_ind": (INTEGERS, [f"umull r{n}, r{n + 1}, r2, r3" for n in EIGHT[::2]], 8),
        "udiv_small": (INTEGERS + ["movs r2, #0x7"], udivs, 2),
        "udiv_large": (["mvn r2, #0x0", "movs r3, #0x1"], udivs, 2),
        "b_taken": ([], ["cmp r1, r1"] + ["b +8", "nop"] * 16, 1),
        "bcc_taken": ([], ["cmp r1, r1"] + skipped * 16, 1),
        "bcc_not": ([], ["cmp r1, #0x0"] + ["beq end"] * 16, 1),
        "call_ret": ([], ["bl return"], 8),
        "ldr_use": (INTEGERS + ["push {r2, r3}"], ["ldr r4, [sp]", "add r5, r5, r4"], 16),
        "ldr_nouse": (INTEGERS + ["push {r2, r3}"], ["ldr r4, [sp]", "add r5, r5, r3"], 16),
        "push_pop": ([], ["push {r4, r5, r6, r7}", "pop {r4, r5, r6, r7}"], 8),
        "cvt_i32_f64": (
            INTEGERS,
            ["vmov s0, r2", "vcvt.f64.s32 d1, s0", "vcvt.s32.f64 s0, d1", "vmov r2, s0"],
            8,
        ),
        "line_8k": (INTEGERS, ["add r4, r4, r2"], 2048),
        "line_48k": (INTEGERS, ["add r4, r4, r2"], 12288),
    }
    for name, by in (("bcc_same", 0), ("bcc_alt", 1)):
        setup = [f"movs r4, #{by:#x}", f"movs r5, #{by:#x}"]
        out[name] = (setup, ["eors r4, r5"] + skipped, 1)
    for name, mask in (("bcc_rand", 1), ("bcc_rand_same", 0)):
        setup = ["movw r4, #0xf491", "movt r4, #0x2545", f"movs r5, #{mask:#x}"]
        shifts = [("lsl", 13), ("lsr", 17), ("lsl", 5)]
        body = [f"eor r4, r4, r4, {shift} #{by}" for shift, by in shifts]
        out[name] = (setup, body + ["ands r6, r4, r5"] + skipped, 1)
    for name, when in (("it_true", "eq"), ("it_false", "ne")):
        four = []
        for n in (4, 6):
            four += [f"itt {when}", f"add{when} r{n}, r2, r3", f"add{when} r{n + 1}, r2, r3"]
        out[name] = (INTEGERS, ["cmp r1, r1"] + four * 4, 1)
    one, less, three = "#1.000000e+00", "#1.750000e+00", "#3.000000e+00"
    for size, r, targets in (("f64", "d", range(8, 16)), ("f32", "s", range(16, 24))):

        def moves(*values):
            return [f"vmov.{size} {r}{n}, {value}" for n, value in enumerate(values)]

        def each(text):
            return [text.format(f"{r}{n}") for n in targets]

        x, y, z = f"{r}0", f"{r}1", f"{r}2"
        add, mul, mla = f"vadd.{size}", f"vmul.{size}", f"vmla.{size}"
        div, root = f"vdiv.{size}", f"vsqrt.{size}"
        out[f"vadd_{size}_dep"] = (moves(three, less), [f"{add} {x}, {x}, {y}"], 32)
        out[f"vadd_{size}_ind"] = (moves(three, less), each(f"{add} {{}}, {x}, {y}"), 4)
        out[f"vmul_{size}_dep"] = (moves(less, one), [f"{mul} {x}, {x}, {y}"], 32)
        out[f"vmul_{size}_ind"] = (moves(three, less), each(f"{mul} {{}}, {x}, {y}"), 4)
        out[f"vmla_{size}_dep"] = (moves(three, less, three), [f"{mla} {x}, {y}, {z}"], 32)
        ones = each(f"vmov.{size} {{}}, {one}")
        out[f"vmla_{size}_ind"] = (moves(three, less) + ones, each(f"{mla} {{}}, {x}, {y}"), 4)
        out[f"vdiv_{size}_dep"] = (moves(less, three), [f"{div} {x}, {y}, {x}"], 8)
        out[f"vdiv_{size}_ind"] = (moves(three, less), each(f"{div} {{}}, {x}, {y}"), 1)
        out[f"vsqrt_{size}_ind"] = (moves(three), each(f"{root} {{}}, {x}"), 1)
    # The square roots start again from a large number each turn.
    out["vsqrt_f64_dep"] = (
        ["movs r2, #0x0", "movw r3, #0x0", "movt r3, #0x7fe0", "vmov d1, r2, r3"],
        ["vmov.f64 d0, d1"] + ["vsqrt.f64 d0, d0"] * 8,
        1,
    )
    out["vsqrt_f32_dep"] = (
        ["movw r3, #0x0", "movt r3, #0x7f00", "vmov s1, r3"],
        ["vmov.f32 s0, s1"] + ["vsqrt.f32 s0, s0"] * 8,
        1,
    )
    return out


def exact_mem():
    """What a walk does before it steps to the next group."""

    def at(offset):
        return f", #{offset}" if offset else ""

    def one_register(op, count, width):
        rows = [f"{op} r{4 + i % 8}, [r1{at(i * width)}]" for i in range(count)]
        return rows + [f"add r1, r1, #{count * width}"]

    eight = "{" + ", ".join(f"r{n}" for n in EIGHT) + "}"
    chased = ["ldr r5, [r1, r5]", "and r5, r5, #0x0", "add r1, r1, r4"]
    out = {
        "loop_chase": chased[1:] * 4,
        "chase": chased * 4,
        "loop_seq": ["add r1, r1, #64"],
        "ldm8": [f"ldm r1!, {eight}"] * 2,
        "stm8": [f"stm r1!, {eight}"] * 2,
        "copy_ldm": [f"ldm r1!, {eight}", f"stm r2!, {eight}"] * 2,
    }
    for name, count, width in (("ldrb", 64, 1), ("ldrh", 32, 2), ("ldr", 16, 4)):
        out[name] = one_register(name, count, width)
    for name, count, width in (("strb", 64, 1), ("strh", 32, 2), ("str", 16, 4)):
        out[name] = one_register(name, count, width)
    out["str_line"] = one_register("str", 8, 32)
    for name in ("ldrd", "strd"):
        pairs = [(4 + 2 * (i % 4), 5 + 2 * (i % 4)) for i in range(8)]
        rows = [f"{name} r{a}, r{b}, [r1{at(8 * i)}]" for i, (a, b) in enumerate(pairs)]
        out[name] = rows + ["add r1, r1, #64"]
    for name in ("vldr", "vstr"):
        out[f"{name}64"] = [f"{name} d{i}, [r1{at(8 * i)}]" for i in range(8)] + ["add r1, r1, #64"]
    copy = []
    for i in range(16):
        copy += [f"ldr r{4 + i % 8}, [r1{at(4 * i)}]", f"str r{4 + i % 8}, [r2{at(4 * i)}]"]
    out["copy_ldr"] = copy + ["add r1, r1, #64", "add r2, r2, #64"]
    return out


def exact():
    """Every kernel: what is before its loop, the loop, and what is after it."""
    out = {name: (setup, unit * times) for name, (setup, unit, times) in exact_core().items()}
    for name, body in exact_mem().items():
        out[name] = (WALK_SETUP, body + (COPY_TAIL if name.startswith("copy") else WALK_TAIL))
    saved = "{r4, r5, r6, r7, r8, r9, r10, r11, "
    doubles = "{" + ", ".join(f"d{n}" for n in range(8, 16)) + "}"
    for name, (setup, body) in out.items():
        before, after = [f"push {saved}lr}}"], [f"pop {saved}pc}}"]
        if name.startswith(("vadd_", "vmul_", "vmla_", "vdiv_", "vsqrt_")):
            before, after = before + [f"vpush {doubles}"], [f"vpop {doubles}"] + after
        if name.startswith("ldr_"):  # the two words it pushed
            after = ["add sp, #0x8"] + after
        out[name] = (before + setup, body + ["subs r0, r0, #0x1", "bne start"], after)
    return out


# The width of an instruction changes where the ones after it are, so every one in a loop is 4
# bytes but for these.
NARROW_ANYWHERE = {"subs r0, r0, #1", "itt eq", "itt ne", "ittt eq"}
NARROW = {
    "bcc_same": {"eors r4, r5"},
    "bcc_alt": {"eors r4, r5"},
    "it_true": {"cmp r1, r1"},
    "it_false": {"cmp r1, r1"},
    "push_pop": {"push {r4, r5, r6, r7}", "pop {r4, r5, r6, r7}"},
}


def decimal(text):
    """Numbers are written in either base by the disassembler."""
    return re.sub(r"#0x([0-9a-f]+)", lambda m: f"#{int(m[1], 16)}", text)


def expected():
    out = {}
    for name, (ops, body) in CORE.items():
        out[name] = (ops, 0, collections.Counter(LOOP) + collections.Counter(body))
    for name, (ops, size, body) in MEM.items():
        if name.startswith("copy"):
            loop = collections.Counter(COPY)
            if name == "copy_ldm":
                del loop["add"]
        else:
            loop = collections.Counter(WALK)
        out[name] = (ops, size, loop + collections.Counter(body))
    return out


def plain(mnemonic):
    """The mnemonic without the width suffix and the writeback flavour of ldm and stm."""
    mnemonic = re.sub(r"\.[wn]$", "", mnemonic)
    return {"ldmia": "ldm", "stmia": "stm"}.get(mnemonic, mnemonic)


def text(row):
    return f"{plain(row[1])} {row[2].split(' @')[0].strip()}".strip()


def registers(text):
    """The registers an operand names; a double and its two halves are kept apart."""
    out = []
    for first, last in re.findall(r"\b([rsd]\d+|lr|sp)(?:-([rsd]\d+))?\b", text):
        if last:
            out += [f"{first[0]}{n}" for n in range(int(first[1:]), int(last[1:]) + 1)]
        else:
            out.append(first)
    return out


class KernelTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.image = build.build_image(straight=True)
        cls.listing = cls.image.disassembly()

    def loop(self, name):
        symbols = self.image.symbols
        self.assertIn(f"l_{name}", symbols, f"there is no kernel {name}")
        start, end = symbols[f"l_{name}"], symbols[f"e_{name}"]
        return [row for row in self.listing if start <= row[0] < end]

    def setup(self, name):
        """What a kernel does before its loop, without what it saves and the padding."""
        start, end = self.image.symbols[f"k_{name}"], self.image.symbols[f"l_{name}"]
        rows = [text(row) for row in self.listing if start <= row[0] < end]
        return [row for row in rows if row != "nop" and not row.startswith(("push {r4", "vpush"))]

    def routine(self, start):
        """The instructions from an address to the return."""
        rows = [row for row in self.listing if row[0] >= start]
        end = next(i for i, row in enumerate(rows) if row[1].startswith("pop") and "pc" in row[2])
        return rows[: end + 1]

    def test_the_kernels_are_these(self):
        self.assertEqual(sorted(self.image.kernels), sorted(expected()))

    def test_each_loop_holds_what_its_name_says(self):
        for name, (ops, size, body) in expected().items():
            with self.subTest(kernel=name):
                held = collections.Counter(plain(row[1]) for row in self.loop(name))
                self.assertEqual(held, body)
                self.assertEqual(self.image.kernels[name][1:], (ops, size))

    def test_each_loop_ends_in_the_branch_to_its_start(self):
        for name in expected():
            with self.subTest(kernel=name):
                last = self.loop(name)[-1]
                self.assertEqual(plain(last[1]), "bne")
                target = int(re.search(r"0x([0-9a-f]+)", last[2]).group(1), 16)
                self.assertEqual(target, self.image.symbols[f"l_{name}"])

    def test_each_loop_starts_on_a_cache_line(self):
        for phase in range(0, 32, 4):
            image = build.build_image(straight=False, phase=phase)
            for name in image.kernels:
                self.assertEqual(image.symbols[f"l_{name}"] % 32, 0, (phase, name))
            self.assertEqual(image.base, phase)

    def test_the_dependent_kernels_are_a_chain_and_the_others_are_not(self):
        for name in CORE:
            if not name.endswith(("_dep", "_ind")):
                continue
            ops = [r for r in self.loop(name) if plain(r[1]) not in LOOP and "vmov" not in r[1]]
            for one, two in zip(ops, ops[1:]):
                target, sources = self.target_and_sources(two)
                made, _ = self.target_and_sources(one)
                with self.subTest(kernel=name, at=hex(two[0])):
                    if name.endswith("_dep"):
                        self.assertTrue(made & sources)
                    else:
                        self.assertFalse(made & (sources | target))

    @staticmethod
    def target_and_sources(row):
        count = 2 if plain(row[1]) == "umull" else 1
        names = registers(row[2])
        sources = set(names[count:])
        if row[1].startswith("vmla"):
            sources |= set(names[:1])  # it adds to its target
        return set(names[:count]), sources

    def test_an_independent_multiply_accumulate_is_eight_wide(self):
        # The target of a VMLA is a source too, so the same register must not come round soon.
        for size in ("f64", "f32"):
            rows = [r for r in self.loop(f"vmla_{size}_ind") if r[1].startswith("vmla")]
            made = [registers(r[2])[0] for r in rows]
            for i in range(len(made) - 7):
                self.assertEqual(len(set(made[i : i + 8])), 8)

    def test_each_chased_address_needs_the_last_load(self):
        rows = [r for r in self.loop("chase") if plain(r[1]) in ("ldr", "and", "add")]
        for load, clear, step in zip(rows[0::3], rows[1::3], rows[2::3]):
            loaded, base, index = registers(load[2])
            self.assertEqual(loaded, index)
            self.assertEqual(registers(clear[2]), [loaded, loaded])
            self.assertRegex(clear[2], r"#0x0\b|#0\b")
            self.assertEqual(registers(step[2])[:2], [base, base])

    def test_the_accesses_of_a_walk_are_next_to_each_other(self):
        widths = {"ldrb": 1, "ldrh": 2, "ldr": 4, "ldrd": 8, "vldr64": 8}
        widths |= {"strb": 1, "strh": 2, "str": 4, "strd": 8, "vstr64": 8, "str_line": 32}
        for name, width in widths.items():
            rows = [r for r in self.loop(name) if plain(r[1]) in (name[:4], name.split("_")[0])]
            with self.subTest(kernel=name):
                self.assertEqual(len(rows), expected()[name][0])
                offsets = []
                for row in rows:
                    where = re.search(r"\[r1(?:, #(0x[0-9a-f]+|\d+))?\]", row[2])
                    self.assertTrue(where, row)
                    offsets.append(int(where.group(1) or "0", 0))
                self.assertEqual(offsets, [i * width for i in range(len(rows))])

    def test_a_walk_goes_over_the_block_it_was_given(self):
        for name, (_, step, body) in MEM.items():
            with self.subTest(kernel=name):
                self.assertEqual(self.setup(name), WALK_SETUP)
                loop = [text(row) for row in self.loop(name)]
                copy = name.startswith("copy")
                tail = COPY_TAIL if copy else WALK_TAIL
                self.assertEqual(loop[-2 - len(tail) : -2], tail)
                self.assertEqual(loop[-2], "subs r0, r0, #0x1")
                walked = loop[: -2 - len(tail)]
                eight = "{" + ", ".join(f"r{n}" for n in range(4, 12)) + "}"
                if name in ("ldm8", "stm8", "copy_ldm"):
                    load, store = f"ldm r1!, {eight}", f"stm r{2 if copy else 1}!, {eight}"
                    each = {"ldm8": [load], "stm8": [store], "copy_ldm": [load, store]}[name]
                    self.assertEqual(walked, each * 2)
                elif name.endswith("chase"):
                    self.assertEqual([r for r in walked if "r1, r1" in r], ["add r1, r1, r4"] * 4)
                else:
                    steps = [f"add r1, r1, #{step:#x}"] + [f"add r2, r2, #{step:#x}"] * copy
                    self.assertEqual([r for r in walked if r.startswith("add")], steps)
                    self.assertEqual(walked[-len(steps) :], steps)

    def test_a_copy_puts_each_word_where_it_belongs(self):
        rows = [text(r) for r in self.loop("copy_ldr") if plain(r[1]) in ("ldr", "str")]
        wanted = []
        for i in range(16):
            at = f", #{4 * i:#x}" if i else ""
            wanted += [f"ldr r{4 + i % 8}, [r1{at}]", f"str r{4 + i % 8}, [r2{at}]"]
        self.assertEqual(rows, wanted)

    def held(self, row, kernel):
        """An instruction as exact() writes it: a branch by where it goes."""
        if plain(row[1]) not in ("b", "beq", "bne", "bl"):
            return text(row)
        target = int(re.search(r"0x([0-9a-f]+)", row[2]).group(1), 16)
        if plain(row[1]) == "bl":
            returns = [text(r) for r in self.listing if r[0] == target] == ["bx lr"]
            # What it calls is on a cache line, like the loop.
            return "bl return" if returns and target % build.LINE == 0 else text(row)
        if target == self.image.symbols[f"l_{kernel}"]:
            return f"{plain(row[1])} start"
        if target == self.image.symbols[f"e_{kernel}"]:
            return f"{plain(row[1])} end"
        return f"{plain(row[1])} {target - row[0]:+d}"

    def test_each_kernel_is_these_instructions_and_operands(self):
        wanted = exact()
        self.assertEqual(sorted(wanted), sorted(self.image.kernels))
        for name, (before, body, after) in wanted.items():
            with self.subTest(kernel=name):
                symbols = self.image.symbols
                start, end = symbols[f"k_{name}"], symbols[f"l_{name}"]
                got = [decimal(text(r)) for r in self.listing if start <= r[0] < end]
                self.assertEqual([r for r in got if r != "nop"], [decimal(r) for r in before])
                got = [decimal(text(r)) for r in self.routine(symbols[f"e_{name}"])]
                self.assertEqual(got, [decimal(r) for r in after])
                got = [decimal(self.held(row, name)) for row in self.loop(name)]
                # Not the two lists: the longest are thousands of lines, and take minutes to diff.
                want = [decimal(r) for r in body]
                wrong = [(i, g, w) for i, (g, w) in enumerate(zip(got, want)) if g != w]
                self.assertEqual((len(got), wrong[:4]), (len(want), []))

    def test_each_instruction_of_a_loop_is_as_wide_as_it_has_to_be(self):
        for name in self.image.kernels:
            with self.subTest(kernel=name):
                narrow = {decimal(r) for r in NARROW_ANYWHERE | NARROW.get(name, set())}
                rows = self.loop(name)
                ends = [row[0] for row in rows[1:]] + [self.image.symbols[f"e_{name}"]]
                wrong = [
                    (row[0], text(row), end - row[0])
                    for row, end in zip(rows, ends)
                    if end - row[0] != (2 if decimal(text(row)) in narrow else 4)
                ]
                self.assertEqual(wrong[:4], [])

    def offsets(self, name):
        start = self.image.symbols[f"l_{name}"]
        return [row[0] - start for row in self.loop(name)]

    def test_twins_have_their_instructions_at_the_same_places(self):
        for one, two in (
            ("b_taken", "bcc_taken"),  # they differ in the condition and in nothing else
            ("bcc_same", "bcc_alt"),
            ("bcc_rand", "bcc_rand_same"),
            ("it_true", "it_false"),
        ):
            with self.subTest(kernels=(one, two)):
                self.assertEqual(self.offsets(one), self.offsets(two))

    def test_a_kernel_puts_back_what_it_must_keep(self):
        # A test on the real firmware sees r4 to r11 and sp, but not the floating-point registers.
        high = {f"d{n}" for n in range(8, 16)} | {f"s{n}" for n in range(16, 32)}
        doubles = "{" + ", ".join(f"d{n}" for n in range(8, 16)) + "}"
        for name in self.image.kernels:
            with self.subTest(kernel=name):
                rows = [text(row) for row in self.routine(self.image.symbols[f"k_{name}"])]
                self.assertTrue(rows[0].startswith("push {r4, r5, r6, r7, r8, r9, r10, r11, lr"))
                used = {r for row in rows if "push" not in row for r in registers(row)}
                if used & high:
                    self.assertEqual(rows[1], f"vpush {doubles}")
                    self.assertEqual(rows[-2], f"vpop {doubles}")
        # Nothing changes how the floating point rounds.
        self.assertEqual([row for row in self.listing if row[1].startswith("vmsr")], [])

    def test_the_timed_call_is_between_barriers(self):
        rows = [text(row) for row in self.routine(self.image.symbols["timed"])]
        kept = [r for r in rows if r.startswith(("dsb", "isb", "ldr", "blx", "str"))]
        counter = re.fullmatch(r"ldr r\d+, \[(r\d+)\]", kept[2])
        self.assertTrue(counter, kept)
        self.assertIn(f"movw {counter[1]}, #0x1004", rows)
        self.assertIn(f"movt {counter[1]}, #0xe000", rows)
        again = re.escape(f"[{counter[1]}]")
        read = rf"ldr r\d+, {again}"
        wanted = ["dsb sy", "isb sy", read, r"blx r\d+", "dsb sy", read]
        self.assertEqual(len(kept), len(wanted), kept)
        for row, pattern in zip(kept, wanted):
            self.assertRegex(row, f"^{pattern}$")

    def test_the_counts_are_not_sign_extended(self):
        # They are unsigned 32-bit: a run of 2^31 cycles or more is not a negative one.
        rows = [text(row) for row in self.routine(self.image.symbols["main"])]
        self.assertEqual([r for r in rows if re.fullmatch(r"asrs? r\d+, r\d+, #0x1f", r)], [])

    def random_kernel(self, name):
        """The seed, the mask and the loop of a kernel with a branch on a random bit."""
        setup = self.setup(name)
        low, high, mask = (int(row.split("#")[1], 0) for row in setup)
        self.assertEqual([row.split(" #")[0] for row in setup], ["movw r4,", "movt r4,", "movs r5,"])
        loop = [text(row) for row in self.loop(name)[:-2]]
        return high << 16 | low, mask, loop

    def test_the_random_branch_and_its_control_differ_only_in_a_value(self):
        seed, mask, loop = self.random_kernel("bcc_rand")
        other_seed, other_mask, other = self.random_kernel("bcc_rand_same")
        self.assertEqual((seed, mask, other_mask), (other_seed, 1, 0))
        wanted = [
            "eor r4, r4, r4, lsl #13",
            "eor r4, r4, r4, lsr #17",
            "eor r4, r4, r4, lsl #5",
            "ands r6, r4, r5",
        ]
        for name, rows in (("bcc_rand", loop), ("bcc_rand_same", other)):
            self.assertEqual(rows[:4], wanted, name)
            self.assertEqual([row.split()[0] for row in rows[4:]], ["beq", "nop"], name)
            # The branch goes over the one NOP.
            branch, nop = self.loop(name)[4:6]
            target = int(re.search(r"0x([0-9a-f]+)", branch[2]).group(1), 16)
            self.assertEqual(target, nop[0] + 4, name)

    def test_the_random_bits_are_half_ones_and_do_not_soon_repeat(self):
        seed, mask, _ = self.random_kernel("bcc_rand")
        self.assertNotEqual(seed, 0)

        def step(x):
            x ^= x << 13 & 0xFFFFFFFF
            x ^= x >> 17
            return x ^ (x << 5 & 0xFFFFFFFF)

        x, bits = seed, []
        for _ in range(1 << 20):
            x = step(x)
            self.assertNotEqual(x, seed, f"it starts again after {len(bits) + 1}")
            bits.append(x & mask)
        # A run is at most 2000 turns, and the second half of it is what a figure is of.
        for part in (bits[:1000], bits[1000:2000], bits[:100_000]):
            self.assertLess(abs(sum(part) / len(part) - 0.5), 0.05)
        changes = sum(a != b for a, b in zip(bits[:2000], bits[1:2000]))
        self.assertLess(abs(changes / 1999 - 0.5), 0.05)

    def test_a_load_is_used_at_once_or_not_at_all(self):
        for name, used in (("ldr_use", True), ("ldr_nouse", False)):
            rows = self.loop(name)[:-2]
            for load, add in zip(rows[0::2], rows[1::2]):
                self.assertIn("sp", load[2])
                loaded = registers(load[2])[0]
                self.assertEqual(loaded in registers(add[2]), used, name)

    def test_only_the_line_kernels_are_left_out_of_a_small_image(self):
        small = build.build_image(straight=False)
        self.assertEqual(
            set(self.image.kernels) - set(small.kernels), {"line_8k", "line_48k"}
        )
        for name, row in small.kernels.items():
            self.assertEqual(row, self.image.kernels[name])


class PackerTest(unittest.TestCase):
    def pack(self, source):
        with tempfile.TemporaryDirectory() as folder:
            path = os.path.join(folder, "t.c")
            with open(path, "w") as f:
                f.write(source)
            return build.link([path], folder).data

    MAIN = '__attribute__((section(".text.main"))) void main(long long *a) { a[0] = %s; }\n'

    def test_takes_code_and_constants(self):
        source = "static const int t[2] = {3, 4};\n" + self.MAIN % "t[a[1] & 1]"
        data = self.pack(source)
        self.assertEqual(len(data) % 4, 0)
        self.assertIn((3).to_bytes(4, "little") + (4).to_bytes(4, "little"), data)

    def test_refuses_data(self):
        with self.assertRaisesRegex(build.BuildError, r"\.data"):
            self.pack("int v = 3;\n" + self.MAIN % "v++")

    def test_refuses_bss(self):
        with self.assertRaisesRegex(build.BuildError, r"\.bss"):
            self.pack("static int v;\n" + self.MAIN % "v++")

    def test_refuses_an_entry_that_is_not_first(self):
        with self.assertRaisesRegex(build.BuildError, "main"):
            self.pack(
                '__attribute__((section(".text.main"), used)) static int f(int x) { return x; }\n'
                + self.MAIN % "1"
            )

    def test_refuses_an_image_with_no_entry(self):
        with self.assertRaisesRegex(build.BuildError, "main"):
            self.pack('__attribute__((section(".text.main"))) void f(void) {}\n')

    def test_the_csub_text_is_the_words_after_an_entry_offset_of_zero(self):
        text = build.csub_text("tm", "integer", bytes(range(36)))
        self.assertEqual(
            text,
            "CSUB tm integer\n"
            "00000000 03020100 07060504 0B0A0908 0F0E0D0C 13121110 17161514 1B1A1918\n"
            "1F1E1D1C 23222120\n"
            "END CSUB\n",
        )


class ProgramTest(unittest.TestCase):
    def test_the_committed_programs_are_what_the_source_gives(self):
        for name in build.PROGRAMS:
            with self.subTest(program=name):
                with open(os.path.join(HERE, name + ".bas"), "rb") as f:
                    self.assertTrue(f.read() == build.render(name).encode(), name)

    def test_there_are_four(self):
        self.assertEqual(sorted(build.PROGRAMS), ["tm_basic", "tm_core", "tm_facts", "tm_mem"])

    def test_no_line_is_too_long_for_the_board(self):
        for name in build.PROGRAMS:
            for number, line in enumerate(build.render(name).split("\n"), 1):
                self.assertLessEqual(len(line), MAX_LINE, (name, number))

    def test_a_string_holds_no_doubled_quotes(self):
        for name in build.PROGRAMS:
            for line in build.render(name).split("\n"):
                self.assertNotIn("~~", re.sub('"[^"]*"', "~", line), name)

    def test_sram_is_the_last_block_and_the_file_is_safe_before_it(self):
        lines = build.render("tm_mem").split("\n")
        calls = lines[: lines.index("END")]
        self.assertEqual(calls[-3:], ["keep.file", "sram", "finish"])
        body = lines[lines.index("SUB keep.file") + 1 :][:2]
        self.assertEqual(body, ["  CLOSE #1", '  OPEN "tm_mem.csv" FOR APPEND AS #1'])

    def test_each_name_stands_with_its_own_number(self):
        # Two kernels can cost the same in the emulator, so a swap of numbers has to be seen here.
        sources = "\n".join(build.read(name + ".in") for name in build.PROGRAMS)
        data = re.findall(r"^DATA .*", build.read("tm_core.in"), re.M)
        data = [row for row in data if row != 'DATA "", 0, 0']
        self.assertTrue(data)
        for row in data:
            self.assertRegex(row, r'^DATA "(\w+)", \{\1\}, \d+$')
        for names, numbers, count in (("rd", "rn", 5), ("wr", "wn", 6)):
            named = re.findall(rf"^DIM STRING {names}\({count}\) = \((.*)\)$", sources, re.M)
            number = rf"^DIM INTEGER {numbers}\({count}\) = \((.*)\)$"
            numbered = re.findall(number, sources, re.M)
            self.assertEqual((len(named), len(numbered)), (1, 1), names)
            kernels = re.findall(r'"(\w+)"', named[0])
            self.assertEqual(len(kernels), count + 1)
            self.assertEqual(numbered[0].split(", "), [f"{{{k}}}" for k in kernels])
        # Each call takes a name and a number of its own, of a row of DATA, or of one place in
        # a pair of the arrays above.
        calls = re.findall(r"^[^'\n]*\bmeasure +(.*)", sources, re.M)
        pairs = [r"rd\(i%\), rn\(i%\)", r"wr\(i%\), wn\(i%\)", "k, n"]
        direct = [call for call in calls if call.startswith('"')]
        self.assertTrue(direct)
        for call in direct:
            self.assertRegex(call, r'^"(\w+)", \{\1\}, ')
        for pair in pairs:
            self.assertTrue([c for c in calls if re.match(pair + ",", c)], pair)
        for call in calls:
            if call not in direct:
                self.assertRegex(call, rf"^({'|'.join(pairs)}), ")

    @staticmethod
    def sub(program, name):
        """The lines of a SUB of a built program, without its comments."""
        lines = [line.strip() for line in build.render(program).split("\n")]
        starts = (f"SUB {name}(", f"SUB {name}")
        start = next(i for i, line in enumerate(lines) if line == starts[1] or line.startswith(starts[0]))
        end = lines.index("END SUB", start)
        return [line for line in lines[start + 1 : end] if not line.startswith("'")]

    def test_only_a_program_that_measures_stops_at_a_wrong_load_place(self):
        for program, call in (("tm_facts", "show.code"), ("tm_core", "check.code"), ("tm_mem", "check.code")):
            lines = build.render(program).split("\n")
            main = lines[: lines.index("END")]
            self.assertEqual([x for x in main if x in ("show.code", "check.code")], [call], program)
        self.assertEqual([x for x in self.sub("tm_facts", "show.code") if "stop" in x], [])
        self.assertEqual(self.sub("tm_facts", "show.code")[-1], 'emit "CODE," + HEX$(PEEK(CFUNADDR tm), 8)')

    def test_the_console_has_time_to_finish_before_each_measurement(self):
        # 115200 baud is 11.52 characters a millisecond. The longest run of lines that can come
        # before a measurement is under 300 characters: the header, three arrays, a mode and its
        # pages.
        pauses = set()
        for program in ("tm_core", "tm_mem"):
            body = self.sub(program, "measure")
            call = body.index("tm a()")
            self.assertRegex(body[call - 1], r"^PAUSE \d+$", program)
            pauses.add(body[call - 1])
        body = self.sub("tm_basic", "run.test")
        pause = next((i for i, line in enumerate(body) if line.startswith("PAUSE ")), None)
        self.assertIsNotNone(pause, "no PAUSE in run.test")
        self.assertLess(pause, body.index("FOR r = 0 TO REPEATS - 1"))
        self.assertEqual([r for r in body[:-1] if r.startswith(("PRINT", "emit"))], [])
        pauses.add(body[pause])
        self.assertEqual(len(pauses), 1, pauses)
        self.assertGreaterEqual(int(pauses.pop().split()[1]) * 11.52, 300)

    def test_a_result_has_the_runs_of_n_and_then_of_2n(self):
        def result(program, name):
            body = self.sub(program, name)
            start = next(i for i, line in enumerate(body) if line.startswith("lines.out ="))
            rows = body[start:]
            emit = [row for row in rows if row.startswith("emit ")]
            self.assertEqual(len(emit), 1)
            self.assertTrue(emit[0].endswith(' + "," + of.n$ + "," + of.2n$'), emit[0])
            return "\n".join(rows)

        written = result("tm_core", "measure")
        runs = [n for n in re.findall(r"a\((\d+)\)", written) if n != "8"]  # 8 is the operations
        self.assertEqual(runs, [str(n) for n in range(9, 15)])
        self.assertIn("IF a(15) <> 0 THEN", " ".join(self.sub("tm_core", "measure")))
        written = result("tm_basic", "run.test")
        wanted = ["0", r"REPEATS \ 2 - 1", "REPEATS - 1"]
        self.assertEqual(
            re.findall(r"STR\$\((once|twice)\(([^)]*)\)\)", written),
            [(runs, at) for runs in ("once", "twice") for at in wanted],
        )

    def test_tm_basic_uses_pages_3_and_4(self):
        program = build.render("tm_basic")
        numbers = re.findall(r"PAGE ADDRESS (\w+)|PAGE COPY (\d) TO (\d)", program)
        used = {n for row in numbers for n in row if n.isdigit()}
        self.assertEqual(used, {"3", "4"})
        # Nothing is added to an address or taken from it.
        set_to = [line.strip() for line in re.findall(r".*\bp[34] *=.*", program)]
        self.assertEqual(set_to, [f"p{n} = MM.INFO(PAGE ADDRESS {n})" for n in (3, 4)])

    def test_a_long_line_and_an_unknown_name_are_refused(self):
        with self.assertRaisesRegex(build.BuildError, "230"):
            build.check_lines("t", "PRINT 1\n" + "x" * 231 + "\n")
        with self.assertRaisesRegex(build.BuildError, "no_such"):
            build.fill("DATA {no_such}\n", {"add_dep": 1})


if __name__ == "__main__":
    unittest.main()
