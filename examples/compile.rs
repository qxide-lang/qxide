// Compiles OpenQASM circuits for devices and prints what came out, for `bench/transpile`.
//
// Each line of the standard input holds a circuit file, a device file, and optionally a file for
// the result, separated by tabs. A device file has the number of qubits on its first line and a
// connected pair on every other line. For each input line, one line comes out: the number of `cx`,
// the depth counting only `cx`, and the seconds that compiling took (without reading the file).
//
// `cargo run --release --example compile < jobs.txt`

use qxide::{Circuit, Device};
use std::collections::HashMap;
use std::error::Error;
use std::fs::read_to_string;
use std::io::BufRead;
use std::time::Instant;

fn device(path: &str) -> Result<Device, Box<dyn Error>> {
    let text = read_to_string(path)?;
    let mut lines = text.lines();
    let qubits = lines.next().ok_or("an empty device file")?.trim().parse()?;
    let mut pairs = Vec::new();
    for line in lines {
        let (a, b) = line.trim().split_once(' ').ok_or("not a pair")?;
        pairs.push((a.parse()?, b.parse()?));
    }
    Ok(Device::new(qubits, pairs))
}

// The number of `cx` in a circuit and the depth of these gates, from its OpenQASM.
fn count(qasm: &str, qubits: usize) -> (usize, usize) {
    let mut depth = vec![0; qubits];
    let mut cx = 0;
    for line in qasm.lines() {
        let Some(at) = line.find("cx q[") else {
            continue;
        };
        let numbers = line[at..].split(['[', ']']).skip(1).step_by(2);
        let q: Vec<usize> = numbers.filter_map(|n| n.parse().ok()).collect();
        let layer = depth[q[0]].max(depth[q[1]]) + 1;
        (depth[q[0]], depth[q[1]]) = (layer, layer);
        cx += 1;
    }
    (cx, depth.into_iter().max().unwrap_or(0))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut devices = HashMap::new();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let parts: Vec<&str> = line.split('\t').collect();
        let (Some(file), Some(name)) = (parts.first(), parts.get(1)) else {
            return Err("a line needs a circuit and a device".into());
        };
        if !devices.contains_key(*name) {
            devices.insert((*name).to_string(), device(name)?);
        }
        let device = &devices[*name];
        let circuit = Circuit::from_qasm(&read_to_string(file)?)?;
        let clock = Instant::now();
        let compiled = circuit.compile(device)?;
        let seconds = clock.elapsed().as_secs_f64();
        let qasm = compiled.circuit.to_qasm();
        let (cx, depth) = count(&qasm, device.num_qubits());
        println!("{cx} {depth} {seconds}");
        if let Some(out) = parts.get(2) {
            let places = |v: &[usize]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
            let (start, end) = (places(&compiled.start), places(&compiled.end));
            let head = format!("// start {}\n// end {}\n", start.join(" "), end.join(" "));
            std::fs::write(out, head + &qasm)?;
        }
    }
    Ok(())
}
