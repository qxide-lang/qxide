// Same algorithm as bench/classes/nbt.qx: trees of NBT-like tags built, copied and hashed.
use qxide_compare as _;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

enum Tag {
    Int(i32),
    Double(f64),
    Str(Rc<str>),
    List(Vec<Tag>),
    Compound(Compound),
}

#[derive(Default)]
struct Compound {
    names: Vec<Rc<str>>,
    tags: HashMap<Rc<str>, Tag>,
}

impl Compound {
    fn put(&mut self, name: Rc<str>, t: Tag) {
        self.names.push(name.clone());
        self.tags.insert(name, t);
    }
}

impl Tag {
    fn copy(&self) -> Tag {
        match self {
            Tag::Int(v) => Tag::Int(*v),
            Tag::Double(v) => Tag::Double(*v),
            Tag::Str(s) => Tag::Str(s.clone()),
            Tag::List(items) => {
                let mut out = Vec::new();
                for t in items {
                    out.push(t.copy());
                }
                Tag::List(out)
            }
            Tag::Compound(c) => {
                let mut out = Compound::default();
                for k in &c.names {
                    out.put(k.clone(), c.tags[k].copy());
                }
                Tag::Compound(out)
            }
        }
    }

    fn hash(&self) -> i32 {
        match self {
            Tag::Int(v) => v.wrapping_mul(31).wrapping_add(3),
            Tag::Double(v) => ((v * 64.0) as i32).wrapping_mul(17).wrapping_add(6),
            Tag::Str(s) => (s.len() as i32) * 131 + 8,
            Tag::List(items) => items
                .iter()
                .fold(9, |h: i32, t| h.wrapping_mul(31).wrapping_add(t.hash())),
            Tag::Compound(c) => c.names.iter().fold(10, |h: i32, k| {
                h.wrapping_mul(31)
                    .wrapping_add(k.len() as i32 ^ c.tags[k].hash())
            }),
        }
    }

    fn count(&self) -> i32 {
        match self {
            Tag::List(items) => 1 + items.iter().map(Tag::count).sum::<i32>(),
            Tag::Compound(c) => 1 + c.names.iter().map(|k| c.tags[k].count()).sum::<i32>(),
            _ => 1,
        }
    }
}

fn item(k: i32) -> Tag {
    let mut t = Compound::default();
    let id = format!("minecraft:stone_{}", k % 50);
    t.put("id".into(), Tag::Str(id.into()));
    t.put("Count".into(), Tag::Int(k % 64 + 1));
    t.put("Slot".into(), Tag::Int(k % 27));
    Tag::Compound(t)
}

fn chest(k: i32) -> Tag {
    let mut t = Compound::default();
    let pos = (0..3).map(|a| Tag::Double(0.5 * f64::from(k + a)));
    t.put("Pos".into(), Tag::List(pos.collect()));
    let items = (0..27).map(|i| item(k * 27 + i));
    t.put("Items".into(), Tag::List(items.collect()));
    Tag::Compound(t)
}

fn run(rounds: i32) -> i32 {
    let mut world: Vec<Tag> = (0..200).map(chest).collect();
    let mut h: i32 = 0;
    for r in 0..rounds {
        let made = chest(r);
        let twin = made.copy();
        h = h
            .wrapping_mul(31)
            .wrapping_add(twin.hash())
            .wrapping_add(made.count());
        world[(r % 200) as usize] = twin;
    }
    for t in &world {
        h = h.wrapping_mul(31).wrapping_add(t.hash());
    }
    h
}

fn main() {
    let n: i32 = std::env::args().nth(1).unwrap().parse().unwrap();
    let t = Instant::now();
    let h = run(n);
    println!("result={h} ms={}", t.elapsed().as_millis());
}
