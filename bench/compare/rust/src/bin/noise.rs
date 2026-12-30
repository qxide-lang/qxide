// Same algorithm as bench/compare/qx/noise.qx: four octaves of 3-D value noise.
use qxide_compare as _;
use std::hint::black_box;
use std::time::Instant;

fn corner(x: i64, y: i64, z: i64, seed: i64) -> f64 {
    let ushr = |h: i64, n: u32| ((h as u64) >> n) as i64;
    let mut h = x
        .wrapping_mul(73856093)
        .wrapping_add(y.wrapping_mul(19349663));
    h = (h ^ z.wrapping_mul(83492791)).wrapping_add(seed);
    h = (h ^ ushr(h, 30)).wrapping_mul(-4658895280553007687);
    h = (h ^ ushr(h, 27)).wrapping_mul(-7723592293110705685);
    h ^= ushr(h, 31);
    (h >> 11) as f64 * 0.00000000000000011102230246251565
}

fn lerp(t: f64, a: f64, b: f64) -> f64 {
    a + t * (b - a)
}

fn fade(t: f64) -> f64 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn noise(x: f64, y: f64, z: f64, seed: i64) -> f64 {
    let (xi, yi, zi) = (x as i64, y as i64, z as i64);
    let u = fade(x - xi as f64);
    let v = fade(y - yi as f64);
    let w = fade(z - zi as f64);
    let edge = |y: i64, z: i64| lerp(u, corner(xi, y, z, seed), corner(xi + 1, y, z, seed));
    let (a, b) = (edge(yi, zi), edge(yi + 1, zi));
    let (c, d) = (edge(yi, zi + 1), edge(yi + 1, zi + 1));
    lerp(w, lerp(v, a, b), lerp(v, c, d))
}

fn field(n: i64) -> f64 {
    let mut sum = 0.0;
    for x in 0..n {
        for y in 0..n {
            for z in 0..n {
                let (mut scale, mut amp) = (0.03125, 1.0);
                for octave in 0..4 {
                    sum +=
                        amp * noise(x as f64 * scale, y as f64 * scale, z as f64 * scale, octave);
                    scale *= 2.0;
                    amp *= 0.5;
                }
            }
        }
    }
    sum
}

fn main() {
    let n: i64 = std::env::args().nth(1).expect("N").parse().expect("int");
    let t0 = Instant::now();
    let sum = black_box(field(black_box(n)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={sum:?} ms={ms:.3}");
}
