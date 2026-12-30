// Same algorithm as bench/compare/qx/palette.qx: palette-compressed chunk sections.
use qxide_compare as _;
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

fn section(seed: i64) -> i64 {
    let mut index: HashMap<i64, i64> = HashMap::new();
    let mut palette = vec![0i64; 16];
    let mut words = vec![0i64; 256];
    let mut used = 0;
    let mut s = seed;
    for i in 0..4096i64 {
        s = (s * 1103515245 + 12345) % 2147483648;
        let block = (s >> 16) % 12 * 37 + 5;
        let k = *index.entry(block).or_insert_with(|| {
            palette[used] = block;
            used += 1;
            used as i64 - 1
        });
        words[(i >> 4) as usize] |= k << ((i & 15) * 4);
    }
    let mut sum = 0;
    for i in 0..4096i64 {
        let k = (words[(i >> 4) as usize] as u64 >> ((i & 15) * 4)) & 15;
        sum += palette[k as usize] * (i % 7 + 1);
    }
    sum
}

fn fill(sections: i64) -> i64 {
    (0..sections).map(|i| section(i + 1)).sum()
}

fn main() {
    let sections: i64 = std::env::args()
        .nth(1)
        .expect("SECTIONS")
        .parse()
        .expect("int");
    let t0 = Instant::now();
    let sum = black_box(fill(black_box(sections)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={sum} ms={ms:.3}");
}
