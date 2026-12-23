import io
import os
import tempfile
import unittest

import compare

GOOD = """FORMAT,2
PROGRAM,tm_core
UNIT,cycles
FIRMWARE,7.000056
CPU,480000000
DATE,22-12-2026 19:00:00
CODE,081603A0
MODE,1.8
RESULT,tm_core,add_dep,-,0,0,16000,17000,18000,18010,35000,36000,38000
RESULT,tm_core,mul_dep,-,0,0,16000,17000,18000,18010,35000,36000,38000
MODE,8.12
RESULT,tm_core,add_dep,-,0,0,16000,17000,18000,18010,35000,36000,38000
END,3
"""


# size, stride, operations; the lowest, middle and highest run of N turns, and of 2N
FIGURES = "-,0,0,16000,17000,18000,18010,35000,36000,38000"
N = "17000,18000,18010"
TWICE = "35000,36000,38000"


class CompareTest(unittest.TestCase):
    def run_tool(self, one, two):
        with tempfile.TemporaryDirectory() as folder:
            paths = [os.path.join(folder, n) for n in ("board.csv", "emulator.csv")]
            for path, text in zip(paths, (one, two)):
                with open(path, "w", newline="") as f:
                    f.write(text)
            out, err = io.StringIO(), io.StringIO()
            return compare.main(paths, out, err), out.getvalue(), err.getvalue()

    def refused(self, one, two, word):
        status, out, err = self.run_tool(one, two)
        self.assertEqual(status, 1, out)
        self.assertEqual(out, "")
        self.assertRegex(err, word)

    def test_two_files_give_one_table(self):
        other = GOOD.replace(f"mul_dep,{FIGURES}", "mul_dep,-,0,0,16000,17000,18000,18010,35000,54000,55000")
        status, out, err = self.run_tool(other, GOOD)
        self.assertEqual((status, err), (0, ""))
        rows = [line.split() for line in out.splitlines()]
        self.assertIn(
            ["1.8", "mul_dep", "-", "0", "0", "2.250", "1.125", "2.00"], rows
        )
        self.assertIn(
            ["8.12", "add_dep", "-", "0", "0", "1.125", "1.125", "1.00"], rows
        )
        self.assertEqual(len([r for r in rows if "tm_core" not in r and "_dep" in " ".join(r)]), 3)

    def test_the_boards_line_ends_are_taken(self):
        status, _, err = self.run_tool(GOOD.replace("\n", "\r\n"), GOOD)
        self.assertEqual((status, err), (0, ""))

    def test_facts_are_shown_side_by_side(self):
        facts = (
            GOOD.replace("tm_core", "tm_facts")
            .replace(f"RESULT,tm_facts,add_dep,{FIGURES}", "FACT,FLASH_ACR,52002000,00000032")
            .replace(f"RESULT,tm_facts,mul_dep,{FIGURES}", "FACT,CCR,E000ED14,00070200")
        )
        status, out, err = self.run_tool(facts, facts.replace("00070200", "00000200"))
        self.assertEqual((status, err), (0, ""))
        rows = [line.split() for line in out.splitlines()]
        self.assertIn(["1.8", "CCR", "E000ED14", "00070200", "00000200", "differs"], rows)
        self.assertIn(["1.8", "FLASH_ACR", "52002000", "00000032", "00000032"], rows)

    def test_the_cost_is_the_middle_of_2n_less_the_middle_of_n(self):
        other = GOOD.replace(f"mul_dep,{FIGURES}", "mul_dep,-,0,0,16000,1,18000,90000,2,42000,99000")
        status, out, err = self.run_tool(other, GOOD)
        self.assertEqual((status, err), (0, ""))
        rows = [line.split() for line in out.splitlines()]
        self.assertIn(["1.8", "mul_dep", "-", "0", "0", "1.500", "1.125", "1.33"], rows)

    def test_a_file_with_no_result_and_no_fact_is_an_error(self):
        empty = GOOD[: GOOD.index("CODE")] + "END,0\n"
        self.refused(empty, empty, "no RESULT or FACT")
        self.refused(GOOD, empty, "no RESULT or FACT")

    def test_a_missing_line_is_an_error(self):
        short = GOOD.replace(
            f"RESULT,tm_core,mul_dep,{FIGURES}\n", ""
        ).replace("END,3", "END,2")
        self.refused(short, GOOD, "mul_dep")
        self.refused(GOOD, short, "mul_dep")

    def test_a_line_lost_from_one_file_is_an_error(self):
        lost = GOOD.replace(f"RESULT,tm_core,mul_dep,{FIGURES}\n", "")
        self.refused(lost, lost, "END says 3")

    def test_a_cut_file_is_an_error(self):
        self.refused(GOOD.replace("END,3\n", ""), GOOD, "cut")
        self.refused(GOOD[: GOOD.index("MODE,8.12")], GOOD, "cut")
        self.refused(GOOD + "MODE,1.8\n", GOOD, "after END")
        self.refused("", GOOD, "FORMAT")

    def test_a_cut_line_is_an_error(self):
        self.refused(GOOD.replace("36000,38000\nEND", "36000\nEND"), GOOD, "line 12")
        self.refused(GOOD.replace("36000,38000\nEND", "36000,\nEND"), GOOD, "line 12")

    def test_a_line_with_too_few_or_too_many_fields_is_an_error(self):
        whole = (
            "FORMAT,2",
            "PROGRAM,tm_core",
            "UNIT,cycles",
            "FIRMWARE,7.000056",
            "CPU,480000000",
            "CODE,081603A0",
            "MODE,1.8",
            "ARRAY,src,D173F600",
            "PAGE,0,24000000",
            f"RESULT,tm_core,add_dep,{FIGURES}",
            "FACT,CCR,E000ED14,00070200",
            "END,3",
        )
        for line in whole:
            kind = line.split(",")[0]
            for cut in (kind, line.rsplit(",", 1)[0], line + ",1"):
                with self.subTest(line=cut):
                    # the last line of a file that stops there
                    self.refused(GOOD[: GOOD.index("END")] + cut, GOOD, "not a whole line")

    def test_another_firmware_program_unit_or_clock_is_an_error(self):
        self.refused(GOOD.replace("7.000056", "7.000005"), GOOD, "FIRMWARE")
        self.refused(GOOD.replace("tm_core", "tm_mem"), GOOD, "PROGRAM")
        self.refused(GOOD.replace("UNIT,cycles", "UNIT,us"), GOOD, "UNIT")
        self.refused(GOOD.replace("480000000", "400000000"), GOOD, "CPU")

    def test_another_format_version_is_an_error(self):
        for version in ("1", "3"):
            other = GOOD.replace("FORMAT,2", f"FORMAT,{version}")
            self.refused(other, GOOD, "FORMAT")
            self.refused(other, other, "FORMAT")

    def test_a_header_that_is_not_there_is_an_error(self):
        for name in ("FORMAT", "PROGRAM", "UNIT", "FIRMWARE", "CPU"):
            lines = [li for li in GOOD.splitlines(True) if not li.startswith(name + ",")]
            self.refused("".join(lines), "".join(lines), name)

    def test_the_same_line_twice_is_an_error(self):
        twice = GOOD.replace("mul_dep", "add_dep")
        self.refused(twice, twice, "twice")

    def test_a_different_count_of_operations_is_an_error(self):
        self.refused(GOOD.replace("0,0,16000", "0,0,8000", 1), GOOD, "operations")

    def test_a_difference_that_is_not_positive_is_marked(self):
        for middle in ("18000", "17997"):  # nothing more than the middle of N, and less
            odd = GOOD.replace(TWICE, f"17000,{middle},38000", 1)
            for pair, cells in (((odd, GOOD), ["<=0", "1.125"]), ((GOOD, odd), ["1.125", "<=0"])):
                status, out, err = self.run_tool(*pair)
                self.assertEqual((status, err), (0, ""))
                rows = [line.split() for line in out.splitlines()]
                self.assertIn(["1.8", "add_dep", "-", "0", "0", *cells, "none"], rows)

    def test_code_or_data_at_another_address_is_noted(self):
        good = GOOD.replace("MODE,1.8\n", "ARRAY,src,D173F600\nMODE,1.8\nPAGE,0,24000000\n")
        self.assertNotIn("note", self.run_tool(good, good)[1])
        for name, one, two in (
            ("CODE", "081603A0", "081203A0"),
            ("ARRAY src", "D173F600", "D1F3F600"),
            ("1.8 PAGE 0", "24000000", "D0000000"),
        ):
            status, out, err = self.run_tool(good, good.replace(one, two))
            self.assertEqual((status, err), (0, ""))
            self.assertEqual(out.splitlines()[0], f"note: {name} is {one} in one and {two} in the other")

    def test_a_figure_of_nothing_is_an_error(self):
        self.refused(GOOD.replace("16000,17000", "0,17000", 1), GOOD, "line 9")

    def test_runs_that_are_not_in_order_or_are_negative_are_an_error(self):
        for good, bad in (
            (N, "18001,18000,18010"),
            (N, "17000,18011,18010"),
            (N, "-1,18000,18010"),
            (TWICE, "36001,36000,38000"),
            (TWICE, "35000,38001,38000"),
            (TWICE, "-1,36000,38000"),
        ):
            with self.subTest(figures=bad):
                self.refused(GOOD.replace(good, bad, 1), GOOD, "line 9")

    def test_a_file_that_is_not_there_is_an_error(self):
        err = io.StringIO()
        self.assertEqual(compare.main(["/no/such", "/no/such"], io.StringIO(), err), 1)
        self.assertIn("/no/such", err.getvalue())


if __name__ == "__main__":
    unittest.main()
