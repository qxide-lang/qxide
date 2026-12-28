// Same algorithm as bench/classes/tick.qx: a level of entities that point at each other. A target
// that was replaced stays alive, so entities are shared.
use qxide_compare as _;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

struct Pos {
    x: f64,
    y: f64,
    z: f64,
}

struct Entity {
    target: RefCell<Option<Rc<Entity>>>,
    pos: RefCell<Box<Pos>>,
    vy: Cell<f64>,
    age: Cell<i32>,
}

struct Level {
    entities: Vec<Rc<Entity>>,
    wind: f64,
    spawned: i32,
}

impl Entity {
    fn tick(&self, wind: f64) {
        let mut pull = 0.0;
        if let Some(t) = &*self.target.borrow() {
            pull = (t.pos.borrow().x - self.pos.borrow().x) * 0.01;
        }
        self.vy.set((self.vy.get() - 0.08) * 0.98);
        let mut pos = self.pos.borrow_mut();
        let mut y = pos.y + self.vy.get();
        if y < 0.0 {
            y = -y;
            self.vy.set(0.0 - self.vy.get() * 0.5);
        }
        *pos = Box::new(Pos {
            x: pos.x + pull,
            y,
            z: pos.z + wind,
        });
        self.age.set(self.age.get() + 1);
    }
}

impl Level {
    fn fresh(&mut self) -> Rc<Entity> {
        let k = self.spawned;
        self.spawned += 1;
        Rc::new(Entity {
            target: RefCell::new(None),
            pos: RefCell::new(Box::new(Pos {
                x: f64::from(k % 256),
                y: 64.0,
                z: f64::from(k % 251),
            })),
            vy: Cell::new(0.0),
            age: Cell::new(0),
        })
    }

    fn tick(&mut self, now: i32) {
        let n = self.entities.len() as i32;
        for i in 0..n {
            if (i + now) % 40 == 0 {
                self.entities[i as usize] = self.fresh();
            }
            let e = &self.entities[i as usize];
            if (i + now) % 16 == 0 {
                let t = self.entities[((i * 7 + now) % n) as usize].clone();
                *e.target.borrow_mut() = Some(t);
            }
            e.tick(self.wind);
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<i32>().unwrap());
    let (ticks, count) = (args.next().unwrap(), args.next().unwrap());
    let mut level = Level {
        entities: Vec::new(),
        wind: 0.01,
        spawned: 0,
    };
    for _ in 0..count {
        let e = level.fresh();
        level.entities.push(e);
    }
    let start = Instant::now();
    let (mut worst, mut before) = (0, 0);
    for t in 0..ticks {
        level.tick(t);
        let now = start.elapsed().as_millis();
        worst = worst.max(now - before);
        before = now;
    }
    let sum: f64 = level.entities.iter().fold(0.0, |s, e| {
        let p = e.pos.borrow();
        s + (p.x + p.y + p.z + f64::from(e.age.get()))
    });
    println!("result={sum} ms={before} worst={worst}");
}
