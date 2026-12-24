"""Checks runtime/java.qx against values Java is known to give.

    QXIDE=PATH python -m unittest test_runtime        (from tools/porter)

The expected values come from the Java documentation, from well-known results such as
`new Random(42)`, or from the arithmetic in this file. None of them came from the porter.
"""

import os
import struct
import subprocess
import tempfile
import unittest
from decimal import ROUND_HALF_UP, Decimal
from pathlib import Path

HERE = Path(__file__).parent
EXE = os.environ.get("QXIDE")
ENGINES = os.environ.get("QXIDE_ENGINES", "ast,ir,jit").split(",")


def evaluate(exe, engine, exprs, setup="", library=None):
    """Runs one program that prints each expression, and returns the printed lines."""
    library = library or (HERE / "runtime" / "java.qx").read_text(encoding="utf-8")
    body = "".join(f"    io.writeLine({e});\n" for e in exprs)
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "t.qx"
        path.write_text(f"{library}\nvoid main() {{\n{setup}{body}}}\n", encoding="utf-8")
        cmd = [exe, "run", str(path), "--edition", "2026", "--engine", engine]
        done = subprocess.run(cmd, capture_output=True, timeout=120)
    if done.returncode:
        raise AssertionError(done.stderr.decode("utf-8", "replace")[:900])
    return done.stdout.decode("utf-8").replace("\r\n", "\n").split("\n")[:-1]


def java_double(d):
    """`Double.toString` by the rule in its documentation, from Python's shortest digits."""
    sign, digits, exp = Decimal(repr(d)).as_tuple()
    text = "".join(map(str, digits)).rstrip("0") or "0"
    point = len(digits) + exp
    if 1e-3 <= abs(d) < 1e7:
        text = text.ljust(max(point, 0), "0")
        whole, part = (text[:point], text[point:]) if point > 0 else ("0", "0" * -point + text)
        out = f"{whole}.{part or '0'}"
    else:
        out = f"{text[0]}.{text[1:] or '0'}E{point - 1}"
    return "-" * sign + out


def java_hash(s):
    h = 0
    for c in s:
        h = (31 * h + ord(c)) & 0xFFFFFFFF
    return h


def hash_order(keys, size=16):
    """The order in which a `HashMap` gives distinct string keys that were only added.

    A bucket keeps the order of insertion, so sorting by bucket in the final table is enough.
    """
    while len(keys) > size * 3 // 4:
        size *= 2
    return sorted(keys, key=lambda k: (java_hash(k) ^ java_hash(k) >> 16) & (size - 1))


def lit(d):
    return f"math.longBitsToDouble({struct.unpack('<q', struct.pack('<d', d))[0]}L)"


@unittest.skipUnless(EXE, "set QXIDE to a built qxide")
class RuntimeTest(unittest.TestCase):
    def check(self, pairs, setup=""):
        for engine in ENGINES:
            got = evaluate(EXE, engine, [e for e, _ in pairs], setup)
            for (expr, want), have in zip(pairs, got, strict=True):
                with self.subTest(engine=engine, expr=expr):
                    self.assertEqual(have, want)

    def test_random_gives_javas_sequences(self):
        # `new Random(42)` and `new Random(0)`, as printed by any JDK.
        self.check(
            [
                ('"" + a.nextInt()', "-1170105035"),
                ('"" + a.nextInt()', "234785527"),
                ('"" + a.nextInt()', "-1360544799"),
                ('"" + b.nextIntBelow(10)', "0"),
                ('"" + b.nextIntBelow(10)', "3"),
                ('"" + b.nextIntBelow(10)', "8"),
                ('"" + b.nextIntBelow(100)', str((205897768 >> 1) % 100)),
                ('"" + c.nextLong()', "-5025562857975149833"),
                ("doubleText(d.nextDouble())", "0.7275636800328681"),
                # Java prints 1.1419053154730547: its `StrictMath.log` is one unit off in the last place here.
                ("doubleText(e.nextGaussian())", "1.141905315473055"),
                ("doubleText(f.nextDouble())", "0.730967787376657"),
                ("doubleText(g.nextGaussian())", "0.8025330637390305"),
            ],
            "".join(f"JavaRandom {v} = newRandom({s}L);\n" for v, s in zip("abcdefg", [42] * 5 + [0] * 2)),
        )

    def test_double_text(self):
        values = [1.0, 0.1, 100.0, 1e7, 9999999.0, 12345678.9, 0.001, 0.0009999, 1e10, 1e21, 1e-5, 1.5e300]
        values += [123456.789, 5e-310, 1.7976931348623157e308, 2.2250738585072014e-308, 1 / 3, 100 / 3, -2.5, 1e23]
        # Exactly between two texts of the same length: the even digit wins.
        values += [1 + 2**-17, 1 + 3 * 2**-17, 562949953421312.25, 562949953421312.75, -562949953421313.25, 2.0**70, 2.0**-24]
        pairs = [(f"doubleText({lit(v)})", java_double(v)) for v in values]
        pairs += [
            ("doubleText(4.9e-324)", "4.9E-324"),
            ("doubleText(1.0 / 0.0)", "Infinity"),
            ("doubleText(-1.0 / 0.0)", "-Infinity"),
            ("doubleText(0.0 / 0.0)", "NaN"),
            ("doubleText(-0.0)", "-0.0"),
            ("doubleText(1e7)", "1.0E7"),
        ]
        self.check(pairs)

    def test_float_text(self):
        self.check(
            [
                ("floatText(16777216f)", "1.6777216E7"),
                ("floatText(1.1f)", "1.1"),
                ("floatText(0.0001f)", "1.0E-4"),
                ("floatText(1.1f * 3)", "3.3000002"),
                ("floatText(3.4028235e38f)", "3.4028235E38"),
                ("floatText(1e-45f)", "1.4E-45"),
                ("floatText(-2396745.25f)", "-2396745.2"),
                ("floatText(2396745.75f)", "2396745.8"),
                ("floatText(1.0f + 1.0f / 1024 / 128)", "1.0000076"),
            ]
        )

    def test_fixed_text_rounds_the_shortest_digits_half_up(self):
        cases = [(0.125, 2), (0.375, 2), (2.5, 0), (0.05, 1), (1e10, 3), (999.9999, 2), (0.0004, 3), (0.0, 2)]
        cases += [(123456.789, 1), (9.995, 2), (0.0005, 3), (1e-10, 2), (99.5, 0)]
        pairs = []
        for d, n in cases:
            want = Decimal(repr(d)).quantize(Decimal(1).scaleb(-n), ROUND_HALF_UP)
            pairs.append((f"fixedText({lit(d)}, {n})", f"{want:f}"))
        self.check(pairs + [("fixedText(-1.005, 2)", "-1.01")])

    def test_text(self):
        self.check(
            [
                ('"" + textHash("hello")', "99162322"),
                ('"" + textHash("Hello World")', "-862545276"),
                ('"" + textHash("")', "0"),
                ('"" + compareText("apple", "banana")', "-1"),
                ('"" + compareText("abc", "ab")', "1"),
                ('"[" + trimText(" \\t a b \\n") + "]"', "[a b]"),
                ('"" + len(splitText("a,b,,", ","))', "2"),
                ('"" + len(splitText("", ","))', "1"),
                ('"" + len(splitText(",a", ","))', "2"),
                ('"" + lastIndexOf("a.b.c", ".")', "3"),
                ('"" + indexOfFrom("abcabc", "b", 2)', "4"),
                ('"" + indexOfFrom("abc", "z", -5)', "-1"),
                ('charText(65) + charCode("a")', "A97"),
                ('groupedText(-1234567L) + groupedText(999L)', "-1,234,567999"),
            ]
        )

    def test_whole_numbers(self):
        self.check(
            [
                ('"" + absInt32(-2147483648)', "-2147483648"),
                ('"" + floorMod(-7, 3) + floorDiv(-7, 3)', "2-3"),
                ('"" + floorModLong(-1L, 16L) + " " + floorDivLong(-1L, 16L)', "15 -1"),
                ('radixText(-255L, 16)', "-ff"),
                ('radixText(-9223372036854775808L, 10)', "-9223372036854775808"),
                ('bitsText(-1 & 0xFFFFFFFFL, 4)', "ffffffff"),
                ('bitsText(5L, 1)', "101"),
                ('"" + parseIntStrict("-2147483648", 10)', "-2147483648"),
                ('"" + parseIntStrict("+7f", 16)', "127"),
                ('"" + parseLongStrict("9223372036854775807", 10)', "9223372036854775807"),
                ('"" + bitCount(-1L) + " " + leadingZeros(1L, 32) + " " + trailingZeros(8L, 32)', "64 31 3"),
                ('"" + rotateLeft(-2147483648, 1)', "1"),
                ('"" + longHash(-1L) + " " + longHash(4294967296L)', "0 1"),
            ]
        )

    def test_real_numbers(self):
        self.check(
            [
                ('"" + roundLong(-2.5) + " " + roundLong(2.5) + " " + roundLong(0.49999999999999994)', "-2 3 0"),
                ('"" + roundInt(-0.5f) + " " + roundInt(1e20f)', "0 2147483647"),
                ('doubleText(rint(2.5)) + doubleText(rint(3.5)) + doubleText(rint(-0.2))', "2.04.0-0.0"),
                ('doubleText(maxDouble(-0.0, 0.0)) + doubleText(minDouble(0.0, -0.0))', "0.0-0.0"),
                ('doubleText(maxDouble(1.0, 0.0 / 0.0)) + doubleText(maxDouble(0.0 / 0.0, 1.0))', "NaNNaN"),
                ('"" + compareDoubles(0.0, -0.0) + compareDoubles(0.0 / 0.0, 1.0 / 0.0)', "11"),
                ('"" + doubleHash(1.0) + " " + booleanHash(true)', "1072693248 1231"),
            ]
        )

    def test_hash_map_order(self):
        words = "the quick brown fox jumps over the lazy dog while seven wizards mix acid jelly".split()
        words = list(dict.fromkeys(words))
        many = [f"key{i}" for i in range(200)]
        setup = "HashMap<String, int> m = new HashMap(new TextKeys(), false, 16, 0, new List(), null, null);\n"
        setup += "HashMap<String, int> l = new HashMap(new TextKeys(), true, 16, 0, new List(), null, null);\n"
        setup += "HashMap<String, int> n = new HashMap(new TextKeys(), false, 16, 0, new List(), null, null);\n"
        setup += "HashMap<String, int> c = new HashMap(new TextKeys(), false, 16, 0, new List(), null, null);\n"
        for w in words:
            setup += f'm.put("{w}", {len(w)}); l.put("{w}", {len(w)});\n'
        setup += 'for i in 0..200 { n.put("key" + i, i); }\nc.putAll(n);\n'
        setup += 'l.remove("fox"); l.put("fox", 9); l.put("the", 7);\n'
        linked = [w for w in words if w != "fox"] + ["fox"]
        text = "{" + ", ".join(f"{w}={ {'the': 7, 'fox': 9}.get(w, len(w)) }" for w in linked) + "}"
        self.check(
            [
                ('" ".join(m.keySet().toArray())', " ".join(hash_order(words))),
                ('" ".join(n.keySet().toArray())', " ".join(hash_order(many))),
                ('" ".join(c.keySet().toArray())', " ".join(hash_order(many, 512))),
                ('mapText(l, k -> k, v -> "" + v)', text),
                ('"" + orElse(n.get("key77"), -1) + orElse(n.get("nokey"), -1)', "77-1"),
                ('"" + orElse(n.remove("key77"), -1) + n.size() + n.containsKey("key77")', "77199false"),
                ('"" + n.merge("key5", 10, (a, b) -> a * b) + n.computeIfAbsent("new", k -> k.length())', "503"),
            ],
            setup,
        )

    def test_queues(self):
        setup = """
            ArrayDeque<int> q = new ArrayDeque(new List(), new List(), 0);
            for i in 0..100 { q.add(i); }
            q.addFirst(-1); q.addFirst(-2);
            int sum = 0;
            for i in 0..60 { sum += q.removeFirst(); }
            PriorityQueue<String> p = new PriorityQueue(comparingInt(s -> s.length()), new List());
            for w in "ccc bb aaa a dd b eee cc".splitWhitespace() { p.add(w); }
            String out = "";
            while !p.isEmpty() { out = out + orElse(p.poll(), "") + " "; }
        """
        # By hand: a binary heap ordered by length only.
        self.check(
            [
                ('"" + sum + " " + q.size() + " " + q.removeLast() + " " + orElse(q.peek(), 0)', "1650 42 99 58"),
                ("listText(q.items(), i -> \"\" + i).substring(0, 12)", "[58, 59, 60,"),
                ("trimText(out)", " ".join(heap_order("ccc bb aaa a dd b eee cc".split(), len))),
            ],
            setup,
        )

    def test_lists_and_text_builder(self):
        setup = """
            List<String> l = listOf("pear fig apple kiwi plum date".splitWhitespace());
            Comparator<String> byLength = comparingInt(s -> s.length());
            sortList(l, byLength);
            int[] a = new int[]{5, 3, 9, 1, 7};
            sortArray(a, 1, 5, (x, y) -> compareInts(x, y));
            StringBuilder b = newStringBuilder("abc").append("def").insert(3, "-");
            List<int> r = new List();
            for i in 0..10 { r.add(i); }
            removeIf(r, i -> i % 3 == 0);
            shuffleList(r, newRandom(7L));
        """
        order = [1, 2, 4, 5, 7, 8]
        state = (7 ^ 0x5DEECE66D) & ((1 << 48) - 1)
        for i in range(len(order), 1, -1):
            state = (state * 0x5DEECE66D + 0xB) & ((1 << 48) - 1)
            bits = state >> 17
            j = (i * bits) >> 31 if i & (i - 1) == 0 else bits % i
            order[i - 1], order[j] = order[j], order[i - 1]
        self.check(
            [
                ("listText(l, s -> s)", "[fig, pear, kiwi, plum, date, apple]"),
                ('arrayText(a, i -> "" + i)', "[5, 1, 3, 7, 9]"),
                ('b.toString() + b.length() + b.reverse().toString()', "abc-def7fed-cba"),
                ('b.deleteCharAt(0).delete(1, 3).toString()', "ecba"),
                ('listText(r, i -> "" + i)', str(order)),
                ('"" + itemsHash(new int[]{1, 2, 3}, i -> i)', "30817"),
                ('"" + indexWhere(l, s -> s == "plum") + removeFirstWhere(l, s -> s == "x")', "3false"),
            ],
            setup,
        )


def heap_order(items, key):
    """What a `PriorityQueue` gives back, from its documented sift steps."""
    heap, out = [], []
    for x in items:
        heap.append(x)
        k = len(heap) - 1
        while k and key(x) < key(heap[(k - 1) // 2]):
            heap[k], k = heap[(k - 1) // 2], (k - 1) // 2
        heap[k] = x
    while heap:
        out.append(heap[0])
        x = heap.pop()
        if not heap:
            break
        k = 0
        while 2 * k + 1 < len(heap):
            c = 2 * k + 1
            if c + 1 < len(heap) and key(heap[c]) > key(heap[c + 1]):
                c += 1
            if key(x) <= key(heap[c]):
                break
            heap[k], k = heap[c], c
        heap[k] = x
    return out


if __name__ == "__main__":
    unittest.main()
