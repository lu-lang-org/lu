<div align="center">
  <img src="assets/logo.svg" alt="Lu programming language logo" width="128" height="128" />
  <h1>Lu</h1>
  <p><strong>A self-hosted, memory-safe systems and AI-agent programming language.</strong></p>
  <p>
    <a href="https://github.com/lu-lang-org/lu/tags"><img src="https://img.shields.io/github/v/tag/lu-lang-org/lu?label=version&style=flat-square&color=38BDF8" alt="Version" /></a>
    <a href="https://github.com/lu-lang-org/lu/actions/workflows/release.yml"><img src="https://github.com/lu-lang-org/lu/actions/workflows/release.yml/badge.svg?style=flat-square" alt="Release" /></a>
    <a href="https://github.com/lu-lang-org/lu/actions/workflows/docs.yml"><img src="https://github.com/lu-lang-org/lu/actions/workflows/docs.yml/badge.svg?style=flat-square" alt="Docs" /></a>
    <a href="https://lu-lang-org.github.io/lu"><img src="https://img.shields.io/badge/docs-lu--lang--org.github.io%2Flu-0EA5E9?style=flat-square" alt="Documentation" /></a>
    <br />
    <img src="https://img.shields.io/badge/self--hosted-Lu-09090B?style=flat-square&labelColor=18181B" alt="Self-hosted in Lu" />
    <img src="https://img.shields.io/badge/targets-C11%20%7C%20LLVM%20%7C%20Wasm%20%7C%20JS-2563EB?style=flat-square" alt="Targets: C11, LLVM, Wasm, JS" />
    <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-334155?style=flat-square" alt="Platforms: macOS, Linux, Windows" />
    <a href="https://github.com/lu-lang-org/lu/stargazers"><img src="https://img.shields.io/github/stars/lu-lang-org/lu?style=flat-square&color=E4E4E7&labelColor=18181B" alt="GitHub stars" /></a>
    <a href="https://github.com/lu-lang-org/lu/issues"><img src="https://img.shields.io/github/issues/lu-lang-org/lu?style=flat-square&color=F59E0B&labelColor=18181B" alt="Open issues" /></a>
    <a href="https://github.com/lu-lang-org/lu/commits/main"><img src="https://img.shields.io/github/last-commit/lu-lang-org/lu?style=flat-square&color=22C55E&labelColor=18181B" alt="Last commit" /></a>
  </p>
  <p>
    Ownership &amp; RAII &middot; Capability &amp; taint security &middot; Structured concurrency &middot;
    Durable runs &middot; C11, LLVM IR, WebAssembly &amp; JavaScript backends
  </p>
  <p>
    <a href="https://lu-lang-org.github.io/lu">Docs</a> &middot;
    <a href="docs/INSTALL.md">Install</a> &middot;
    <a href="SPEC.md">Specification</a> &middot;
    <a href="examples/">Examples</a> &middot;
    <a href="benchmarks/">Benchmarks</a>
  </p>
</div>

---

## Highlights

- **Self-hosted compiler (`stage1/`)** — written in Lu itself, bootstrapped from a fixed-point C seed (`bootstrap/lu.c`).
- **Four compilation targets** — native **C11**, direct **LLVM IR** (with DWARF line tables), **WebAssembly** (`wasm32-wasip1`), and **JavaScript** (shared types between server and browser UI).
- **Predictable memory, zero GC pauses** — move semantics, reference-counted strings and handles, deterministic RAII `drop`, `defer`, `Weak[T]`, and custom `std/mem` allocators (`Arena`, `Pool`, `ByteArena`).
- **Safety by construction** — compile-time capability checks (`uses net`, `uses fs.read`, `uses ffi`), `Untrusted[T]` taint tracking, scoped `unsafe { ... }` blocks, and `lu.pkg` capability-gated dependencies.
- **High-performance networking** — Thread-per-Core sharded `kqueue`/`epoll` HTTP/1.1 server, chunked streaming (`http.stream`), SSE, text &amp; binary WebSockets, native TLS 1.2/1.3 (`http.serve_tls`, `https://`, `wss://`), and native HTTP/2 (`h2` ALPN &amp; `h2c`).
- **Batteries included** — `std/` covers AI agents, durable execution, budgets, structured concurrency, crypto (SHA-256, HMAC, AES-256-GCM, Ed25519, JWT), regex, URL, CLI, CSV, collections, SQLite, gzip, metrics, and sync primitives; `packages/` includes `pg`, `redis`, `s3`, `toml`, `yaml`, `protobuf`, and `archive`.
- **Built-in tooling** — `lu run`, `lu build`, `lu test`, `lu fmt`, `lu doc`, `lu lint`, `lu bench`, `lu check --json`, `lu caps`, `lu pkg`, `lu lsp`, and a VS Code extension in `editors/vscode/`.

## HTTP/1.1 Benchmark

128 concurrent Keep-Alive connections, 5s duration, 0 errors (Apple Silicon, `/hello` endpoint):

| Stack | Req/s | p50 | p95 | p99 | Peak RSS | Binary |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Go 1.26 + Fiber v2 | 29,743 | 2.40 ms | 14.70 ms | 36.26 ms | 15.7 MB | 9.0 MB |
| Rust 1.94 + Axum 0.8 | 33,602 | 2.36 ms | 12.49 ms | 26.81 ms | 7.5 MB | 1.5 MB |
| **Lu (M37, C11 `-O3` + sharded `kqueue`)** | **36,597** *(peak 44,775)* | **2.10 ms** *(peak 1.66 ms)* | **11.66 ms** *(peak 9.82 ms)* | **24.93 ms** | **2.5 MB** | **~115 KB** |

## Install

**macOS & Linux:**

```sh
curl -fsSL https://raw.githubusercontent.com/lu-lang-org/lu/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/lu-lang-org/lu/main/install.ps1 | iex
```

**Homebrew (macOS & Linux):**

```sh
brew install lu-lang-org/tap/lu
```

**Build from source (requires only a C11 compiler, no Rust):**

```sh
./install.sh --from-source
# or directly:
cc -std=gnu11 -O2 -pthread bootstrap/lu.c -lm -o lu
```

See the full **[Installation Guide (`docs/INSTALL.md`)](docs/INSTALL.md)** for PATH setup, pinning versions, custom prefixes, VS Code / `lu lsp` setup, updating, uninstalling, and troubleshooting.

## Quick Start

```bash
lu --version
lu run examples/hola.lu
lu check path/to/app.lu
lu build --llvm path/to/app.lu -o app
lu build --wasm path/to/app.lu -o app.wasm
lu build --js path/to/app.lu -o app.js
lu test path/to/tests
lu fmt path/to/src
lu doc std/http
lu lint path/to/src
```

## Repository Layout

| Path | Description |
| --- | --- |
| [`SPEC.md`](SPEC.md) | Complete language specification and milestone log (M0–M52) |
| [`docs/INSTALL.md`](docs/INSTALL.md) | Complete installation guide (macOS, Linux, Windows, Homebrew, source, VS Code) |
| [`stage1/`](stage1/) | Self-hosted Lu compiler (lexer, parser, checker, mono, C/LLVM/JS/Wasm codegen, LSP, formatter, test runner) |
| [`runtime/`](runtime/) | C11 and JS runtimes (`lu_rt.h`, `lu_rt.js`) |
| [`bootstrap/`](bootstrap/) | Fixed-point C bootstrap seed (`lu.c`) |
| [`std/`](std/) | Standard library modules |
| [`packages/`](packages/) | First-party `lu.pkg` packages (`pg`, `redis`, `s3`, `toml`, `yaml`, `protobuf`, `archive`) |
| [`examples/`](examples/) | Runnable examples |
| [`benchmarks/`](benchmarks/) | Benchmark suite (`benchmarks/run.sh`) |
| [`editors/vscode/`](editors/vscode/) | Official VS Code extension |
| [`tests/`](tests/) | Golden, memory (ASan/TSan/gmalloc/leaks), durable, pages, and stage1 verification suites |
