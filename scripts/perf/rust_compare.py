"""Qxide versus Rust on the same algorithms (bench/compare): prints a Markdown table.

Build first (one heavy job at a time):
    cargo build --release --features jit
    cargo build --release --manifest-path bench/compare/rust/Cargo.toml
Then:
    python scripts/perf/rust_compare.py [--reps 5] [--ir-reps 3] [--only nbody,matmul] [--values] [--no-budget]
        [--affinity 0xFFFF] [--base OLD_QXIDE] [--rust-dir DIR]

With `CARGO_TARGET_DIR` set for the builds, set it here too: both programs are then looked up in
its `release` folder. `--rust-dir` still wins for the Rust side.

`--values` adds a column for the programs of bench/compare/qx-values run with
`--experimental value-semantics` on the jit engine (docs/design/memory-model.md); a benchmark
without such a copy shows `-`.

`--affinity` pins every program to the CPUs of a bit mask. On a CPU with fast and slow cores,
pass the fast ones, or Windows may run each program on a different kind. `--base` times a second
qxide build in the same rounds, for a before and after table.

`--variant` prints another table: `jit --no-budget` with the given flags, and perhaps another
build, next to Rust, with the peak memory of each. To compare a build with and without a flag:
    --variant "old=PATH/qxide" --variant "new=" --variant "boxed=--experimental boxed-structs"

Each program times its own kernel (Qxide: `std.time.monotonicMillis`, 1 ms resolution; Rust:
`Instant`) and prints `result=R ms=T`. Runs are interleaved (Rust, Qxide jit, Qxide ir per
round) so a change in machine load hits every column alike. "Rust %" is Rust time / Qxide time
x 100 on the medians: 100 means as fast as Rust.
"""

import argparse
import ctypes
import os
import platform
import statistics
import subprocess
import sys
import threading

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
EXE = '.exe' if os.name == 'nt' else ''
# As cargo does: `CARGO_TARGET_DIR` (relative to the current folder) replaces the `target` folder of
# every crate, so both builds end up in the same place.
TARGET = os.environ.get('CARGO_TARGET_DIR')
TARGET = os.path.abspath(TARGET) if TARGET else None
QXIDE = os.path.join(TARGET or os.path.join(ROOT, 'target'), 'release', 'qxide' + EXE)
RUST = os.path.join(TARGET or os.path.join(ROOT, 'bench', 'compare', 'rust', 'target'), 'release')

# (name, input) chosen so the Rust kernel takes tens of milliseconds.
CASES = [
    ('nbody', '1000000'),
    ('binarytrees', '14'),
    ('matmul', '400'),
    ('strings', '200000'),
    ('noise', '64'),
    ('entities', '5000'),
    ('palette', '400'),
    ('perlin', '64'),
    ('nbody_struct', '1000000'),
    ('particles', '1000'),
    ('particles_arrays', '1000'),
    ('structlist', '1000'),
    ('tick', '2000 2000'),
    ('nbt', '2000'),
]
# Programs written in the 2026 edition; `--base` leaves them out, `--variant` does not.
MODERN = {'perlin', 'nbody_struct', 'particles', 'particles_arrays', 'structlist', 'tick', 'nbt'}
# Programs of bench/classes.
CLASSES = {'tick', 'nbt'}
# The Rust program of a benchmark that shares it with another.
RUST_NAME = {'nbody_struct': 'nbody', 'particles_arrays': 'particles'}


def source(name, folder='qx'):
    where = ('classes',) if name in CLASSES else ('compare', folder)
    return os.path.join(ROOT, 'bench', *where, name + '.qx')


def pin(mask):
    # Children inherit it on Windows and Linux.
    if os.name == 'nt':
        k = ctypes.windll.kernel32
        k.GetCurrentProcess.restype = ctypes.c_void_p
        k.SetProcessAffinityMask.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
        if not k.SetProcessAffinityMask(k.GetCurrentProcess(), mask):
            sys.exit(f'cannot pin to CPU mask {mask:#x}')
    elif hasattr(os, 'sched_setaffinity'):
        os.sched_setaffinity(0, {i for i in range(mask.bit_length()) if mask >> i & 1})
    else:
        sys.exit('--affinity is not supported on this system')


def cpu_times():
    """(idle, total) CPU time of the whole machine, or None where it cannot be read."""
    if os.name == 'nt':
        t = [ctypes.c_ulonglong() for _ in range(3)]
        ctypes.windll.kernel32.GetSystemTimes(*map(ctypes.byref, t))
        idle, kernel, user = (x.value for x in t)
        return idle, kernel + user  # kernel time includes idle time
    try:
        with open('/proc/stat') as f:
            v = [int(x) for x in f.readline().split()[1:9]]
        return v[3] + v[4], sum(v)
    except OSError:
        return None


class Load(threading.Thread):
    """Samples the CPU load of the machine once a second while the benchmarks run."""

    def __init__(self):
        super().__init__(daemon=True)
        self.done = threading.Event()
        self.samples = []

    def run(self):
        last = cpu_times()
        while last and not self.done.wait(1.0):
            now = cpu_times()
            if now[1] > last[1]:
                self.samples.append(100 * (1 - (now[0] - last[0]) / (now[1] - last[1])))
            last = now

    def text(self):
        self.done.set()
        self.join()
        if not self.samples:
            return 'CPU load not measured'
        return (f'CPU load of the machine {statistics.mean(self.samples):.0f} % on average, '
                f'{max(self.samples):.0f} % at most (these programs included)')


class Memory(ctypes.Structure):
    _fields_ = [('cb', ctypes.c_ulong), ('faults', ctypes.c_ulong)] + [
        (n, ctypes.c_size_t) for n in ('peak', 'now', 'a', 'b', 'c', 'd', 'pagefile', 'e')]


def peak_mb(p):
    """The most memory the finished process `p` had at once, in MB; 0 where it cannot be read."""
    if os.name != 'nt':
        return 0.0
    m = Memory(cb=ctypes.sizeof(Memory))
    get = ctypes.windll.psapi.GetProcessMemoryInfo
    get.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_ulong]
    return m.peak / 2**20 if get(int(p._handle), ctypes.byref(m), m.cb) else 0.0


def run(cmd):
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    out, err = p.communicate()
    if p.returncode != 0:
        sys.exit(f'{cmd} failed ({p.returncode}): {err.strip()[:400]}')
    fields = dict(f.split('=', 1) for f in out.strip().splitlines()[-1].split())
    return fields['result'], float(fields['ms']), peak_mb(p)


def geomean(xs):
    return statistics.geometric_mean(xs) if xs else 0.0


def variants(args, cases):
    """Times `--no-budget` runs of several builds or flags next to Rust, and prints their table."""
    cols = [('rust', None, [])]
    for v in args.variant:
        name, _, rest = v.partition('=')
        words = rest.split()
        exe = words.pop(0) if words and not words[0].startswith('-') else QXIDE
        cols.append((name, exe, words))
    load = Load()
    load.start()
    print('| Benchmark | ' + ' | '.join(
        ['Rust ms'] + [f'{n} ms | {n} Rust % | {n} MB' for n, _, _ in cols[1:]]) + ' | Same result |')
    print('| --- ' * (3 * len(cols)) + '|')
    shares = {n: [] for n, _, _ in cols[1:]}
    for name, n in cases:
        edition = ['--edition', '2026'] if name in MODERN else []
        got = {c: [] for c, _, _ in cols}
        for r in range(args.reps):
            # Every other round goes backwards, so that a drift of the load favours nobody.
            for c, exe, flags in cols if r % 2 == 0 else reversed(cols):
                if exe is None:
                    cmd = [os.path.join(args.rust_dir, RUST_NAME.get(name, name) + EXE)]
                else:
                    cmd = [exe, 'run', source(name), *edition, '--engine', 'jit', '--no-budget',
                           *flags, '--']
                got[c].append(run(cmd + n.split()))
        first = got['rust'][0][0]
        match = all(same(first, x[0]) for xs in got.values() for x in xs)
        rust = statistics.median(x[1] for x in got['rust'])
        cells = [f'{rust:.1f}']
        for c, _, _ in cols[1:]:
            ms = statistics.median(x[1] for x in got[c])
            share = 100 * rust / ms if ms else 0.0
            shares[c].append(share)
            cells += [fmt([x[1] for x in got[c]]), f'{share:.0f}',
                      f'{statistics.median(x[2] for x in got[c]):.0f}']
        print(f'| `{name}` | ' + ' | '.join(cells) + f' | {"yes" if match else "NO"} |', flush=True)
    print()
    for c, xs in shares.items():
        print(f'- {c}: {geomean(xs):.1f} % of Rust (geometric mean)')
    print(f'- {load.text()}; {args.reps} rounds')


def same(a, b):
    if a == b:
        return True
    try:
        x, y = float(a), float(b)
    except ValueError:
        return False
    return abs(x - y) <= 1e-9 * max(abs(x), abs(y), 1.0)


def summary(ts):
    med = statistics.median(ts)
    return med, min(ts), max(ts)


def fmt(ts):
    if not ts:
        return '-'
    med, lo, hi = summary(ts)
    spread = (hi - lo) / med * 100 if med else 0.0
    return f'{med:.1f} ({lo:.1f}-{hi:.1f}, ±{spread / 2:.0f}%)'


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--reps', type=int, default=5)
    ap.add_argument('--ir-reps', type=int, default=3)
    ap.add_argument('--only', default='')
    ap.add_argument('--values', action='store_true')
    # Also time `--engine jit --no-budget` (no step budget, no step checks in native code).
    ap.add_argument('--no-budget', action='store_true')
    ap.add_argument('--affinity', type=lambda x: int(x, 0), help='CPU mask, such as 0xFFFF')
    ap.add_argument('--base', help='a second qxide executable to time next to this build')
    ap.add_argument('--rust-dir', default=RUST, help='folder of the Rust executables')
    ap.add_argument('--variant', action='append', metavar='NAME=[EXE] FLAGS',
                    help='only `jit --no-budget`, with these flags and this build, and its peak '
                         'memory; may be given several times')
    args = ap.parse_args()
    if args.affinity:
        pin(args.affinity)
    only = set(filter(None, args.only.split(',')))
    cases = [c for c in CASES if not only or c[0] in only]
    if args.variant:
        return variants(args, cases)
    load = Load()
    load.start()
    rows = []
    for name, n in cases:
        qx = source(name)
        n = n.split()
        rust_cmd = [os.path.join(args.rust_dir, RUST_NAME.get(name, name) + EXE), *n]
        edition = ['--edition', '2026'] if name in MODERN else []
        qx_cmd = lambda e: [QXIDE, 'run', qx, *edition, '--engine', e, '--trusted', '--', *n]
        qxv = source(name, 'qx-values')
        values_cmd = [QXIDE, 'run', qxv, '--experimental', 'value-semantics', '--engine', 'jit',
                      '--trusted', '--', *n]
        free_cmd = [QXIDE, 'run', qx, *edition, '--engine', 'jit', '--no-budget', '--', *n]
        base_cmd = lambda *flags: [args.base, 'run', qx, '--engine', 'jit', *flags, '--', *n]
        cols = [('rust', rust_cmd), ('jit', qx_cmd('jit'))]
        if args.values and os.path.exists(qxv):
            cols.append(('values', values_cmd))
        if args.no_budget:
            cols.append(('free', free_cmd))
        if args.base and not edition:
            cols.append(('base', base_cmd('--trusted')))
            if args.no_budget:
                cols.append(('base_free', base_cmd('--no-budget')))
        times = {c: [] for c in ('rust', 'jit', 'ir', 'values', 'free', 'base', 'base_free')}
        results = set()
        for r in range(args.reps):
            for col, cmd in cols + ([('ir', qx_cmd('ir'))] if r < args.ir_reps else []):
                res, ms, _ = run(cmd)
                results.add(res)
                times[col].append(ms)
        first = next(iter(results))
        match = all(same(first, x) for x in results)
        rust_med = statistics.median(times['rust'])
        jit_med = statistics.median(times['jit'])
        ir_med = statistics.median(times['ir']) if times['ir'] else None
        pct = rust_med / jit_med * 100 if jit_med else float('inf')
        values_med = statistics.median(times['values']) if times['values'] else None
        values_pct = rust_med / values_med * 100 if values_med else None
        free_med = statistics.median(times['free']) if times['free'] else None
        free_pct = rust_med / free_med * 100 if free_med else None
        rows.append((name, ' '.join(n), fmt(times['rust']), fmt(times['jit']), fmt(times['ir']), pct,
                     ir_med / jit_med if ir_med and jit_med else None, match,
                     fmt(times['values']), values_pct, fmt(times['free']), free_pct,
                     fmt(times['base']), fmt(times['base_free'])))
        print(f'{name}: done', file=sys.stderr)
    rustc = subprocess.run(['rustc', '--version'], capture_output=True, text=True).stdout.strip()
    commit = subprocess.run(['git', '-C', ROOT, 'rev-parse', '--short', 'HEAD'],
                            capture_output=True, text=True).stdout.strip()
    print(f'- qxide `{commit}` (`cargo build --release --features jit`), `--engine jit|ir --trusted`; '
          f'{rustc}, `cargo build --release` (opt-level 3)')
    print(f'- {platform.system()} {platform.release()} {platform.machine()}; '
          f'{args.reps} interleaved rounds (ir: {args.ir_reps}); times are the kernel only, ms: '
          f'median (min-max, ± half the range as % of the median)')
    print(f'- {load.text()}; '
          + (f'pinned to CPU mask {args.affinity:#x}' if args.affinity else 'not pinned'))
    print()
    extra = ' Qxide jit, values ms | Rust % (values) |' if args.values else ''
    extra += ' Qxide jit, no budget ms | Rust % (no budget) |' if args.no_budget else ''
    if args.base:
        extra += ' Base jit ms |' + (' Base jit, no budget ms |' if args.no_budget else '')
    print('| Benchmark | Input | Rust ms | Qxide jit ms | Qxide ir ms | Rust % (jit) | jit / Rust | ir / jit |'
          + extra + ' Same result |')
    print('| --- ' * (9 + extra.count('|')) + '|')
    for (name, n, rust, jit, ir, pct, ratio, match, values, values_pct, free, free_pct, base,
         base_free) in rows:
        r = f'{ratio:.2f}' if ratio else '-'
        slow = f'{100 / pct:.1f}x' if pct else '-'
        vp = f'{values_pct:.2f} %' if values_pct else '-'
        v = f' {values} | {vp} |' if args.values else ''
        v += f' {free} | {free_pct:.2f} % |' if args.no_budget else ''
        if args.base:
            v += f' {base} |' + (f' {base_free} |' if args.no_budget else '')
        print(f'| `{name}` | {n} | {rust} | {jit} | {ir} | {pct:.2f} % | {slow} | {r} |{v} {"yes" if match else "NO"} |')


if __name__ == '__main__':
    main()
