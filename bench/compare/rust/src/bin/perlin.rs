// Same algorithm as bench/compare/qx/perlin.qx: `java.util.Random` and improved Perlin noise in
// `f32` with `i32` hashes.
use qxide_compare as _;
use std::hint::black_box;
use std::time::Instant;

const MASK: i64 = (1 << 48) - 1;

struct JavaRandom(i64);

impl JavaRandom {
    fn new(seed: i64) -> Self {
        JavaRandom((seed ^ 0x5DEECE66D) & MASK)
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.0 = self.0.wrapping_mul(0x5DEECE66D).wrapping_add(0xB) & MASK;
        (self.0 >> (48 - bits)) as i32
    }

    fn next_int(&mut self, bound: i32) -> i32 {
        let mut r = self.next(31);
        let m = bound - 1;
        if bound & m == 0 {
            return ((i64::from(bound) * i64::from(r)) >> 31) as i32;
        }
        let mut u = r;
        r = u % bound;
        while u.wrapping_sub(r).wrapping_add(m) < 0 {
            u = self.next(31);
            r = u % bound;
        }
        r
    }

    fn next_float(&mut self) -> f32 {
        self.next(24) as f32 / (1 << 24) as f32
    }
}

struct Perlin {
    p: Vec<i32>,
    offset: [f32; 3],
}

fn floor(v: f32) -> i32 {
    let i = v as i32;
    if v < i as f32 {
        i - 1
    } else {
        i
    }
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn lerp(t: f32, a: f32, b: f32) -> f32 {
    a + t * (b - a)
}

fn grad(hash: i32, x: f32, y: f32, z: f32) -> f32 {
    let h = hash & 15;
    let u = if h < 8 { x } else { y };
    let v = if h < 4 {
        y
    } else if h == 12 || h == 14 {
        x
    } else {
        z
    };
    (if h & 1 != 0 { -u } else { u }) + (if h & 2 != 0 { -v } else { v })
}

impl Perlin {
    fn new(r: &mut JavaRandom) -> Self {
        let offset = [0; 3].map(|_| r.next_float() * 256.0);
        let mut p: Vec<i32> = (0..512).collect();
        for i in 0..256 {
            let j = r.next_int(256 - i as i32) as usize + i;
            p.swap(i, j);
            p[i + 256] = p[i];
        }
        Perlin { p, offset }
    }

    fn noise(&self, x: f32, y: f32, z: f32) -> f32 {
        let (x, y, z) = (
            x + self.offset[0],
            y + self.offset[1],
            z + self.offset[2],
        );
        let (xf, yf, zf) = (floor(x), floor(y), floor(z));
        let (x, y, z) = (x - xf as f32, y - yf as f32, z - zf as f32);
        let (xi, yi, zi) = (xf & 255, yf & 255, zf & 255);
        let (u, v, w) = (fade(x), fade(y), fade(z));
        let p = |i: i32| self.p[i as usize];
        let a = p(xi) + yi;
        let (aa, ab) = (p(a) + zi, p(a + 1) + zi);
        let b = p(xi + 1) + yi;
        let (ba, bb) = (p(b) + zi, p(b + 1) + zi);
        let (x1, y1, z1) = (x - 1.0, y - 1.0, z - 1.0);
        lerp(
            w,
            lerp(
                v,
                lerp(u, grad(p(aa), x, y, z), grad(p(ba), x1, y, z)),
                lerp(u, grad(p(ab), x, y1, z), grad(p(bb), x1, y1, z)),
            ),
            lerp(
                v,
                lerp(u, grad(p(aa + 1), x, y, z1), grad(p(ba + 1), x1, y, z1)),
                lerp(u, grad(p(ab + 1), x, y1, z1), grad(p(bb + 1), x1, y1, z1)),
            ),
        )
    }
}

fn field(n: i32) -> i32 {
    let mut r = JavaRandom::new(42);
    let octaves: Vec<Perlin> = (0..4).map(|_| Perlin::new(&mut r)).collect();
    let mut density = vec![0i16; (n * n * n) as usize];
    for x in 0..n {
        for z in 0..n {
            for y in 0..n {
                let (mut scale, mut amp, mut sum) = (0.03125f32, 1.0f32, 0.0f32);
                for o in &octaves {
                    sum += amp * o.noise(x as f32 * scale, y as f32 * scale, z as f32 * scale);
                    scale *= 2.0;
                    amp *= 0.5;
                }
                // Java narrows a `float` to `short` through `int`.
                density[((x * n + z) * n + y) as usize] = (sum * 16384.0) as i32 as i16;
            }
        }
    }
    density
        .iter()
        .fold(1i32, |h, &d| h.wrapping_mul(31).wrapping_add(i32::from(d)))
}

fn main() {
    let n: i32 = std::env::args().nth(1).expect("N").parse().expect("int");
    let t0 = Instant::now();
    let hash = black_box(field(black_box(n)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={hash} ms={ms:.3}");
}
