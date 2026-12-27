# Writes `tests/data/standard_gates.txt`: the matrix of every standard gate as Qiskit defines it,
# so the matrices in `src/gates.rs` are tested against an independent source.
# Usage: python ci/gate_fixtures.py > tests/data/standard_gates.txt   (needs `qiskit`)
#
# One line per gate: name, qubit count, angles, then the entries of the matrix row by row as
# `re,im`. The first qubit is the least significant bit of a row or column index, which is
# Qiskit's order and that of qxide's state vector.
import sys

import qiskit
import qiskit.circuit.library as lib
from qiskit.circuit.library import get_standard_gate_name_mapping
from qiskit.quantum_info import Operator

ANGLES = [0.7, -1.3, 2.1, 0.4]
NOT_GATES = {"delay", "reset", "measure", "global_phase"}

gates = {
    name: (g.num_qubits, len(g.params), type(g))
    for name, g in get_standard_gate_name_mapping().items()
    if name not in NOT_GATES
}
# Standard gate classes that share the name `mcx` in Qiskit.
gates["c3x"] = (4, 0, lib.C3XGate)
gates["c4x"] = (5, 0, lib.C4XGate)

print(f"# qiskit {qiskit.__version__}")
for name, (qubits, angles, cls) in sorted(gates.items()):
    params = ANGLES[:angles]
    matrix = Operator(cls(*params)).data
    entries = " ".join(f"{z.real!r},{z.imag!r}".replace("np.float64(", "").replace(")", "") for z in matrix.flatten())
    print(name, qubits, ",".join(map(repr, params)) or "-", entries)
print(f"{len(gates)} gates", file=sys.stderr)
