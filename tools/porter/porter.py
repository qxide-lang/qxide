"""Ports a Java file to Qxide (edition 2026). See docs/design/porter.md.

    python tools/porter/porter.py Main.java -o main.qx [--report main.json]

What has no rule is reported with its line and marked in the output with a call of `notPorted`, a
function that does not exist, so that `qxide check` fails until someone has looked at it.
"""

import argparse
import json
import re
import sys
from collections import namedtuple
from pathlib import Path

import java_ctors
import java_front
from java_front import walk
from java_types import Diag
from java_typer import Typer
from qx_code import Code, quote, render
from qx_lower import Lower

# `text` is the Qxide program, `diags` what to look at, `lines` pairs of a Qxide and a Java line.
Result = namedtuple("Result", "text diags lines")
RUNTIME = Path(__file__).parent / "runtime" / "java.qx"
RUNTIME_NOTE = "The behavior of Java's library that this program uses, from tools/porter/runtime."


def runtime_items():
    """The items of runtime/java.qx by name."""
    items, block = {}, []
    for line in RUNTIME.read_text(encoding="utf-8").split("\n") + [""]:
        depth_ends = line == "}" or (line and line[0] not in " /}" and line.rstrip().endswith(("}", ";")))
        block = [*block, line] if line or (block and not block[-1].startswith("//")) else []
        if depth_ends:
            code = next(x for x in block if not x.startswith("//"))
            m = re.match(r"(?:class|interface) (\w+)|final \w+ (\w+)|(?:<[\w, ]+> )?[\w<>\[\]?, ]+? (\w+)\(", code)
            if m:
                items[m[1] or m[2] or m[3]] = "\n".join(block)
            block = []
    return items


def needed(text, items):
    """The runtime items that a program uses, in the order of the file."""
    out, todo = set(), [text]
    while todo:
        code = re.sub(r'"(?:\\.|[^"\\])*"|//[^\n]*', "", todo.pop())
        names = {m[2] for m in re.finditer(r"(\.?)\b([A-Za-z]\w*)\b(?=(\(?))", code) if not m[1] and (m[3] or m[2][0].isupper())}
        for n in (names & items.keys()) - out:
            out.add(n)
            todo.append(items[n])
    return [n for n in items if n in out]


def held(names, items):
    """The runtime classes that must come before the program, whose fields can hold them as null."""
    out, todo = set(), list(names)
    while todo:
        n = todo.pop()
        if n not in out and re.search(r"^class ", items.get(n, ""), flags=re.M):
            out.add(n)
            todo += re.findall(r"^    (\w+)(?:<.*>)?\? \w+;", items[n], flags=re.M)
    return out


def character_tables(unit):
    """Codes of the characters outside ASCII that the program's own text has."""
    text = "".join(str(n.value) if n.type == "String" else chr(n.value) for n in walk(unit) if n.k == "lit" and n.type in ("String", "char"))
    chars = sorted({c for c in text if 127 < ord(c) < 0x10000})
    if not chars:
        return {}
    stop = 'stop("porter: a character is not in the table");'
    codes = [Code(f"{quote(c)} =>", [Code(f"return {ord(c)};")]) for c in chars] + [Code("_ =>", [Code(stop)])]
    texts = [Code(f"{ord(c)} =>", [Code(f"return {quote(c)};")]) for c in chars] + [Code("_ =>", [Code(stop)])]
    out = {}
    for head, value, arms in (("int moreCharCode(String c)", "c", codes), ("String moreCharText(int code)", "code", texts)):
        body = [Code(f"match {value}", arms), Code("while true", [])]
        out[head.split("(")[0].split()[1]] = "\n".join(row for row, _ in render([Code(head, body)]))
    return out


def port(source, name="Main.java"):
    """Ports the text of a Java file."""
    try:
        unit = java_front.parse(source)
    except java_front.JavaError as e:
        line = getattr(e, "line", 0) or int((re.search(r"line (\d+)", str(e)) or [0, 0])[1])
        return Result("", [Diag("J0101", line, str(e))], [])
    typer = Typer(unit)
    insts = list(typer.insts.values())
    main = next((i for i in insts if any(m.static for m in i.methods.get("main", []))), insts[0] if insts else None)
    statics = java_ctors.mark_all(typer, main)
    items = {**runtime_items(), **character_tables(unit)}
    lower = Lower(typer, statics, main, name, items)
    rows = []
    for c in lower.program():
        # Comments stay with the item below them.
        if rows and not (rows[-1][0].startswith("//") or c.body is None and c.text[:5] == "final" == rows[-1][0][:5]):
            rows.append(("", None))
        rows += render([c])
    text = "\n".join(r for r, _ in rows)
    early, used = held(lower.early, items), needed(text, items)
    parts = ["\n\n".join(items[n] for n in used if (n in early) == front) for front in (True, False)]
    front, more = (f"// {RUNTIME_NOTE}\n\n{part}\n\n" if part else "" for part in parts)
    imports = [f"import std.{m};\n" for m in ("io", "math") if re.search(rf"\b{m}\.\w", front + text + more)]
    head = f"// Ported from {name} by tools/porter.\n\n" + "".join(imports) + "\n" * bool(imports) + front
    first = head.count("\n") + 1
    lines = [(first + k, line) for k, (_, line) in enumerate(rows) if line]
    out = (head + text + "\n\n" + more).rstrip("\n") + "\n"
    return Result(out, sorted(typer.diags, key=lambda d: (d.line, d.code)), lines)


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument("input", help="a Java file with all the classes it needs")
    p.add_argument("-o", "--output", help="the Qxide file to write (default: standard output)")
    p.add_argument("--report", help="a JSON file for the diagnostics and the line numbers")
    a = p.parse_args()
    path = Path(a.input)
    result = port(path.read_text(encoding="utf-8-sig"), path.name)
    if a.output:
        Path(a.output).write_text(result.text, encoding="utf-8", newline="\n")
    else:
        sys.stdout.reconfigure(encoding="utf-8")
        print(result.text, end="")
    if a.report:
        found = [{"code": d.code, "level": d.level, "line": d.line, "message": str(d)} for d in result.diags]
        Path(a.report).write_text(json.dumps({"diagnostics": found, "lines": result.lines}, indent=1), encoding="utf-8")
    for d in result.diags:
        print(f"{path.name}:{d}", file=sys.stderr)
    return any(d.level == "error" for d in result.diags)


if __name__ == "__main__":
    sys.exit(main())
