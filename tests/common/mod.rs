//! Shared by the test suites: `lu`, the Lu compiler, built from the
//! bootstrap seed (`bootstrap/lu.c`) with the system C compiler.

#![allow(dead_code)]

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Compiles `source` (C) into the executable `out`, with the flags the
/// compiler itself uses for the programs it builds.
pub fn cc(source: &Path, out: &Path) {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command.args(["-std=gnu11", "-O2", "-w", "-pthread"]);
    let version = Command::new(&cc).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    if version.contains("clang") {
        command.arg("-fbracket-depth=4096");
    }
    let built = command.arg("-o").arg(out).arg(source).output().unwrap();
    assert!(built.status.success(), "`{cc}` could not compile {}:\n{}", source.display(), String::from_utf8_lossy(&built.stderr));
}

/// `lu`, built once from the seed and cached in the target directory under
/// the hash of the seed, so a changed seed builds again.
pub fn lu() -> &'static Path {
    static LU: OnceLock<PathBuf> = OnceLock::new();
    LU.get_or_init(|| {
        // A compiler to test in place of the one built from the seed, e.g. one
        // that stage1 built while the seed is behind (`LU_BIN=/path/to/lu`).
        if let Some(path) = std::env::var_os("LU_BIN") {
            return PathBuf::from(path);
        }
        let seed = repo().join("bootstrap").join("lu.c");
        let text = std::fs::read(&seed).unwrap_or_else(|e| panic!("cannot read {}: {e}", seed.display()));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lu-{:016x}", hasher.finish()));
        let exe = dir.join("lu");
        if !exe.exists() {
            std::fs::create_dir_all(&dir).unwrap();
            // Built under a private name and renamed, so that suites running at
            // the same time never see half a binary.
            let part = dir.join(format!("lu.{}", std::process::id()));
            cc(&seed, &part);
            std::fs::rename(&part, &exe).unwrap();
        }
        exe
    })
}

/// The `.lu` files of a directory under `tests`, sorted.
pub fn cases(dir: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "lu"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no test cases in {}", dir.display());
    files
}

/// The value of a `// key: value` line among the leading comment lines.
pub fn header(src: &str, key: &str) -> Option<String> {
    src.lines()
        .take_while(|l| l.starts_with("//"))
        .find_map(|l| l.strip_prefix(&format!("// {key}: ")).map(|s| s.trim().to_string()))
}

pub fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// A local port nothing listens on. Suites of several checkouts run at once, so
/// each process starts at its own place, below the ports the system hands out.
pub fn free_port() -> u16 {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let n = std::process::id().wrapping_mul(97).wrapping_add(NEXT.fetch_add(1, Ordering::SeqCst));
        let port = 20000 + (n % 10000) as u16;
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

/// A program of the golden suite: a single file, or a module (a directory in
/// `modules` with a `main.lu`, whose header comments apply, and an
/// `expected.out`).
pub struct Program {
    /// What is given to `lu run`.
    pub path: PathBuf,
    /// The file with the header comments.
    pub header_file: PathBuf,
    /// The expected standard output.
    pub out_file: PathBuf,
    /// `run/hello.lu`, `modules/app`, `js/page.lu`: unique, and stable for lists.
    pub id: String,
}

impl Program {
    pub fn source(&self) -> String {
        std::fs::read_to_string(&self.header_file).unwrap()
    }

    pub fn expected(&self) -> String {
        std::fs::read_to_string(&self.out_file).unwrap_or_else(|_| panic!("missing {}", self.out_file.display()))
    }

    pub fn args(&self) -> Vec<String> {
        header(&self.source(), "args").map(|a| a.split_whitespace().map(str::to_string).collect()).unwrap_or_default()
    }

    /// The environment variables the header asks for: `// env: NAME=value OTHER=value`.
    /// `$PORT` in a value is a port nothing listens on, for programs that serve.
    pub fn env(&self) -> Vec<(String, String)> {
        header(&self.source(), "env")
            .map(|e| if e.contains("$PORT") { e.replace("$PORT", &free_port().to_string()) } else { e })
            .map(|e| e.split_whitespace().filter_map(|pair| pair.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect())
            .unwrap_or_default()
    }
}

/// Every program that runs natively: `run`, then `modules`, then
/// the drop-order programs of `drops` (their `drop` methods
/// print, so they cannot run in the browser). With `js`, `js` (the ones
/// that only run in JavaScript) are added and the drop-order programs left out.
pub fn programs(js: bool) -> Vec<Program> {
    let mut runs: Vec<Program> = cases("run")
        .into_iter()
        .map(|p| Program { id: format!("run/{}", name(&p)), header_file: p.clone(), out_file: p.with_extension("out"), path: p })
        .collect();
    // Examples that run on their own: the expected output is in `tests/examples`.
    for example in ["email_assistant", "durable_invoices", "budget_research", "weak_tree", "cancel_search", "log_agents", "paginate"] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("examples").join(format!("{example}.lu"));
        let out_file = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(format!("{example}.out"));
        runs.push(Program { id: format!("examples/{example}.lu"), header_file: path.clone(), out_file, path });
    }
    if js {
        runs.extend(cases("js").into_iter().map(|p| Program {
            id: format!("js/{}", name(&p)),
            header_file: p.clone(),
            out_file: p.with_extension("out"),
            path: p,
        }));
    }
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("modules");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&modules).unwrap().map(|e| e.unwrap().path()).collect();
    dirs.sort();
    for dir in dirs {
        runs.push(Program { id: format!("modules/{}", name(&dir)), header_file: dir.join("main.lu"), out_file: dir.join("expected.out"), path: dir });
    }
    if !js {
        let drops = Path::new(env!("CARGO_MANIFEST_DIR")).join("drops");
        let mut files: Vec<PathBuf> = std::fs::read_dir(&drops)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", drops.display()))
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "lu"))
            .collect();
        files.sort();
        assert!(!files.is_empty(), "no programs in {}", drops.display());
        runs.extend(files.into_iter().map(|p| Program { id: format!("drops/{}", name(&p)), header_file: p.clone(), out_file: p.with_extension("out"), path: p }));
    }
    runs
}

/// What is wrong with a run, judged by the header comments of its source:
/// standard output (`expected`), the exit code and standard error. Empty when
/// the run is as expected.
pub fn problems(src: &str, expected: &str, output: &Output) -> Vec<String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut problems = Vec::new();
    if stdout != expected {
        problems.push(format!("stdout differs\n--- expected\n{expected}--- actual\n{stdout}"));
    }
    let expected_exit = header(src, "exit").map(|e| {
        let (code, text) = e.split_once(' ').unwrap_or((&e, ""));
        (code.parse::<i32>().expect("exit code"), text.to_string())
    });
    match (header(src, "panic"), expected_exit) {
        (_, Some((code, message))) => {
            if output.status.code() != Some(code) {
                problems.push(format!("expected exit code {code}, got {:?}", output.status.code()));
            }
            if !stderr.contains(&message) {
                problems.push(format!("stderr does not contain `{message}`:\n{stderr}"));
            }
        }
        (Some(message), None) => {
            if output.status.code() != Some(101) {
                problems.push(format!("expected panic exit code 101, got {:?}", output.status.code()));
            }
            if !stderr.contains(&message) {
                problems.push(format!("stderr does not contain `{message}`:\n{stderr}"));
            }
        }
        (None, None) => {
            if !output.status.success() {
                problems.push(format!("exited with {:?}\n{stderr}", output.status.code()));
            }
        }
    }
    problems
}

/// Why `lu run --llvm` cannot work here (no clang), or `None` when it can.
/// `LU_LLVM_CC` names the clang, as for the compiler.
pub fn llvm_unavailable() -> Option<String> {
    static WHY: OnceLock<Option<String>> = OnceLock::new();
    WHY.get_or_init(|| {
        let hello = cases("run").into_iter().find(|p| name(p) == "hello.lu").unwrap();
        let probe = std::env::temp_dir().join(format!("lu-llvm-probe-{}", std::process::id()));
        let out = Command::new(lu()).arg("build").arg("--llvm").arg(&hello).arg("-o").arg(&probe).output().unwrap();
        let _ = std::fs::remove_file(&probe);
        let _ = std::fs::remove_dir_all(probe.with_extension("dSYM"));
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if stderr.contains("no clang found for `--llvm`") {
            return Some("no clang is installed".to_string());
        }
        // `LU_LLVM_CC` names something that is not a working clang: not a test failure.
        if stderr.contains("`LU_LLVM_CC` is `") {
            return Some(stderr.lines().next().unwrap_or("").trim_start_matches("error: ").to_string());
        }
        assert!(out.status.success(), "lu build --llvm failed:\n{stderr}");
        None
    })
    .clone()
}

/// How many programs the LLVM harness must run at least (the ones with no
/// `// llvm: no` header). A slice that makes more programs run raises it, so
/// that a harness that silently runs nothing, or marks too much, is a failure.
pub const LLVM_PROGRAMS_FLOOR: usize = 217;

/// Whether a program of the golden suite also runs through the LLVM backend:
/// it has no `// llvm: no, <reason>` header. The examples are left out (they are
/// documentation, not test files, so they carry no such headers). The only
/// value the header accepts is `no`, with a reason; anything else fails.
pub fn runs_in_llvm(program: &Program) -> bool {
    if program.id.starts_with("examples/") {
        return false;
    }
    match header(&program.source(), "llvm") {
        None => true,
        Some(value) if value == "no" || value.starts_with("no, ") => false,
        Some(value) => panic!("{}: `// llvm: {value}` is not allowed: the header is `// llvm: no, <reason>`", program.id),
    }
}

/// The program that runs WebAssembly modules here: `wasmtime`, or Node.
pub fn wasm_runners() -> Vec<&'static str> {
    ["wasmtime", "node"].into_iter().filter(|p| Command::new(p).arg("--version").output().is_ok()).collect()
}

/// Why `lu build --wasm` failed when the machine lacks the WebAssembly
/// toolchain (clang with a wasm32 target, `wasm-ld`, the WASI sysroot), from
/// the error `lu` printed; `None` for any other failure.
pub fn wasm_toolchain_missing(stderr: &str) -> Option<String> {
    let missing = ["no C compiler with a WebAssembly target", "no WASI sysroot", "`LU_WASI_SYSROOT`", "`wasm-ld` not found"];
    if missing.iter().any(|m| stderr.contains(m)) {
        return Some(stderr.lines().next().unwrap_or("").trim_start_matches("error: ").to_string());
    }
    None
}

/// The command that runs a `.wasm` made by `lu build --wasm` with `runner`
/// (one of `wasm_runners`), the same way `lu run --wasm` does: with the
/// current directory visible, and the 64 MiB stack that deep recursion needs.
pub fn wasm_command(runner: &str, module: &Path) -> Command {
    let mut command = Command::new(runner);
    if runner == "wasmtime" {
        command.args(["run", "-W", "max-wasm-stack=67108864", "--dir", "."]).arg(module);
    } else {
        command.args(["--no-warnings"]).arg(repo().join("runtime").join("lu_wasi.js")).arg(module);
    }
    command
}

/// The WebAssembly tests cannot run without their toolchain. They say so and
/// skip, unless `LU_REQUIRE_WASM=1` is set (for CI, where a skip would hide
/// a broken setup), in which case they fail.
pub fn wasm_skip(why: &str, what: &str) {
    if std::env::var("LU_REQUIRE_WASM").is_ok_and(|v| !v.is_empty() && v != "0") {
        panic!("LU_REQUIRE_WASM is set, but {why}; {what} cannot run");
    }
    eprintln!("note: {why}; {what} did not run");
}
