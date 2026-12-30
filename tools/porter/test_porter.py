"""Ports the programs of cases/ and examples/, runs them, and compares with what Java prints.

    QXIDE=PATH python -m unittest test_porter        (from tools/porter)

Without QXIDE only the porter runs. QXIDE_ENGINES picks the engines, CASE a part of a name.
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

import java_front
import porter

HERE = Path(__file__).parent
EXE = os.environ.get("QXIDE")
ENGINES = os.environ.get("QXIDE_ENGINES", "ast,ir,jit").split(",")
ONLY = os.environ.get("CASE", "")


def program(members, body):
    java = "import java.util.*;\nimport java.util.function.*;\n"
    return java + f"public class Main {{\n{members}\npublic static void main(String[] args) {{\n{body}\n}}\n}}\n"


def parts(path):
    """The name, the members, the statements of main and the last lines of each part of a file."""
    for part in re.split(r"^=== ", path.read_text(encoding="utf-8"), flags=re.M)[1:]:
        name, rest = part.split("\n", 1)
        source, last = rest.split("\n---\n")
        members, _, body = source.rpartition("main:\n")
        yield name, members, body, last.rstrip("\n").split("\n")


def cases(files=None):
    """The name, the Java program and the expected lines of each case."""
    for path in files or sorted((HERE / "cases").glob("*.txt")):
        for name, members, body, want in parts(path):
            yield name, program(members, body), want
    if not files:
        yield from throwing()
        yield from values()


def throwing():
    """The programs of cases/throws.list: Java prints `ok`, and then throws in the line it is about."""
    for _, members, setup, lines in parts(HERE / "cases" / "throws.list"):
        for line in lines:
            *first, last = line.split("; ")
            body = [setup, 'System.out.println("ok");', *(x + ";" for x in first), f"System.out.println({last});"]
            yield f"throws: {line}", program(members, "\n".join(body)), ["ok", "!stops"]


def values():
    """The programs of cases/values.list, which print the expression of each line, and what Java prints for it."""
    for name, members, setup, lines in parts(HERE / "cases" / "values.list"):
        pairs = [line.split(" => ") for line in lines]
        body = [setup, *(f"System.out.println({e});" for e, _ in pairs)]
        yield f"values: {name}", program(members, "\n".join(body)), [v for _, v in pairs]


def split_codes(want):
    """The codes that a case expects, and the lines that its program prints; without lines it does not run."""
    return [w[1:] for w in want if w.startswith("!J")], [w for w in want if not w.startswith("!J")]


def run(source, engine):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "t.qx"
        path.write_text(source, encoding="utf-8", newline="\n")
        cmd = [EXE, "run", str(path), "--edition", "2026", "--engine", engine]
        done = subprocess.run(cmd, capture_output=True, timeout=120)
    out = done.stdout.decode("utf-8").replace("\r\n", "\n")
    return done.returncode, out, done.stderr.decode("utf-8", "replace")


class CasesTest(unittest.TestCase):
    maxDiff = None

    def test_cases(self):
        for name, java, want in cases():
            if ONLY not in name:
                continue
            with self.subTest(name):
                result = porter.port(java, "Main.java")
                codes = [d.code for d in result.diags]
                expected, want = split_codes(want)
                for code in expected:
                    self.assertIn(code, codes, result.text)
                if not want:
                    continue
                self.assertEqual([str(d) for d in result.diags if d.level == "error"], [])
                self.compare(result.text, want)

    def compare(self, text, want):
        stops = want[-1] == "!stops"
        out = "".join(w + "\n" for w in (want[:-1] if stops else want))
        for engine in ENGINES if EXE else []:
            code, got, err = run(text, engine)
            self.assertEqual((got, code != 0), (out, stops), f"[{engine}] {err[:700]}")

    def test_examples(self):
        for path in sorted((HERE / "examples").glob("*.java")):
            if ONLY not in path.name:
                continue
            with self.subTest(path.name):
                result = porter.port(path.read_text(encoding="utf-8"), path.name)
                self.assertEqual([str(d) for d in result.diags if d.level == "error"], [])
                self.compare(result.text, path.with_suffix(".expected").read_text(encoding="utf-8").rstrip("\n").split("\n"))


class ParserTest(unittest.TestCase):
    def expr(self, text):
        return java_front.Parser(text).expr()

    def test_shift_and_generics_share_characters(self):
        unit = java_front.parse("class A { Map<String, List<Integer>> m; int x = 8 >> 1; }")
        m, x = unit.types[0].members
        self.assertEqual((m.type.name, m.type.args[1].name, x.init.op), ("Map", "List", ">>"))

    def test_cast_or_parenthesis(self):
        self.assertEqual(self.expr("(a) + 1").k, "binary")
        self.assertEqual(self.expr("(int) +1").k, "cast")
        self.assertEqual(self.expr("(A) b").k, "cast")

    def test_numbers(self):
        for text, want in [("017", 15), ("0xFFFFFFFF", -1), ("0b101", 5), ("1_000", 1000), ("-2147483648", -(2**31))]:
            self.assertEqual(self.expr(text).value, want, text)
        with self.assertRaises(java_front.JavaError):
            self.expr("0x1FFFFFFFF")

    def test_text_block(self):
        self.assertEqual(self.expr('"""\n    a\n      b\\n\n    """').value, "a\n  b\n\n")


if __name__ == "__main__":
    unittest.main()
