// Running a circuit: the choice of a backend, its limits and errors, and the shots.

use crate::circuit::check_bit;
#[cfg(feature = "gpu")]
use crate::gpu;
use crate::{rng, stabilizer, statevector, Bit, BitReg, Circuit};

/// Selects the simulator backend used to execute a circuit in `Circuit::simulate_with`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Backend {
    /// Selects the backend via `Circuit::select_backend`. Uses the stabilizer simulator for Clifford-only circuits, and the state-vector simulator otherwise.
    Auto,
    /// Dense state vector of 2^n complex amplitudes. Supports all gates, but memory usage grows exponentially with the number of qubits.
    StateVector,
    /// Aaronson–Gottesman tableau: supports only Clifford operations (`h`/`s`/`sdg`/`x`/`z`/`cx`/`measure`/`reset`/branching), running in polynomial time to scale to thousands of qubits.
    Stabilizer,
    /// CubeCL (wgpu) f32-amplitude GPU state-vector prototype (gpu feature only). The unitary prefix before the first measurement, reset, or branch runs on the GPU, and the CPU finishes the rest. See docs/gpu.md for details.
    #[cfg(feature = "gpu")]
    Gpu,
}

/// Reason a simulation cannot be executed. Returned instead of silently producing a different result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SimError {
    /// Attempted to run a non-Clifford gate (`t`, `tdg`, `rx`, `ry`, `rz`, `ccx`) on the stabilizer backend. Gates in unexecuted branches and rotations at Clifford angles are also rejected.
    NotClifford {
        /// The OpenQASM name of the first offending gate (e.g., `t`, `rx`).
        gate: &'static str,
    },
    /// The memory required for the state vector (2^n × 16 bytes) exceeded the circuit limit, so nothing was allocated.
    OutOfMemory {
        /// Number of qubits in the circuit.
        qubits: usize,
        /// Number of bytes required for the state vector (2^n × 16, saturating at `u128::MAX`).
        required_bytes: u128,
        /// Currently active memory limit in bytes.
        limit_bytes: u128,
    },
}

/// Default state-vector memory limit of 1 GiB, accommodating up to 26 qubits.
pub const DEFAULT_MEMORY_LIMIT: u64 = 1 << 30;

/// Memory required for an `n_qubits`-qubit state vector (2^n 16-byte complex numbers, 2 `f64` values each), saturating at `u128::MAX` instead of overflowing.
pub fn state_vector_bytes(n_qubits: usize) -> u128 {
    if n_qubits <= 123 {
        16u128 << n_qubits
    } else {
        u128::MAX
    }
}

// Binary-prefixed size with one decimal, e.g. 16.0 TiB.
fn fmt_bytes(b: u128) -> String {
    const UNITS: [&str; 9] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u + 1 < UNITS.len() {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

impl std::fmt::Display for SimError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SimError::NotClifford { gate } => write!(
                f,
                "The stabilizer simulator only supports Clifford gates, and `{gate}` is not one. Consider using the state-vector backend"
            ),
            SimError::OutOfMemory {
                qubits,
                required_bytes,
                limit_bytes,
            } => {
                let (required, limit) = (fmt_bytes(*required_bytes), fmt_bytes(*limit_bytes));
                write!(
                    f,
                    "{qubits}-qubit state-vector simulation requires {required}, exceeding the limit ({limit}). Consider calling `set_memory_limit` or using a Clifford-only circuit with the stabilizer backend"
                )
            }
        }
    }
}

impl std::error::Error for SimError {}

impl Circuit {
    fn check_memory(&self) -> Result<(), SimError> {
        let required = state_vector_bytes(self.n_qubits);
        if required > u128::from(self.memory_limit) {
            return Err(SimError::OutOfMemory {
                qubits: self.n_qubits,
                required_bytes: required,
                limit_bytes: self.memory_limit.into(),
            });
        }
        Ok(())
    }

    /// Returns `true` if the circuit, including branch bodies, uses only Clifford operations (`h`, `s`, `sdg`, `x`, `z`, `cx`, `measure`, `reset`).
    pub fn is_clifford(&self) -> bool {
        stabilizer::first_non_clifford(&self.ops).is_none()
    }

    /// Returns the backend that `Backend::Auto` would choose: `Stabilizer` for Clifford-only circuits, or `StateVector` otherwise.
    pub fn select_backend(&self) -> Backend {
        if self.is_clifford() {
            Backend::Stabilizer
        } else {
            Backend::StateVector
        }
    }

    /// Sets the maximum memory allocation for this circuit's state-vector backend. Returns `SimError::OutOfMemory` if the limit is exceeded.
    pub fn set_memory_limit(&mut self, bytes: u64) {
        self.memory_limit = bytes;
    }

    /// Executes the circuit once using the specified `backend`. The same `seed` yields identical results on the same backend, though results may differ across backends due to different RNG consumption.
    pub fn simulate_with(&self, backend: Backend, seed: u64) -> Result<Shot, SimError> {
        let backend = match backend {
            Backend::Auto => self.select_backend(),
            b => b,
        };
        let bits = match backend {
            // Auto was resolved to a concrete backend just above.
            Backend::Auto => unreachable!(),
            Backend::StateVector => {
                self.check_memory()?;
                statevector::run(&self.ops, self.n_qubits, self.n_bits, seed)
            }
            // The GPU result is read back into a CPU state vector, so the same limit applies.
            #[cfg(feature = "gpu")]
            Backend::Gpu => {
                self.check_memory()?;
                gpu::run(&self.ops, self.n_qubits, self.n_bits, seed)
            }
            Backend::Stabilizer => {
                if let Some(gate) = stabilizer::first_non_clifford(&self.ops) {
                    return Err(SimError::NotClifford { gate });
                }
                stabilizer::run(&self.ops, self.n_qubits, self.n_bits, seed)
            }
        };
        Ok(Shot {
            circuit: self.id,
            bits,
        })
    }

    /// Executes the circuit once (a single "shot") on the state-vector simulator.
    /// The same seed produces the same result. Uses a vector of size 2^n for n qubits, so this is intended for small circuits.
    pub fn simulate(&self, seed: u64) -> Shot {
        self.simulate_with(Backend::StateVector, seed)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Runs `shots` independent shots and yields them in order.
    /// Shot `k` calls [`Circuit::simulate_with`] with `backend` and the [`shot_seed`] for `(seed, k)`, so shots are independent and the same `seed` reproduces the same shots.
    /// Use this instead of calling [`Circuit::simulate`] with consecutive seeds when sampling many shots.
    /// Yielded errors are those returned by [`Circuit::simulate_with`].
    pub fn simulate_shots(
        &self,
        backend: Backend,
        seed: u64,
        shots: u64,
    ) -> impl Iterator<Item = Result<Shot, SimError>> + '_ {
        (0..shots).map(move |k| self.simulate_with(backend, shot_seed(seed, k)))
    }
}

/// Returns the seed passed to the simulator for shot number `shot` of a run with seed `seed`.
/// Mixes both values so runs with nearby seeds (for example `--seed 0` and `--seed 1`) share no shots.
/// Used by [`Circuit::simulate_shots`] and `qxide run --seed`.
pub fn shot_seed(seed: u64, shot: u64) -> u64 {
    // Two finalizer rounds (run, then shot) return a mixed value, never `base + k * gamma`: the
    // simulators step their own state by gamma, so gamma-spaced seeds would share draws across shots.
    let run = rng::SplitMix64(seed).next_u64();
    rng::SplitMix64(run ^ shot.wrapping_mul(0xD1B5_4A32_D192_ED03)).next_u64()
}

/// Measurement results from a single execution.
#[derive(Debug, Clone)]
pub struct Shot {
    circuit: usize,
    bits: Vec<bool>,
}

impl Shot {
    pub fn get(&self, b: Bit) -> bool {
        check_bit(self.circuit, b);
        self.bits[b.index]
    }

    /// Reads the result as an unsigned integer, treating the first bit of the register as the least significant bit (LSB).
    pub fn value(&self, reg: &BitReg) -> u64 {
        assert!(
            reg.len() <= 64,
            "cannot convert more than 64 bits to an integer"
        );
        reg.iter()
            .enumerate()
            .fold(0, |v, (i, &b)| v | (u64::from(self.get(b)) << i))
    }
}
