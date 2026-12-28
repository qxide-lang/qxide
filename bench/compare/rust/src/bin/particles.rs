// Same algorithm as bench/compare/qx/particles.qx: particles moved and bounced in a box.
use qxide_compare as _;
use std::hint::black_box;
use std::time::Instant;

#[derive(Clone, Copy)]
struct Vec3 {
    x: f64,
    y: f64,
    z: f64,
}

#[derive(Clone, Copy)]
struct Particle {
    pos: Vec3,
    vel: Vec3,
}

fn step(ps: &mut [Particle], dt: f64) {
    for p in ps {
        p.vel.y -= 9.8 * dt;
        p.pos.x += p.vel.x * dt;
        p.pos.y += p.vel.y * dt;
        p.pos.z += p.vel.z * dt;
        if p.pos.y < 0.0 {
            p.pos.y = -p.pos.y;
            p.vel.y = -p.vel.y;
        }
    }
}

fn simulate(steps: i32) -> f64 {
    let vec = |x, y, z| Vec3 { x, y, z };
    let mut ps: Vec<Particle> = (0..20000)
        .map(|i| Particle {
            pos: vec(
                f64::from(i) * 0.5,
                10.0 + f64::from(i % 7),
                f64::from(i) * 0.25,
            ),
            vel: vec(1.0, f64::from(i % 5) * 0.5, -1.0),
        })
        .collect();
    for _ in 0..steps {
        step(&mut ps, 0.001);
    }
    ps.iter()
        .fold(0.0, |s, p| s + (p.pos.x + p.pos.y + p.pos.z))
}

fn main() {
    let steps: i32 = std::env::args()
        .nth(1)
        .expect("STEPS")
        .parse()
        .expect("int");
    let t0 = Instant::now();
    let sum = black_box(simulate(black_box(steps)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={sum:?} ms={ms:.3}");
}
