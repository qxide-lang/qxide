"""Runs the Java programs of cases/ and examples/ with a JDK and compares with the expected output.

    python tools/porter/jdk_check.py [--only PART] [--java PATH [ARGUMENTS...]]

The expected output was worked out by hand and with separate models, so this is what tells whether
it is really what Java prints. It needs JDK 21 or later and runs one program at a time.
"""

import argparse
import os
import subprocess
import tempfile
from pathlib import Path

from test_porter import HERE, cases, split_codes

OPTIONS = ["-Xmx512m", "-Dstdout.encoding=UTF-8", "-Dstderr.encoding=UTF-8"]


def programs():
    """Name, file name, source and expected lines of every program that prints something."""
    for name, java, want in cases():
        _, lines = split_codes(want)
        if lines:
            yield name, "Main.java", java, lines
    for path in sorted((HERE / "examples").glob("*.java")):
        want = path.with_suffix(".expected").read_text(encoding="utf-8").rstrip("\n").split("\n")
        yield path.stem, path.name, path.read_text(encoding="utf-8"), want


def run(java, file, source):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / file
        path.write_text(source, encoding="utf-8", newline="\n")
        done = subprocess.run([*java, *OPTIONS, str(path)], capture_output=True, timeout=120)
    return done.returncode, done.stdout.decode("utf-8").replace("\r\n", "\n"), done.stderr.decode("utf-8", "replace")


def main():
    home = os.environ.get("JAVA_HOME")
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("--only", default="", help="a part of the names to run")
    p.add_argument("--java", nargs="+", default=[str(Path(home, "bin", "java")) if home else "java"])
    a = p.parse_args()
    good = bad = 0
    for name, file, source, want in programs():
        if a.only not in name:
            continue
        stops = want[-1] == "!stops"
        out = "".join(w + "\n" for w in (want[:-1] if stops else want))
        code, got, err = run(a.java, file, source)
        if (got, code != 0) == (out, stops):
            good += 1
        else:
            bad += 1
            print(f"=== {name}: exit {code}\n--- Java\n{got}--- expected\n{out}{err[:600]}")
    print(f"{good} as expected, {bad} different")
    return bad > 0


if __name__ == "__main__":
    raise SystemExit(main())
