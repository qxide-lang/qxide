"""Tests of java_const.py: what Java computes while it compiles.

    python -m unittest test_const        (in tools/porter)

The values follow from the Java Language Specification and, for the text of a number, from the
documentation of Double.toString in JDK 21. They need neither Java nor Qxide.
"""

import math
import unittest

from java_const import Const, decimal, evaluate, fits, nearest
from java_front import parse


def value(text, **names):
    """The constant of a Java expression."""
    tree = parse(f"class Main {{ Object x = {text}; }}")
    field = next(m for d in tree.types for m in d.members if m.k == "field")
    return evaluate(field.init, lambda e: names.get(e.name))


class Constants(unittest.TestCase):
    def check(self, *pairs, **names):
        for text, want in pairs:
            with self.subTest(text):
                self.assertEqual(value(text, **names), want and Const(*want))

    def test_whole_numbers(self):
        self.check(
            ("2147483647 + 1", ("int", -2147483648)),
            ("2147483647 + 1L", ("long", 2147483648)),
            ("-7 / 2", ("int", -3)),
            ("-7 % 3", ("int", -1)),
            ("7 % -3", ("int", 1)),
            ("-2147483648 / -1", ("int", -2147483648)),
            ("1 << 33", ("int", 2)),
            ("1L << 33", ("long", 8589934592)),
            ("-1 >>> 28", ("int", 15)),
            ("-1 >> 28", ("int", -1)),
            ("1 << -1", ("int", -2147483648)),
            ("~5 & 0xFF", ("int", 250)),
            ("'a' + 1", ("int", 98)),
            ("1 / 0", None),
            ("1 % 0", None),
        )

    def test_casts(self):
        self.check(
            ("(byte) 200", ("byte", -56)),
            ("(char) -1", ("char", 65535)),
            ("(short) 70000", ("short", 4464)),
            ("(int) 3e10", ("int", 2147483647)),
            ("(byte) 3e10", ("byte", -1)),
            ("(long) -1e30", ("long", -(2**63))),
            ("(int) (0.0 / 0.0)", ("int", 0)),
            ("(int) -3.9", ("int", -3)),
            ("(float) 16777217", ("float", 16777216.0)),
            ("(double) 1 / 2", ("double", 0.5)),
            ("(String) \"a\"", ("String", "a")),
            ("(Integer) 5", None),
        )

    def test_real_numbers(self):
        self.check(
            ("1 / 2 * 1.0", ("double", 0.0)),
            ("0.1f + 0.2f", ("float", nearest(0.30000001192092896, "float"))),
            ("0.1 + 0.2", ("double", 0.30000000000000004)),
            ("1.0 / 0", ("double", math.inf)),
            ("-1.0 / 0.0", ("double", -math.inf)),
            ("5.5 % -2", ("double", 1.5)),
            ("1e300 * 1e10", ("double", math.inf)),
            ("0.1f == 0.1", ("boolean", False)),
            ("0.5f == 0.5", ("boolean", True)),
        )
        self.assertTrue(math.isnan(value("0.0 / 0.0").value))
        self.assertEqual(math.copysign(1, value("-0.0").value), -1)

    def test_conditions(self):
        self.check(
            ("1 < 2 && !(3 >= 4)", ("boolean", True)),
            ("true ^ true | false", ("boolean", False)),
            ("\"a\" == \"a\"", ("boolean", True)),
            ("true ? 'a' : 98", ("char", 97)),
            ("false ? 'a' : 98", ("char", 98)),
            ("false ? 'a' : -1", ("int", -1)),
            ("true ? 'a' : 70000", ("int", 97)),
            ("true ? 1 : 2.0", ("double", 1.0)),
            ("true ? (byte) 1 : (short) 2", ("short", 1)),
            ("true ? 1 : \"a\"", None),
        )

    def test_texts(self):
        self.check(
            ("1 + 2 + \"a\" + 1 + 2", ("String", "3a12")),
            ("'a' + 'b' + \"c\"", ("String", "195c")),
            ("\"\" + 'a' + 'b'", ("String", "ab")),
            ("\"\" + 1.0f + 2.50 + 1e10 + 10L + true", ("String", "1.02.51.0E1010true")),
            ("\"\" + (char) 66 + (byte) 200", ("String", "B-56")),
            ("\"\\uD83D\" + \"\\uDE00\"", ("String", "\U0001F600")),
            ("\"a\" + null", None),
            ("\"a\".length()", None),
        )

    def test_names(self):
        self.check(("A * 2 + B", ("int", 10)), ("A + C", None), A=Const("int", 4), B=Const("byte", 2))

    def test_what_fits(self):
        self.assertTrue(fits(Const("int", 127), "byte") and fits(Const("int", 65535), "char"))
        self.assertFalse(fits(Const("int", 128), "byte") or fits(Const("int", -1), "char") or fits(Const("double", 1.0), "byte"))


class Decimals(unittest.TestCase):
    def check(self, kind, *pairs):
        for v, want in pairs:
            with self.subTest(want):
                self.assertEqual(decimal(nearest(v, kind), kind), want)

    def test_doubles(self):
        self.check(
            "double",
            (1.0, "1.0"),
            (0.001, "0.001"),
            (0.0001, "1.0E-4"),
            (9999999.0, "9999999.0"),
            (1e7, "1.0E7"),
            (123456.789, "123456.789"),
            (100.0, "100.0"),
            (1e23, "1.0E23"),
            (2.0e-3, "0.002"),
            (0.012345, "0.012345"),
            (4.9e-324, "4.9E-324"),
            (1.7976931348623157e308, "1.7976931348623157E308"),
            (2.2250738585072014e-308, "2.2250738585072014E-308"),
            (1 + 2.0**-17, "1.0000076293945312"),
            (2.0**-44, "5.684341886080802E-14"),
            (-1234.5, "-1234.5"),
            (-0.0, "-0.0"),
            (math.inf, "Infinity"),
        )

    def test_floats(self):
        self.check(
            "float",
            (16777216, "1.6777216E7"),
            (0.1, "0.1"),
            (3.4028234663852886e38, "3.4028235E38"),
            (1.401298464324817e-45, "1.4E-45"),
            (1.17549435e-38, "1.1754944E-38"),
            (2.0**-24, "5.9604645E-8"),
            (33554432, "3.3554432E7"),
            (8388608, "8388608.0"),
        )

    def test_that_python_reads_them_back(self):
        x = 1
        for _ in range(3000):
            # The numbers of java.util.Random are good enough to pick bits.
            x = (x * 0x5DEECE66D + 0xB) % 2**64
            v = math.ldexp(1 + (x >> 12) / 2**52, (x & 1023) - 512)
            s = decimal(v, "double")
            self.assertEqual(float(s), v)
            self.assertLessEqual(len(s.partition("E")[0].replace(".", "").strip("0")), len(repr(v).partition("e")[0].replace(".", "").strip("0")))


if __name__ == "__main__":
    unittest.main()
