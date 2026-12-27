use super::*;
use crate::rng::SplitMix64;
use std::f64::consts::FRAC_PI_4;

pub(crate) fn random2(r: &mut SplitMix64) -> M2 {
    let mut f = || (r.next_u64() >> 11) as f64 / (1u64 << 53) as f64 * 7.0 - 3.5;
    let u = mul(
        &rotation([0.0, 0.0, 1.0], f()),
        &rotation([0.0, 1.0, 0.0], f()),
    );
    mul(&u, &rotation([0.0, 0.0, 1.0], f()))
}

const CX: M4 = [[E, O, O, O], [O, O, O, E], [O, O, E, O], [O, E, O, O]];
const SWAP: M4 = [[E, O, O, O], [O, O, E, O], [O, E, O, O], [O, O, O, E]];

fn product(parts: &[Part]) -> M4 {
    parts.iter().fold(kron(&ID, &ID), |m, p| {
        let g = match p {
            Part::One(0, u) => kron(u, &ID),
            Part::One(_, u) => kron(&ID, u),
            Part::Cx => CX,
        };
        mul(&g, &m)
    })
}

fn same<const N: usize>(a: &[[C; N]; N], b: &[[C; N]; N]) -> bool {
    let m = mul(&dagger(a), b);
    let phase = m[0][0];
    (0..N).all(|i| {
        (0..N).all(|j| {
            let want = if i == j { phase } else { O };
            (m[i][j].re - want.re).hypot(m[i][j].im - want.im) < 1e-8
        })
    })
}

fn check(u: &M4, cost: usize) {
    let k = kak(u, EPS);
    assert_eq!(k.cost(), cost, "{:?}", k.angles);
    let [x, y, z] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let core = mul(
        &pair_rotation(x, x, k.angles[0]),
        &pair_rotation(y, y, k.angles[1]),
    );
    let core = mul(&core, &pair_rotation(z, z, k.angles[2]));
    let whole = mul(
        &kron(&k.after[0], &k.after[1]),
        &mul(&core, &kron(&k.before[0], &k.before[1])),
    );
    assert!(same(&whole, u), "kak {:?}", k.angles);
    let parts = synthesize(&k);
    assert_eq!(parts.iter().filter(|p| matches!(p, Part::Cx)).count(), cost);
    assert!(same(&product(&parts), u), "synthesis {cost} {:?}", k.angles);
}

#[test]
fn a_gate_takes_as_many_cx_as_it_needs() {
    let mut r = SplitMix64(9);
    for round in 0..2000 {
        // Products of a few CX, with random or no gates in between.
        for n in 0..5usize {
            let mut u = kron(&random2(&mut r), &random2(&mut r));
            for _ in 0..n {
                u = mul(&CX, &u);
                u = mul(&kron(&random2(&mut r), &random2(&mut r)), &u);
            }
            if round < 500 {
                check(&u, n.min(3));
            }
        }
        let mut angle = || (r.next_u64() % 9) as f64 * FRAC_PI_4 - 3.0;
        let [x, y, z] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        let u = mul(&pair_rotation(x, y, angle()), &pair_rotation(z, x, angle()));
        let k = kak(&u, EPS);
        check(&u, k.cost());
    }
    check(&CX, 1);
    check(&SWAP, 3);
    check(&mul(&SWAP, &CX), 2);
    check(&mul(&CX, &CX), 0);
    check(&kron(&hadamard(), &ID), 0);
}

#[test]
fn an_axis_moves_through_a_gate() {
    let mut r = SplitMix64(4);
    for _ in 0..200 {
        let u = random2(&mut r);
        let n = axis_before(&random2(&mut r), [0.0, 0.0, 1.0]);
        let m = axis_before(&u, n);
        let a = mul(&rotation(n, 0.7), &u);
        let b = mul(&u, &rotation(m, 0.7));
        assert!(same(&a, &b));
        assert_eq!(parallel(m, m.map(|x| -x)), Some(-1.0));
    }
}

// Small and equal angles make eigenvalues that are close together.
#[test]
fn close_eigenvalues_are_told_apart() {
    let mut r = SplitMix64(12);
    for _ in 0..20_000 {
        let mut u = kron(&ID, &ID);
        for _ in 0..1 + r.next_u64() % 4 {
            let mut axis = || {
                let mut n = [0.0; 3];
                n[(r.next_u64() % 3) as usize] = 1.0;
                n
            };
            let (m, n) = (axis(), axis());
            let angle = (r.next_u64() % 65) as f64 * std::f64::consts::PI / 32.0;
            u = mul(&pair_rotation(m, n, angle), &u);
            if r.next_u64().is_multiple_of(2) {
                u = mul(&kron(&random2(&mut r), &ID), &u);
            }
        }
        let k = kak(&u, EPS);
        check(&u, k.cost());
    }
}
