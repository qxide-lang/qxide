// Same algorithm as bench/compare/qx/structlist.qx: structs in a `Vec` and a `HashMap`.
use qxide_compare as _;
use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

#[derive(Clone, Copy)]
struct Pos {
    x: i32,
    y: i32,
    z: i32,
}

#[derive(Clone, Copy)]
struct Cell {
    pos: Pos,
    heat: f64,
    age: i32,
}

fn run(rounds: i32) -> i64 {
    let mut sum = 0i64;
    for r in 0..rounds {
        let mut cells: Vec<Cell> = Vec::new();
        for i in 0..2000 {
            cells.push(Cell {
                pos: Pos {
                    x: i % 16,
                    y: i / 256,
                    z: i / 16 % 16,
                },
                heat: f64::from(i) * 0.5,
                age: r,
            });
        }
        for c in &mut cells {
            c.heat = c.heat * 0.5 + f64::from(c.pos.y);
            c.age += 1;
        }
        let mut found: HashMap<i32, Pos> = HashMap::new();
        for (i, c) in cells.iter().enumerate() {
            if c.heat > 100.0 {
                found.insert(i as i32 % 512, c.pos);
            }
            sum += i64::from(c.age + c.pos.x);
        }
        let none = Pos { x: 0, y: 0, z: 0 };
        for i in 0..512 {
            let p = found.get(&i).copied().unwrap_or(none);
            sum += i64::from(p.x * 31 + p.y * 7 + p.z);
        }
    }
    sum
}

fn main() {
    let rounds: i32 = std::env::args()
        .nth(1)
        .expect("ROUNDS")
        .parse()
        .expect("int");
    let t0 = Instant::now();
    let sum = black_box(run(black_box(rounds)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={sum} ms={ms:.3}");
}
