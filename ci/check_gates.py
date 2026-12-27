# Checks what `qxide qasm` prints for every standard gate, alone and under `adjoint` and
# `control`: Qiskit imports the text and its matrix must equal the one in
# tests/data/standard_gates.txt (written by gate_fixtures.py), including the global phase.
#
#   python ci/check_gates.py <qxide binary>
import pathlib
import subprocess
import sys
import tempfile

import numpy as np
import qiskit.qasm3
from qiskit.quantum_info import Operator

qxide = sys.argv[1]
fixtures = pathlib.Path(__file__).parent.parent / "tests/data/standard_gates.txt"

# (what is written before the call, number of controls, whether the gate is inverted)
FORMS = [
    ("", 0, False),
    ("adjoint ", 0, True),
    ("control(c) ", 1, False),
    ("adjoint control(c) ", 2, True),
]

gates = [("gphase", 0, "0.7", np.array([[np.exp(0.7j)]]))]
for line in fixtures.read_text().splitlines():
    if line.startswith("#"):
        continue
    name, qubits, angles, *entries = line.split()
    values = [complex(*map(float, e.split(","))) for e in entries]
    dim = 2 ** int(qubits)
    gates.append((name, int(qubits), "" if angles == "-" else angles, np.array(values).reshape(dim, dim)))

failed = checked = 0
with tempfile.TemporaryDirectory() as tmp:
    for name, qubits, angles, matrix in gates:
        args = ", ".join([f"r[{i}]" for i in range(qubits)] + [a for a in angles.split(",") if a])
        for before, controls, inverted in FORMS:
            # One qubit more than the gate needs, so `gphase` has a circuit to be in.
            width = max(qubits, 1)
            source = pathlib.Path(tmp) / "gate.qx"
            source.write_text(
                f"void main() {{ QReg r = qreg({width}); QReg c = qreg({max(controls, 1)});"
                f" {before}{name}({args}); discard(r); discard(c); }}"
            )
            run = subprocess.run([qxide, "qasm", str(source)], capture_output=True, text=True)
            what = f"{before}{name}({args})"
            checked += 1
            if run.returncode != 0:
                failed += 1
                print(f"FAIL {what}: {run.stderr.strip()}")
                continue
            base = matrix.conj().T if inverted else matrix
            if qubits == 0:
                base = base[0, 0] * np.eye(2)
            want = np.eye(2 ** (width + max(controls, 1)), dtype=complex)
            # The controls are the high bits of an index, so the gate is the last block.
            for block in range(2 ** max(controls, 1)):
                if controls == 0 or block == 2**controls - 1:
                    at = slice(block * 2**width, (block + 1) * 2**width)
                    want[at, at] = base
            try:
                got = Operator(qiskit.qasm3.loads(run.stdout)).data
            except Exception as e:  # report every gate, then fail
                failed += 1
                print(f"FAIL {what}: {type(e).__name__}: {e}")
                continue
            if not np.allclose(got, want, atol=1e-9):
                failed += 1
                print(f"FAIL {what}: another matrix\n{run.stdout}")

print(f"{checked - failed} of {checked} circuits match")
sys.exit(1 if failed else 0)
