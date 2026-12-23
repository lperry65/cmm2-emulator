#!/usr/bin/env python3
"""Builds the four timing programs, tm_*.bas, from their sources in this folder.

    python3 build.py            writes the four files
    python3 build.py --check    says whether the four files are what the sources give

kernels.S and harness.c become one CSUB, which goes into each program that has a {csub} line.
In a program's source, `{csub}` is the CSUB, `{phase}` is where it expects to be loaded, `{name}`
is the number of that kernel, and `{include file}` is another file of this folder.

It needs Ubuntu's LLVM 21 (clang-21, lld-21 and llvm-21) and nothing else.
"""

import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
LLVM_BIN = "/usr/lib/llvm-21/bin"
MAX_LINE = 230
LINE = 32  # a cache line of the Cortex-M7

# Where the firmware puts the CSUB of each program, from the start of a cache line. It follows the
# program's own text in the flash, so it can change when a program is edited. The kernels have to
# start on a cache line, so the image is linked for this place, and the program looks where it
# is and stops if this is wrong. tm_facts has no loop to measure and does not look, so any place
# does for it. None is a program with no CSUB.
PROGRAMS = {"tm_facts": 0, "tm_core": 28, "tm_mem": 20, "tm_basic": None}

COMPILE = [
    "--target=thumbv7em-none-eabihf",
    "-mcpu=cortex-m7",
    "-mfloat-abi=hard",
    "-mfpu=fpv5-d16",
    "-Os",
    "-ffreestanding",
    "-fno-builtin",
    "-fPIC",
    "-falign-loops=4",
    "-fno-stack-protector",
    "-fno-unwind-tables",
    "-fno-asynchronous-unwind-tables",
    "-Wall",
    "-Wextra",
    "-Werror",
]

LINK_SCRIPT = """ENTRY(main)
SECTIONS {
  .text %d : { KEEP(*(.text.main)) *(.text.table) *(.text .text.*) *(.rodata .rodata.*) }
  /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) *(.ARM.attributes) *(.comment) *(.note*) }
}
"""


class BuildError(Exception):
    pass


def run(tool, *args):
    path = os.path.join(LLVM_BIN, tool)
    try:
        result = subprocess.run([path, *args], capture_output=True)
    except FileNotFoundError:
        raise BuildError(f"{path} is not there: install clang-21, lld-21 and llvm-21") from None
    if result.returncode:
        raise BuildError(f"{tool}: {result.stderr.decode()}")
    return result.stdout


class Image:
    """A linked CSUB. `data` is its bytes, `base` the address it was linked at, `symbols` the
    addresses of its labels, and `kernels` each kernel's (number, operations, bytes) a turn."""

    def __init__(self, elf, folder, base):
        self.base = base
        self.symbols = {}
        for line in run("llvm-nm", elf).decode().splitlines():
            address, _, name = line.split()
            self.symbols[name] = int(address, 16) & ~1 if name == "main" else int(address, 16)
        self._check(elf)
        binary = os.path.join(folder, "image.bin")
        run("llvm-objcopy", "-O", "binary", elf, binary)
        with open(binary, "rb") as f:
            self.data = f.read()
        self.data += bytes(-len(self.data) % 4)
        listing = run("llvm-objdump", "-d", "--mcpu=cortex-m7", "--no-show-raw-insn", elf)
        self._listing = listing.decode()
        self.kernels = {}
        table = self.symbols.get("tm_table", 0)
        for name, address in self.symbols.items():
            if name.startswith("t_"):
                row = self.data[address - base : address - base + 12]
                ops, size = (int.from_bytes(row[i : i + 4], "little") for i in (4, 8))
                self.kernels[name[2:]] = ((address - table) // 12, ops, size)

    def _check(self, elf):
        """The firmware loads the bytes and jumps to the first: there is nothing to fill memory
        that is written to, nor to find an entry anywhere else."""
        extra = []
        for line in run("llvm-readelf", "-S", "-W", elf).decode().splitlines():
            row = re.match(r"\s*\[ *\d+\] (\S+)\s+\S+\s+\S+ \S+ (\S+) \S+ +(\S*)", line)
            if row and "A" in row[3] and row[1] != ".text" and int(row[2], 16):
                extra.append(row[1])
        if extra:
            raise BuildError(f"a CSUB cannot hold {', '.join(extra)}: only code and constants")
        if self.symbols.get("main") != self.base:
            raise BuildError("main is not at the start of the image")

    def disassembly(self):
        """(address, mnemonic, operands) of each instruction."""
        rows = re.findall(r"^\s*([0-9a-f]+):\s+(\S+)[ \t]*(.*)$", self._listing, re.M)
        return [(int(address, 16), mnemonic, rest.strip()) for address, mnemonic, rest in rows]


def link(sources, folder, phase=0, defines=()):
    objects = []
    for number, source in enumerate(sources):
        objects.append(os.path.join(folder, f"{number}.o"))
        run("clang", *COMPILE, *defines, "-c", source, "-o", objects[-1])
    script = os.path.join(folder, "link.ld")
    with open(script, "w") as f:
        f.write(LINK_SCRIPT % phase)
    elf = os.path.join(folder, "image.elf")
    run("ld.lld", "-static", "--orphan-handling=place", "-T", script, "-o", elf, *objects)
    return Image(elf, folder, phase)


def build_image(straight, phase=0):
    """The CSUB, for a load address `phase` bytes after the start of a cache line. The straight
    lines of code are 56 KB, so only the program that times them has them."""
    sources = [os.path.join(HERE, name) for name in ("harness.c", "kernels.S")]
    with tempfile.TemporaryDirectory() as folder:
        return link(sources, folder, phase, ["-DSTRAIGHT"] if straight else [])


def csub_text(name, types, data):
    # The first word is where the entry is, in words from the word after it.
    words = [0] + [int.from_bytes(data[i : i + 4], "little") for i in range(0, len(data), 4)]
    rows = [" ".join(f"{w:08X}" for w in words[i : i + 8]) for i in range(0, len(words), 8)]
    return "\n".join([f"CSUB {name} {types}", *rows, "END CSUB"]) + "\n"


def read(name):
    with open(os.path.join(HERE, name)) as f:
        return f.read()


def fill(text, names):
    def value(match):
        if match[1] not in names:
            raise BuildError(f"nothing is called {match[1]}")
        return str(names[match[1]])

    return re.sub(r"\{(\w+)\}", value, text)


def check_lines(name, text):
    for number, line in enumerate(text.split("\n"), 1):
        if len(line) > MAX_LINE:
            raise BuildError(f"{name}, line {number}: longer than {MAX_LINE} characters")


def render(name):
    phase = PROGRAMS[name]
    text = re.sub(r"\{include (\S+)\}\n", lambda m: read(m[1]), read(name + ".in"))
    names = {"program": name}
    if phase is not None:
        image = build_image(straight=name == "tm_core", phase=phase)
        names |= {kernel: row[0] for kernel, row in image.kernels.items()}
        names |= {"phase": phase, "csub": csub_text("tm", "integer", image.data)}
    text = fill(text, names)
    check_lines(name, text)
    return text


def main(args):
    if args not in ([], ["--check"]):
        print(__doc__, file=sys.stderr)
        return 2
    status = 0
    for name in PROGRAMS:
        path = os.path.join(HERE, name + ".bas")
        text = render(name).encode()
        if not args:
            with open(path, "wb") as f:
                f.write(text)
            print(f"{name}.bas: {len(text)} bytes")
            continue
        try:
            with open(path, "rb") as f:
                same = f.read() == text
        except FileNotFoundError:
            same = False
        print(f"{name}.bas: {'as its source' if same else 'NOT what its source gives'}")
        status |= not same
    return int(status)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except BuildError as error:
        sys.exit(f"build.py: {error}")
