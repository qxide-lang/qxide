"""The type checker: annotates the tree of java_front.py with the model of java_types.py.

What it cannot port is raised as `Unported`, reported with its line, and kept on the statement, so
that the output has a marker there instead of a guess.
"""

from java_calls import Calls
from java_decls import Decls
from java_exprs import Exprs
from java_stmts import Stmts
from java_types import Diag, Ty, Unported, read_library


class Typer(Decls, Stmts, Exprs, Calls):
    """`insts` holds the classes of the program, and `diags` what there is to report."""

    def __init__(self, unit):
        self.lib, self.classes, self.insts, self.minsts = read_library(), {}, {}, {}
        self.todo, self.diags = [], []
        for d in unit.types:
            self.declare(d, None)
        for c in [c for c in self.classes.values() if not c.tparams]:
            self.guard(lambda c=c: self.inst(Ty(c.name)), c.node)
        # Checking a body can add copies of generic classes and methods.
        while self.todo:
            self.todo.pop(0)()

    def report(self, code, detail, line):
        d = Diag(code, line, detail)
        if d not in self.diags:
            self.diags.append(d)

    def guard(self, f, node):
        """Runs `f`; what cannot be ported is reported, and kept on `node` for its marker."""
        try:
            return f()
        except Unported as e:
            node.unported = e.diag
            self.report(e.diag.code, e.diag.detail, e.diag.line)
            return None
