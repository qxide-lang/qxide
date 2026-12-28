// Same algorithm as bench/compare/qx/entities.qx: entities behind one trait, ticked in a list.
use qxide_compare as _;
use std::hint::black_box;
use std::time::Instant;

trait Mob {
    fn tick(&mut self, t: i64);
    fn score(&self) -> f64;
}

struct Walker {
    x: f64,
    z: f64,
    speed: f64,
    turns: i64,
}

impl Mob for Walker {
    fn tick(&mut self, _: i64) {
        self.x += self.speed;
        if self.x > 16.0 {
            self.x -= 16.0;
            self.z += 1.0;
            self.turns += 1;
        }
    }
    fn score(&self) -> f64 {
        self.x + self.z + self.turns as f64
    }
}

struct Faller {
    y: f64,
    vy: f64,
    bounces: i64,
}

impl Mob for Faller {
    fn tick(&mut self, _: i64) {
        self.vy = (self.vy - 0.08) * 0.98;
        self.y += self.vy;
        if self.y < 0.0 {
            self.y = -self.y;
            self.vy = -self.vy * 0.5;
            self.bounces += 1;
        }
    }
    fn score(&self) -> f64 {
        self.y + self.bounces as f64
    }
}

struct Timer {
    age: i64,
    period: i64,
    fired: i64,
}

impl Mob for Timer {
    fn tick(&mut self, t: i64) {
        self.age += 1;
        if (self.age + t) % self.period == 0 {
            self.fired += 1;
        }
    }
    fn score(&self) -> f64 {
        self.age as f64 + self.fired as f64 * 3.0
    }
}

fn spawn(count: i64) -> Vec<Box<dyn Mob>> {
    let mut mobs: Vec<Box<dyn Mob>> = Vec::new();
    for i in 0..count {
        mobs.push(match i % 3 {
            0 => Box::new(Walker {
                x: (i % 16) as f64,
                z: 0.0,
                speed: 0.05 + (i % 7) as f64 * 0.01,
                turns: 0,
            }),
            1 => Box::new(Faller {
                y: 64.0 + (i % 50) as f64,
                vy: 0.0,
                bounces: 0,
            }),
            _ => Box::new(Timer {
                age: i,
                period: 20 + i % 11,
                fired: 0,
            }),
        });
    }
    mobs
}

fn simulate(ticks: i64) -> f64 {
    let mut mobs = spawn(2000);
    for t in 0..ticks {
        for m in &mut mobs {
            m.tick(t);
        }
    }
    mobs.iter().map(|m| m.score()).fold(0.0, |a, b| a + b)
}

fn main() {
    let ticks: i64 = std::env::args()
        .nth(1)
        .expect("TICKS")
        .parse()
        .expect("int");
    let t0 = Instant::now();
    let sum = black_box(simulate(black_box(ticks)));
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("result={sum:?} ms={ms:.3}");
}
