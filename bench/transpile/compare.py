"""Compares `Circuit::compile` with Qiskit at optimization level 3 on the Benchpress circuits.

    cargo build --release --example compile
    python bench/transpile/compare.py --benchpress DIR --exe target/release/examples/compile --work DIR

DIR is a checkout of https://github.com/Qiskit/benchpress. The suites are its transpile tests:
`device` runs on the couplings of `FakeTorino`, the others on four abstract topologies. As there,
the time does not include reading the circuit. Qiskit's results are kept in the work directory, so
a second run only measures Qxide again. The versions are printed with the results.

Hamiltonians reach Qiskit as one evolution gate, which it may take apart in its own way, and Qxide
as the plain gates of the usual product formula. With `--flat` both get the plain gates; use
another work directory for it.
"""

import argparse
import json
import math
import os
import platform
import subprocess
import sys
import time
from pathlib import Path

import qiskit
import rustworkx as rx
from qiskit import QuantumCircuit, qasm2, qasm3, transpile
from qiskit.circuit.library import PauliEvolutionGate, efficient_su2, quantum_volume
from qiskit.quantum_info import SparsePauliOp
from qiskit.transpiler import CouplingMap, generate_preset_pass_manager

BASIS = ["id", "sx", "x", "rz", "cz"]
TOPOLOGIES = ["all-to-all", "square", "heavy-hex", "linear"]
PLAIN = ["cx", "rz", "h", "x", "sx", "sxdg", "s", "sdg", "u"]


def edges(topology, qubits):
    """The size and pairs of a topology, as in Benchpress's FlexibleBackend."""
    if topology == "torino":
        from qiskit_ibm_runtime.fake_provider import FakeTorino

        pairs = FakeTorino().coupling_map.get_edges()
        return 133, sorted({(min(p), max(p)) for p in pairs})
    if topology == "all-to-all":
        return qubits, [(a, b) for b in range(qubits) for a in range(b)]
    if topology == "square":
        side = math.ceil(math.sqrt(qubits))
        graph = rx.generators.grid_graph(rows=side, cols=side)
    elif topology == "linear":
        graph = rx.generators.grid_graph(1, qubits)
    else:
        distance = 1
        while (5 * distance**2 - 2 * distance - 1) / 2 < qubits:
            distance += 2
        graph = rx.generators.heavy_hex_graph(distance)
    return len(graph), sorted(graph.edge_list())


def bv(n):
    qc = QuantumCircuit(n, n - 1)
    qc.x(n - 1)
    qc.h(range(n))
    qc.cx(range(n - 1), n - 1)
    qc.h(range(n - 1))
    qc.measure(range(n - 1), range(n - 1))
    return qc


def trivial_bv(n):
    qc = QuantumCircuit(n)
    for k in range(n - 1):
        qc.cx(k, n - 1)
    qc.x(n - 1)
    qc.z(n - 2)
    for k in range(n - 2, -1, -1):
        qc.cx(k, n - 1)
    return qc


def suites(root):
    """Lists (suite, name, how to load it, topologies)."""
    qasm = root / "benchpress" / "qasm"

    def file(path):
        return lambda: QuantumCircuit.from_qasm_file(str(path))

    out = []
    for size in ["small", "medium", "large"]:
        for path in sorted((qasm / f"qasmbench-{size}").rglob("*.qasm")):
            if "transpiled" not in path.name:
                out.append((size, path.stem, file(path), TOPOLOGIES))
    records = json.loads((root / "benchpress/hamiltonian/hamlib/100_representative.json").read_text())
    for k, record in enumerate(records):

        def evolution(record=record):
            terms = record["ham_hamlib_hamiltonian_terms"]
            op = SparsePauliOp(terms, record["ham_hamlib_hamiltonian_coefficients"])
            qc = QuantumCircuit(op.num_qubits)
            qc.append(PauliEvolutionGate(op, time=1), range(op.num_qubits))
            return qc

        name = f"{k}{record['ham_instance'].replace('/', '_')}"
        fits = [] if record["ham_qubits"] > 133 else ["torino"]
        out.append(("hamiltonian", name, evolution, TOPOLOGIES + fits))
    for path in sorted((qasm / "feynman").glob("*.qasm")):
        out.append(("device", path.stem, file(path), ["torino"]))
    summit = [
        ("qft_100", file(qasm / "qft/qft_N100.qasm")),
        ("qv_100", lambda: quantum_volume(100, 100, seed=12345).decompose()),
        ("circSU2_89", lambda: efficient_su2(89, reps=3, entanglement="circular")),
        ("circSU2_100", lambda: efficient_su2(100, reps=3, entanglement="circular")),
        ("bv_100", lambda: bv(100)),
        ("square_heisenberg_100", file(qasm / "square-heisenberg/square_heisenberg_N100.qasm")),
        ("qaoa_100", file(qasm / "qaoa/qaoa_barabasi_albert_N100_3reps.qasm")),
        ("trivial_bv_100", lambda: trivial_bv(100)),
        ("clifford_100", file(qasm / "clifford/clifford_100_12345.qasm")),
    ]
    out += [("device", name, load, ["torino"]) for name, load in summit]
    return out


def bound(qc):
    """The circuit with a number for every parameter, which OpenQASM files need."""
    values = {p: 0.1 + 0.37 * k % 3 for k, p in enumerate(qc.parameters)}
    return qc.assign_parameters(values)


def written(qc, path):
    """Writes the circuit without rewriting it, except that library gates are taken apart."""
    try:
        text = qasm2.dumps(qc)
        if "PauliEvolution" in text or "pauli" in text.lower():
            raise qasm2.QASM2ExportError("library gates")
    except qasm2.QASM2ExportError:
        flat = transpile(qc, basis_gates=PLAIN, optimization_level=0)
        text = qasm3.dumps(flat)
    path.write_text(text)


def mean(values):
    return math.exp(sum(math.log(v) for v in values) / len(values))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--benchpress", type=Path, required=True)
    parser.add_argument("--exe", required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--suite", nargs="*", help="only these suites")
    parser.add_argument("--match", default="", help="only names that contain this")
    parser.add_argument("--every", type=int, default=1, help="only every n-th test")
    parser.add_argument("--flat", action="store_true", help="give Qiskit the file that Qxide reads")
    parser.add_argument("--worst", type=int, default=15, help="how many of the worst tests to print")
    parser.add_argument("--seconds", type=float, default=math.inf, help="stop starting Qiskit runs after this time")
    args = parser.parse_args()
    args.work.mkdir(parents=True, exist_ok=True)
    store = args.work / "qiskit.json"
    known = json.loads(store.read_text()) if store.exists() else {}
    clock = time.perf_counter()

    jobs = []
    k = 0
    for suite, name, load, topologies in suites(args.benchpress):
        if args.suite and suite not in args.suite or args.match not in name:
            continue
        circuit = None
        for topology in topologies:
            k += 1
            if k % args.every:
                continue
            key = f"{suite}/{name}/{topology}"
            source = args.work / f"{suite}-{name}.qasm"
            if key not in known or not source.exists():
                if time.perf_counter() - clock > args.seconds:
                    continue
                if circuit is None:
                    circuit = bound(load())
                    written(circuit, source)
                    if args.flat:
                        text = source.read_text()
                        circuit = (qasm3 if "OPENQASM 3" in text else qasm2).loads(text)
                size, pairs = edges(topology, circuit.num_qubits)
                if circuit.num_qubits > size:
                    continue
                device = args.work / f"{topology}-{size}.txt"
                device.write_text(f"{size}\n" + "".join(f"{a} {b}\n" for a, b in pairs))
                coupling = None
                if topology != "all-to-all":
                    coupling = CouplingMap(pairs)
                    coupling.make_symmetric()
                manager = generate_preset_pass_manager(
                    3, coupling_map=coupling, basis_gates=BASIS, seed_transpiler=1
                )
                start = time.perf_counter()
                result = manager.run(circuit)
                seconds = time.perf_counter() - start
                known[key] = {
                    "cz": result.count_ops().get("cz", 0),
                    "depth": result.depth(lambda x: x.operation.name == "cz"),
                    "seconds": seconds,
                    "device": device.name,
                    "qubits": circuit.num_qubits,
                }
                store.write_text(json.dumps(known))
            jobs.append((key, source, args.work / known[key]["device"]))

    lines = "".join(f"{source}\t{device}\n" for _, source, device in jobs)
    # The output goes to a file, so that a long run can be watched.
    output = args.work / "qxide.txt"
    with output.open("w") as file:
        run = subprocess.run([args.exe], input=lines, stdout=file, stderr=subprocess.PIPE, text=True)
    results = output.read_text().splitlines()
    if run.returncode:
        sys.exit(f"{jobs[len(results)][0]}: {run.stderr}")
    rows = []
    for (key, _, _), line in zip(jobs, results):
        cx, depth, seconds = line.split()
        rows.append((key, known[key], int(cx), int(depth), float(seconds)))
    (args.work / "rows.json").write_text(json.dumps(rows))

    print(f"qiskit {qiskit.__version__}, python {platform.python_version()}, {os.cpu_count()} threads")
    # One is added to every count, as some circuits need no gate at all.
    ratio = {key: (cx + 1) / (q["cz"] + 1) for key, q, cx, _, _ in rows}
    print(f"{'':24}{'tests':>6}{'2q gates':>10}{'2q depth':>10}{'time':>8}{'fewer':>7}{'more':>6}")
    groups = {"all": rows}
    for row in rows:
        suite, _, topology = row[0].split("/")
        groups.setdefault(suite, []).append(row)
        groups.setdefault(topology, []).append(row)
    for name, group in groups.items():
        gates = mean([ratio[r[0]] for r in group])
        depth = mean([(r[3] + 1) / (r[1]["depth"] + 1) for r in group])
        speed = mean([r[4] / r[1]["seconds"] for r in group])
        less = sum(r[2] < r[1]["cz"] for r in group)
        more = sum(r[2] > r[1]["cz"] for r in group)
        print(f"{name:24}{len(group):6}{gates:10.3f}{depth:10.3f}{speed:8.3f}{less:7}{more:6}")
    print("\nworst")
    for key, q, cx, _, seconds in sorted(rows, key=lambda r: -ratio[r[0]])[: args.worst]:
        print(f"{ratio[key]:7.2f} {cx:8} {q['cz']:8} {seconds:9.3f}s {q['seconds']:9.3f}s  {key}")


if __name__ == "__main__":
    main()
