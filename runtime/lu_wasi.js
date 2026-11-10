// Runs a WebAssembly module made by `lu build --wasm` with Node's WASI, when
// wasmtime is not installed: `node lu_wasi.js <program.wasm> [args...]`.
// The program sees the environment, the current directory, `/tmp` and
// `TMPDIR`; its exit code is ours (134 after a trap, like an abort). It runs
// in a worker with a 64 MiB stack, as native programs have, for deep recursion.
"use strict";
const fs = require("node:fs");
const { Worker, isMainThread, workerData } = require("node:worker_threads");

function fail(message, code) {
  process.stderr.write(`error: ${message}\n`);
  process.exit(code);
}

if (isMainThread) {
  const [file, ...args] = process.argv.slice(2);
  if (!file) {
    fail("usage: node lu_wasi.js <program.wasm> [args...]", 1);
  }
  let bytes;
  try {
    bytes = fs.readFileSync(file);
  } catch (err) {
    fail(`cannot read ${file}: ${err.message}`, 1);
  }
  const worker = new Worker(__filename, {
    workerData: { file, args, bytes },
    resourceLimits: { stackSizeMb: 64 },
    stdin: false,
  });
  worker.on("message", (code) => process.exit(code));
  worker.on("error", (err) => fail(err && err.message ? err.message : String(err), 134));
  worker.on("exit", (code) => process.exit(code));
} else {
  const { WASI } = require("node:wasi");
  const { file, args, bytes } = workerData;
  const preopens = { ".": "." };
  if (fs.existsSync("/tmp")) {
    preopens["/tmp"] = "/tmp";
  }
  const tmp = process.env.TMPDIR;
  if (tmp && fs.existsSync(tmp) && fs.statSync(tmp).isDirectory()) {
    preopens[tmp] = tmp;
  }
  const wasi = new WASI({
    version: "preview1",
    args: [file, ...args],
    env: process.env,
    preopens,
    returnOnExit: true,
  });
  const { parentPort } = require("node:worker_threads");
  let instance;
  try {
    instance = new WebAssembly.Instance(new WebAssembly.Module(bytes), wasi.getImportObject());
  } catch (err) {
    process.stderr.write(`error: cannot load ${file}: ${err.message}\n`);
    process.exit(1);
  }
  try {
    parentPort.postMessage(wasi.start(instance));
  } catch (err) {
    process.stderr.write(`error: ${err && err.message ? err.message : err}\n`);
    process.exit(134);
  }
}
