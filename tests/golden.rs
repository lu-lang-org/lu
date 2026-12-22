//! Golden tests for `lu`, the compiler built from the bootstrap seed.
//!
//! - `tests/run/*.lu` are compiled and run. Stdout must equal the matching
//!   `.out` file. Leading comment lines can set expectations:
//!   - `// panic: <text>`: the program panics (exit code 101) with `<text>` on stderr.
//!   - `// exit: <code> <text>`: the program exits with `<code>` and `<text>` on stderr.
//!   - `// args: a b c`: arguments passed to the program.
//!   - `// env: NAME=value OTHER=value`: environment variables it runs with.
//!   - `// js: no, <reason>`: the program does not run in JavaScript.
//!   - `// wasm: no, <reason>`: the program does not run in WebAssembly.
//!   - `// llvm: no, <reason>`: the program does not run through the LLVM
//!     backend yet (`lu run --llvm`; the reason is what it does not support).
//!   Every other one is also compiled to WebAssembly and run with wasmtime or
//!   Node (when clang with a wasm32 target and the WASI sysroot are there),
//!   and to JavaScript and run with Node (when it is installed), and must
//!   give the same results. `tests/js/*.lu` run
//!   only in JavaScript. The programs of `tests/drops` (their `drop`
//!   methods print, so their output is the order in which values die) run
//!   natively only.
//! - `tests/test/*.lu` (and the module directories in it) are run with `lu test`
//!   (and with `--llvm`, `--wasm` and `--js` when those are installed). Stdout,
//!   with the milliseconds a test took replaced, must equal the `.out` file
//!   (`expected.out` in a directory). Leading comment lines: `// exit: <code>`
//!   (0 by default), `// args: <options of lu test>`, `// stderr: <text>`
//!   that the standard error must contain, and `// js: no`, `// wasm: no` or
//!   `// llvm: no` with a reason.
//! - `tests/errors/*.lu` must fail to compile. The first line is
//!   `// error: <text>`, and `<text>` must appear in the compiler output.
//! - `tests/wasm_errors/*.lu` are fine natively but must fail with `lu check
//!   --wasm` (and `lu build --wasm`): `// error: <text>` as above, and
//!   `// at: <line>:<column>`, where the (first) error is: they come in source order.

use std::process::Command;

mod common;

#[test]
fn run_cases() {
    run_all(None);
}

#[test]
fn run_cases_in_javascript() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("note: Node is not installed; the JavaScript cases did not run");
        return;
    }
    run_all(Some("js"));
}

#[test]
fn run_cases_in_wasm() {
    if let Some(why) = wasm_unavailable() {
        common::wasm_skip(&why, "the WebAssembly cases");
        return;
    }
    run_all(Some("wasm"));
}

/// What only WebAssembly has (SPEC §8, "Panics"): a task that runs out of its
/// stack, or calls what WebAssembly does not have, panics that task only. The
/// programs are in `tests/fixtures`; `join` gives the panic back.
#[test]
fn wasm_task_panics_stay_in_the_task() {
    if let Some(why) = wasm_unavailable() {
        common::wasm_skip(&why, "the WebAssembly task panic cases");
        return;
    }
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let cases = [
        ("wasm_task_overflow.lu", "task panicked: a task's stack overflowed in WebAssembly\n-1\ntrue\n7\n"),
        ("wasm_task_depth.lu", "task panicked: a task's stack overflowed in WebAssembly\n-1\n20000\n"),
        ("wasm_task_unavailable.lu", "task panicked: os.run is not available in WebAssembly\n-1\n"),
    ];
    for (file, expected) in cases {
        let out = Command::new(common::lu()).args(["run", "--wasm"]).arg(fixtures.join(file)).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{file}:\n{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{file}: exited with {:?}", out.status.code());
    }
}

/// An `extern "C"` function that WASI libc does not have, or has with another
/// signature, fails the build with a hint: not a module that traps.
#[test]
fn wasm_refuses_a_c_function_it_cannot_link() {
    if let Some(why) = wasm_unavailable() {
        common::wasm_skip(&why, "the WebAssembly FFI link cases");
        return;
    }
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    for file in ["wasm_ffi_missing.lu", "wasm_ffi_signature.lu"] {
        let out = Command::new(common::lu()).args(["run", "--wasm"]).arg(fixtures.join(file)).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && stderr.contains("must exist in WASI libc with the same signature"), "{file}:\n{stderr}");
    }
}

/// Values narrower than 32 bits cross to C and back as the C ABI says, through
/// both native backends. The C side is `fixtures/ffi_abi.c`.
#[test]
fn ffi_passes_narrow_values_as_c_does() {
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let dir = std::env::temp_dir().join(format!("lu-ffi-abi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (object, library) = (dir.join("ffi_abi.o"), dir.join("libffi_abi.a"));
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    assert!(Command::new(cc).args(["-O2", "-c"]).arg(fixtures.join("ffi_abi.c")).arg("-o").arg(&object).status().unwrap().success());
    assert!(Command::new("ar").arg("rcs").arg(&library).arg(&object).status().unwrap().success());
    let expected = "-1\n-56\n44\n-5536\n4464\n1\n1\n-1\n255\n-1\ntrue\nfalse\n";
    let mut backends = vec![None];
    match common::llvm_unavailable() {
        Some(why) => eprintln!("note: {why}; the FFI ABI case did not run through LLVM"),
        None => backends.push(Some("--llvm")),
    }
    for backend in backends {
        let out = Command::new(common::lu()).arg("run").args(backend).arg(fixtures.join("ffi_abi.lu")).env("LU_CFLAGS", &library).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), expected, "{backend:?}:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every program that does not say `// llvm: no, <reason>` also runs through
/// the LLVM backend (`lu run --llvm`) with the same results. Each slice of
/// M14b removes some of those headers.
#[test]
fn run_cases_in_llvm() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the LLVM cases did not run");
        return;
    }
    run_all(Some("llvm"));
}

/// The IR and the shim build with every clang that is installed, not only the
/// one the rest of the suite happens to use: Apple's (`/usr/bin/clang`) and
/// Homebrew's LLVM, which differ in version and in what they accept. Every
/// fifth program that runs through LLVM is built with each (`LU_LLVM_CC`) and
/// must print what the C build prints. With one clang only, it runs with that
/// one and says so; with none, it skips.
#[test]
fn run_cases_with_each_clang() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the clang matrix did not run");
        return;
    }
    let candidates = ["/usr/bin/clang", "/opt/homebrew/opt/llvm/bin/clang", "/usr/local/opt/llvm/bin/clang"];
    let clangs: Vec<&str> = candidates.into_iter().filter(|c| Command::new(c).arg("--version").output().is_ok_and(|o| o.status.success())).collect();
    if clangs.len() < 2 {
        eprintln!("note: only {} clang found ({clangs:?}); the matrix compares nothing", clangs.len());
    }
    let programs: Vec<common::Program> = common::programs(false).into_iter().filter(common::runs_in_llvm).step_by(5).collect();
    assert!(programs.len() >= 20, "only {} programs in the subset", programs.len());
    let mut failures = Vec::new();
    for clang in &clangs {
        for program in &programs {
            let src = program.source();
            let mut command = Command::new(common::lu());
            command.args(["run", "--llvm"]).arg(&program.path).args(program.args()).envs(program.env()).env("LU_LLVM_CC", clang);
            let mut problems = common::problems(&src, &program.expected(), &command.output().unwrap());
            if !problems.is_empty() {
                problems = common::problems(&src, &program.expected(), &command.output().unwrap());
            }
            if !problems.is_empty() {
                failures.push(format!("{clang}: {}:\n{}", program.id, problems.join("\n")));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// Why `lu run --wasm` cannot work here (no clang with a wasm32 target, no WASI
/// sysroot, no wasmtime or Node), or `None` when it can.
fn wasm_unavailable() -> Option<String> {
    if common::wasm_runners().is_empty() {
        return Some("neither wasmtime nor Node is installed".to_string());
    }
    let hello = common::cases("run").into_iter().find(|p| common::name(p) == "hello.lu").unwrap();
    let probe = std::env::temp_dir().join(format!("lu-wasm-probe-{}.wasm", std::process::id()));
    let out = Command::new(common::lu()).arg("build").arg("--wasm").arg(&hello).arg("-o").arg(&probe).output().unwrap();
    let _ = std::fs::remove_file(&probe);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if let Some(why) = common::wasm_toolchain_missing(&stderr) {
        return Some(why);
    }
    assert!(out.status.success(), "lu build --wasm failed:\n{stderr}");
    None
}

/// Runs every program with `lu run` (natively, or with the flag `js` or `wasm`
/// that names a target), skipping those whose header says `// <target>: no`.
fn run_all(target: Option<&str>) {
    let mut failures = Vec::new();
    let mut ran = 0;
    for program in common::programs(target == Some("js")) {
        let src = program.source();
        if target == Some("llvm") {
            // Checks the header too: only `// llvm: no, <reason>` is allowed.
            if !common::runs_in_llvm(&program) {
                continue;
            }
        } else if let Some(target) = target {
            if common::header(&src, target).is_some() {
                continue;
            }
        }
        ran += 1;
        let mut command = Command::new(common::lu());
        command.arg("run");
        if let Some(target) = target {
            command.arg(format!("--{target}"));
        }
        command.arg(&program.path).args(program.args()).envs(program.env());
        let output = command.output().unwrap();
        let mut problems = common::problems(&src, &program.expected(), &output);
        if !problems.is_empty() {
            // Programs that wait on timers (`sleep_order`) can see another order on a
            // loaded machine: a wrong run gets one more; a program that is really
            // wrong fails twice.
            let again = command.output().unwrap();
            problems = common::problems(&src, &program.expected(), &again);
        }
        if !problems.is_empty() {
            failures.push(format!("{}:\n{}", program.id, problems.join("\n")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
    if target == Some("llvm") {
        assert!(ran >= common::LLVM_PROGRAMS_FLOOR, "only {ran} programs ran through LLVM, at least {} must", common::LLVM_PROGRAMS_FLOOR);
    }
}

#[test]
fn error_cases() {
    let mut failures = Vec::new();
    for path in common::cases("errors") {
        let src = std::fs::read_to_string(&path).unwrap();
        let expected = common::header(&src, "error").unwrap_or_else(|| panic!("{} has no `// error:` header", common::name(&path)));
        // `// mode: test`: the error is one of `lu test` (the fakes of `std/fake`), and
        // `// mode: test-js` one of `lu test --js` (the fakes of effects are native only).
        let mode = common::header(&src, "mode");
        let flags: &[&str] = match mode.as_deref() {
            Some("test") => &["test"],
            Some("test-js") => &["test", "--js"],
            _ => &["check"],
        };
        let output = Command::new(common::lu()).args(flags).arg(&path).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            failures.push(format!("{}: compiled, but expected error `{expected}`", common::name(&path)));
        } else if !stderr.contains(&expected) {
            failures.push(format!("{}: expected `{expected}`, got:\n{stderr}", common::name(&path)));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// `tests/wasm_errors/*.lu` are programs that run natively but cannot be
/// WebAssembly. `lu check --wasm` refuses them with the `// error:` text, at
/// the line and column of the `// at: <line>:<column>` header, and so does
/// `lu build --wasm`, before it needs a C compiler (the one given here does
/// not exist), so none of this needs the WebAssembly toolchain.
#[test]
fn wasm_error_cases() {
    let mut failures = Vec::new();
    for path in common::cases("wasm_errors") {
        let src = std::fs::read_to_string(&path).unwrap();
        let name = common::name(&path);
        let expected = common::header(&src, "error").unwrap_or_else(|| panic!("{name} has no `// error:` header"));
        let at = common::header(&src, "at").unwrap_or_else(|| panic!("{name} has no `// at:` header"));
        // Natively it is fine.
        let native = Command::new(common::lu()).arg("check").arg(&path).output().unwrap();
        if !native.status.success() {
            failures.push(format!("{name}: `lu check` refuses it too:\n{}", String::from_utf8_lossy(&native.stderr)));
        }
        let checked = Command::new(common::lu()).args(["check", "--wasm"]).arg(&path).output().unwrap();
        let built = Command::new(common::lu())
            .args(["build", "--wasm"])
            .arg(&path)
            .arg("-o")
            .arg(std::env::temp_dir().join(format!("lu-wasm-error-{}.wasm", std::process::id())))
            .env("LU_WASM_CC", "/nonexistent/clang")
            .output()
            .unwrap();
        for (command, output) in [("check --wasm", checked), ("build --wasm", built)] {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if output.status.success() {
                failures.push(format!("{name}: `lu {command}` accepted it, but expected error `{expected}`"));
            } else if !stderr.contains(&expected) || !stderr.lines().find(|l| l.contains("-->")).is_some_and(|l| l.ends_with(&format!("{name}:{at}"))) {
                failures.push(format!("{name}: `lu {command}` expected `{expected}` at {at}, got:\n{stderr}"));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn rejects_non_lu_files() {
    let output = Command::new(common::lu()).args(["check", "main.txt"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("is not a `.lu` file"));
}

/// The programs of `tests/test`: a `.lu` file, or a module directory (whose
/// header is in its first file and whose output is `expected.out`).
fn test_programs() -> Vec<common::Program> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
    let mut entries: Vec<std::path::PathBuf> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    let mut programs = Vec::new();
    for path in entries {
        let name = common::name(&path);
        if path.is_dir() {
            let Some(first) = std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "lu")).min() else {
                continue; // data for a case, not a module
            };
            programs.push(common::Program { id: format!("test/{name}"), header_file: first, out_file: path.join("expected.out"), path });
        } else if path.extension().is_some_and(|e| e == "lu") {
            programs.push(common::Program { id: format!("test/{name}"), header_file: path.clone(), out_file: path.with_extension("out"), path });
        }
    }
    programs
}

/// Standard output as the `.out` files have it: how long each test took is
/// `N` (text output) or `0` (JSON), since it changes from run to run.
fn without_times(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if text[i..].starts_with("(") {
            let digits = bytes[i + 1..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 && text[i + 1 + digits..].starts_with(" ms)") {
                out.push_str("(N ms)");
                i += digits + 5;
                continue;
            }
        }
        if text[i..].starts_with("\"ms\":") {
            let digits = bytes[i + 5..].iter().take_while(|b| b.is_ascii_digit()).count();
            if digits > 0 {
                out.push_str("\"ms\":0");
                i += digits + 5;
                continue;
            }
        }
        let c = text[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Runs every program of `tests/test` with `lu test` (and the flag that names a
/// target, `llvm`, `wasm` or `js`), skipping those whose header says
/// `// <target>: no`.
fn run_test_cases(target: Option<&str>) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test");
    let mut failures = Vec::new();
    let mut ran = 0;
    for program in test_programs() {
        let src = program.source();
        if target.is_some_and(|t| common::header(&src, t).is_some()) {
            continue;
        }
        ran += 1;
        let code: i32 = common::header(&src, "exit").map(|e| e.split_whitespace().next().unwrap().parse().unwrap()).unwrap_or(0);
        let stderr_has = common::header(&src, "stderr");
        let mut command = Command::new(common::lu());
        command.arg("test");
        if let Some(target) = target {
            command.arg(format!("--{target}"));
        }
        // The path is relative to `tests/test`, where the programs find their data.
        let relative = program.path.strip_prefix(&dir).unwrap();
        command.args(program.args()).arg(relative).current_dir(&dir);
        let expected = program.expected();
        let problems = |output: &std::process::Output| {
            let stdout = without_times(&String::from_utf8_lossy(&output.stdout));
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut problems = Vec::new();
            if stdout != expected {
                problems.push(format!("stdout differs\n--- expected\n{expected}--- actual\n{stdout}"));
            }
            if output.status.code() != Some(code) {
                problems.push(format!("expected exit code {code}, got {:?}", output.status.code()));
            }
            if let Some(text) = &stderr_has {
                if !stderr.contains(text) {
                    problems.push(format!("stderr does not contain `{text}`:\n{stderr}"));
                }
            }
            problems
        };
        let mut found = problems(&command.output().unwrap());
        if !found.is_empty() {
            // Tests that wait on timers can see another order on a loaded machine.
            found = problems(&command.output().unwrap());
        }
        if !found.is_empty() {
            failures.push(format!("{}:\n{}", program.id, found.join("\n")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
    assert!(ran >= 5, "only {ran} programs of tests/test ran");
}

#[test]
fn test_cases() {
    run_test_cases(None);
}

#[test]
fn test_cases_in_javascript() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("note: Node is not installed; the JavaScript cases of `lu test` did not run");
        return;
    }
    run_test_cases(Some("js"));
}

#[test]
fn test_cases_in_wasm() {
    if let Some(why) = wasm_unavailable() {
        common::wasm_skip(&why, "the WebAssembly cases of `lu test`");
        return;
    }
    run_test_cases(Some("wasm"));
}

#[test]
fn test_cases_in_llvm() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the LLVM cases of `lu test` did not run");
        return;
    }
    run_test_cases(Some("llvm"));
}
