#!/usr/bin/env python3
"""Puts two result files of one timing program side by side.

    python3 compare.py board/tm_core.csv emulator/tm_core.csv

The table has, for each line, the cycles (or microseconds) of one operation in the first file and
in the second, from the middle run of 2N turns less the middle run of N, and the first divided by
the second. For tm_facts it has both values, and `differs` where they are not the same. A figure
that is not above zero measured nothing: it shows as `<=0`, and its ratio as `none`. If the code,
an array or a page was at another address, a note above the table says so. Two files that do not
have the same lines, or are not of the same program, firmware and format, and a file with no result,
are an error and give no table.
"""

import re
import sys

FORMAT = "2"
SAME = ("PROGRAM", "UNIT", "FIRMWARE", "CPU")
# the fields after the first, in each kind of line that is read
FIELDS = dict.fromkeys(("FORMAT", *SAME, "CODE", "MODE", "END"), 1)
FIELDS |= {"ARRAY": 2, "PAGE": 2, "FACT": 3, "RESULT": 12}


class CompareError(Exception):
    pass


def load(path):
    """The header of a file, its lines: {(mode, name, ...): value}, and where the code, the arrays
    and the pages were: {name: address}."""
    try:
        with open(path, encoding="ascii") as f:
            lines = f.read().split("\n")
    except (OSError, UnicodeDecodeError) as error:
        raise CompareError(f"{path}: {error}") from None
    header, rows, places, mode, end = {}, {}, {}, "-", None
    for number, line in enumerate(lines, 1):
        if not line:
            continue

        def bad(why):
            return CompareError(f"{path}, line {number}: {why}: {line}")

        if end is not None:
            raise bad("after END")
        kind, *rest = line.split(",")
        if len(rest) != FIELDS.get(kind, len(rest)):
            raise bad("not a whole line")
        if kind in ("FORMAT", *SAME):
            header[kind] = rest
        elif kind == "MODE":
            mode = rest[0]
        elif kind in ("CODE", "ARRAY"):
            places[" ".join([kind, *rest[:-1]])] = rest[-1]
        elif kind == "PAGE":
            places[" ".join([mode, kind, *rest[:-1]])] = rest[-1]
        elif kind == "END":
            end = rest
        elif kind in ("RESULT", "FACT"):
            key, value = result(rest) if kind == "RESULT" else fact(rest)
            if value is None:
                raise bad("not a whole line")
            if (mode, *key) in rows:
                raise bad("the same line twice")
            rows[(mode, *key)] = value
    for name in ("FORMAT", *SAME):
        if name not in header:
            raise CompareError(f"{path}: there is no {name} line")
    if header["FORMAT"] != [FORMAT]:
        raise CompareError(f"{path}: FORMAT is {header['FORMAT']}, and I know {FORMAT}")
    if end is None:
        raise CompareError(f"{path}: the file is cut: it has no END")
    if end != [str(len(rows))]:
        raise CompareError(f"{path}: END says {','.join(end)} lines and there are {len(rows)}")
    if not rows:
        raise CompareError(f"{path}: there is no RESULT or FACT line")
    return header, rows, places


def result(fields):
    """A RESULT line is its key and six figures: the lowest, the middle and the highest run of N
    turns, and of 2N. What it gives is the middle of 2N less the middle of N."""
    # no number of a line can be negative
    if not all(re.fullmatch(r"\d+", f) for f in fields[3:]):
        return None, None
    operations, *runs = map(int, fields[5:])
    if operations <= 0 or any(three != sorted(three) for three in (runs[:3], runs[3:])):
        return None, None
    return tuple(fields[1:5]), (operations, runs[4] - runs[1])


def fact(fields):
    if not re.fullmatch(r"[0-9A-F]{8}", fields[2]):
        return None, None
    return tuple(fields[:2]), fields[2]


def cost(operations, taken):
    return f"{taken / operations:.3f}" if taken > 0 else "<=0"


def table(paths):
    (head_a, a, places_a), (head_b, b, places_b) = map(load, paths)
    for name in SAME:
        if head_a[name] != head_b[name]:
            raise CompareError(f"{name} is {head_a[name]} in one and {head_b[name]} in the other")
    for path, missing in ((paths[0], b.keys() - a.keys()), (paths[1], a.keys() - b.keys())):
        if missing:
            names = "; ".join(" ".join(key) for key in sorted(missing))
            raise CompareError(f"{path}: these lines are not there: {names}")
    rows = []
    for key, one in a.items():
        two = b[key]
        if isinstance(one, str):
            rows.append([*key, one, two, "" if one == two else "differs"])
            continue
        if one[0] != two[0]:
            raise CompareError(
                f"{' '.join(key)}: {one[0]} operations in one and {two[0]} in the other"
            )
        ratio = f"{one[1] / two[1]:.2f}" if one[1] > 0 and two[1] > 0 else "none"
        rows.append([*key, cost(*one), cost(*two), ratio])
    notes = [
        f"note: {name} is {places_a.get(name)} in one and {places_b.get(name)} in the other"
        for name in {**places_a, **places_b}
        if places_a.get(name) != places_b.get(name)
    ]
    title = f"{head_a['PROGRAM'][0]}, {head_a['UNIT'][0]}, firmware {head_a['FIRMWARE'][0]}"
    return notes, title, rows


def main(paths, out, err):
    if len(paths) != 2:
        print(__doc__, file=err)
        return 1
    try:
        notes, title, rows = table(paths)
    except CompareError as error:
        print(f"compare.py: {error}", file=err)
        return 1
    for line in [*notes, f"{title}: first file, second file"]:
        print(line, file=out)
    widths = [max(map(len, column)) for column in zip(*rows)]
    for row in rows:
        print("  ".join(cell.ljust(width) for cell, width in zip(row, widths)).rstrip(), file=out)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:], sys.stdout, sys.stderr))
