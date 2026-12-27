# Lets `qxide qasm FILE.qasm` read circuits that Qiskit wrote and compares what it writes back:
# random circuits of Qiskit's standard gates, with extra controls, inverses and nested gate
# definitions, must have the same matrix up to a global phase.
#
#   python ci/check_qasm_read.py <qxide binary> [number of circuits]
import pathlib
import random
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

import qiskit.qasm2
import qiskit.qasm3
from qiskit import QuantumCircuit
from qiskit.circuit.library import get_standard_gate_name_mapping
from qiskit.quantum_info import Operator

qxide = sys.argv[1]
count = int(sys.argv[2]) if len(sys.argv) > 2 else 1000
rng = random.Random(20261227)
GATES = [
    type(g)
    for name, g in get_standard_gate_name_mapping().items()
    if name not in {"delay", "reset", "measure", "global_phase"}
]
WIDTH = {type(g): (g.num_qubits, len(g.params)) for g in get_standard_gate_name_mapping().values()}


def gates(circuit, length):
    for _ in range(length):
        cls = rng.choice([g for g in GATES if WIDTH[g][0] <= circuit.num_qubits])
        qubits, angles = WIDTH[cls]
        gate = cls(*(rng.uniform(-7, 7) for _ in range(angles)))
        if rng.random() < 0.2:
            gate = gate.inverse()
        circuit.append(gate, rng.sample(range(circuit.num_qubits), qubits))


def circuit():
    c = QuantumCircuit(rng.randint(1, 5))
    gates(c, rng.randint(1, 12))
    if c.num_qubits > 1 and rng.random() < 0.5:
        inner = QuantumCircuit(rng.randint(1, c.num_qubits - 1), name="inner")
        gates(inner, rng.randint(1, 5))
        block = inner.to_gate()
        if rng.random() < 0.5:
            block = block.control(1)
        c.append(block, rng.sample(range(c.num_qubits), block.num_qubits))
    gates(c, rng.randint(0, 5))
    return c


def check(job):
    number, path, dumps = job
    run = subprocess.run([qxide, "qasm", str(path)], capture_output=True, text=True, encoding="utf-8")
    if run.returncode != 0:
        return f"{run.stderr.strip()}\n{path.read_text(encoding='utf-8')}"
    return run.stdout


failed = 0
with tempfile.TemporaryDirectory() as tmp:
    circuits, jobs = [], []
    for k in range(count):
        c = circuit()
        # Every third circuit goes through OpenQASM 2.
        dumps = qiskit.qasm2.dumps if k % 3 == 2 else qiskit.qasm3.dumps
        path = pathlib.Path(tmp) / f"{k}.qasm"
        path.write_text(dumps(c), encoding="utf-8")
        circuits.append(c)
        jobs.append((k, path, dumps))
    with ThreadPoolExecutor(4) as pool:
        written = list(pool.map(check, jobs))
    for (k, path, _), c, text in zip(jobs, circuits, written):
        try:
            same = Operator(qiskit.qasm3.loads(text)).equiv(Operator(c))
            problem = None if same else f"another matrix\n{path.read_text(encoding='utf-8')}\n---\n{text}"
        except Exception as e:  # report every circuit, then fail
            problem = f"{type(e).__name__}: {e}\n{text}"
        if problem:
            failed += 1
            if failed <= 5:
                print(f"FAIL circuit {k}: {problem}")

print(f"qiskit {qiskit.__version__}: {count - failed} of {count} circuits match")
sys.exit(1 if failed else 0)
