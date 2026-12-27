// Runs programs on the wasm build of this crate for `qxide-differential --wasm FILE`.
// stdin: engine byte (0 ast, 1 ir), u32 LE length, source. stdout: u32 LE length, outcome text.
import {readFileSync} from 'node:fs';

const module = new WebAssembly.Module(readFileSync(process.argv[2]));

function run(engine, src) {
  try {
    // A fresh instance each time: nothing of an earlier program is left.
    const {exports: x} = new WebAssembly.Instance(module, {});
    const at = x.diff_alloc(src.length);
    new Uint8Array(x.memory.buffer, at, src.length).set(src);
    const out = x.diff_run(engine, at, src.length);
    const len = new DataView(x.memory.buffer).getUint32(out, true);
    return Buffer.from(new Uint8Array(x.memory.buffer, out + 4, len));
  } catch (e) {
    return Buffer.from(`panic\n${e}`);
  }
}

let held = Buffer.alloc(0);
process.stdin.on('data', (chunk) => {
  held = Buffer.concat([held, chunk]);
  while (held.length >= 5 && held.length >= 5 + held.readUInt32LE(1)) {
    const end = 5 + held.readUInt32LE(1);
    const out = run(held[0], held.subarray(5, end));
    held = held.subarray(end);
    const head = Buffer.alloc(4);
    head.writeUInt32LE(out.length);
    process.stdout.write(Buffer.concat([head, out]));
  }
});
