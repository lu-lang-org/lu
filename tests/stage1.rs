//! Tests of `lu`, the Lu compiler, built from the bootstrap seed
//! (`bootstrap/lu.c`). Run from this directory, so the paths in messages are
//! relative to the repository root only when a test says so.
//!
//! - Valid programs: `lu check` accepts the programs of `tests/run`, `js`,
//!   `dom`, `fullstack`, the examples and the compiler itself; `lu emit-c`
//!   compiles the ones with a `main` and refuses the others.
//! - Snapshots (`tests/snapshots/*.txt`, rewritten with
//!   `LU_UPDATE_SNAPSHOTS=1`): the tokens (`lex`), syntax trees (`parse`),
//!   capabilities (`caps`) and JavaScript (`emit-js`, without the runtime) of
//!   a corpus of programs, errors included. `tests/moves/*.out` are the
//!   ownership snapshots (`LU_UPDATE_MOVES=1`).
//! - Runtimes and standard modules: `stage1/runtime.lu` embeds `runtime/lu_rt.h`,
//!   `lu_rt.js` and `lu_wasi.js`, and `stage1/stdlib.lu` the modules in `std`, so `emit-c`
//!   and `emit-js` need no other files.
//! - Driver: `lu run` and `lu build` build and run programs, and `lu build
//!   stage1` makes a compiler that emits the same C.
//! - Destruction: the compiler frees its memory: on its own source it leaks
//!   nothing, and runs the same under `LU_POISON=1`.
//! - Bootstrap seed: `bootstrap/lu.c` is the C of stage1; the system C
//!   compiler turns it into `lu`, which builds a compiler that emits the
//!   same seed.

use std::path::{Path, PathBuf};
use std::process::Command;

mod common;
use common::{lu, repo};

/// The directory of this crate: the test data lives in it.
fn tests() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// A fresh temporary directory.
fn scratch(label: &str) -> PathBuf {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("lu-{label}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn lu_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            lu_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "lu") {
            out.push(path);
        }
    }
}

/// The programs `lu` must accept: valid Lu, with and without a browser part.
fn valid_programs() -> Vec<PathBuf> {
    let tests = tests();
    let mut programs = Vec::new();
    lu_files(&tests.join("run"), &mut programs);
    lu_files(&tests.join("js"), &mut programs);
    lu_files(&tests.join("dom"), &mut programs);
    lu_files(&tests.join("durable"), &mut programs);
    programs.push(tests.join("fullstack").join("app.lu"));
    lu_files(&repo().join("examples"), &mut programs);
    programs.sort();
    programs.push(repo().join("stage1"));
    programs
}

/// The source of a program: the file, or the `main.lu` of a directory.
fn source_of(program: &Path) -> String {
    let file = if program.is_dir() { program.join("main.lu") } else { program.to_path_buf() };
    std::fs::read_to_string(&file).unwrap_or_default()
}

#[test]
fn valid_programs_are_accepted() {
    let mut failures = Vec::new();
    let (mut checked, mut compiled, mut refused) = (0, 0, 0);
    for program in &valid_programs() {
        let out = Command::new(lu()).arg("check").arg(program).output().unwrap();
        checked += 1;
        if !out.status.success() {
            failures.push(format!("{}: `lu check` rejects it:\n{}", program.display(), String::from_utf8_lossy(&out.stderr)));
            continue;
        }
        let has_main = source_of(program).contains("fn main(");
        let c = emit_c(program);
        if has_main {
            compiled += 1;
            if !c.status.success() || c.stdout.is_empty() {
                failures.push(format!("{}: `lu emit-c` cannot compile it:\n{}", program.display(), String::from_utf8_lossy(&c.stderr)));
            }
        } else {
            refused += 1;
            if c.status.success() || !String::from_utf8_lossy(&c.stderr).contains("has no `main`") {
                failures.push(format!("{}: has no `main`, but `lu emit-c` does not refuse it", program.display()));
            }
        }
    }
    eprintln!("valid_programs_are_accepted: {checked} checked, {compiled} compiled, {refused} without `main` refused");
    assert!(checked > 25 && compiled > 25 && refused >= 1, "too few programs: {checked} checked, {compiled} compiled, {refused} refused");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// `lu emit-c`, with the runtimes it embeds.
fn emit_c(module: &Path) -> std::process::Output {
    Command::new(lu()).arg("emit-c").arg(module).output().unwrap()
}

/// The first line where two outputs differ, for messages.
fn first_difference(expected: &[u8], actual: &[u8]) -> String {
    let (e, a) = (String::from_utf8_lossy(expected), String::from_utf8_lossy(actual));
    let first = e.lines().zip(a.lines()).position(|(x, y)| x != y).unwrap_or(e.lines().count().min(a.lines().count()));
    format!("line {}\n  expected: {}\n  actual:   {}", first + 1, e.lines().nth(first).unwrap_or("<end>"), a.lines().nth(first).unwrap_or("<end>"))
}

/// The size above which a snapshot keeps the hash of an output, not the output.
const LARGE_SNAPSHOT_BYTES: usize = 400_000;

/// What `lu <command>` prints for each program: one section per program, with
/// its exit code, standard output and standard error. Paths are relative to
/// the repository, which is also where the commands run. The JavaScript
/// runtime is left out of `emit-js`.
fn snapshot_text(command: &str, programs: &[PathBuf]) -> String {
    let runtime = std::fs::read_to_string(repo().join("runtime").join("lu_rt.js")).unwrap();
    let mut text = String::new();
    for program in programs {
        let relative = program.strip_prefix(repo()).unwrap_or(program);
        let out = Command::new(lu()).arg(command).arg(relative).current_dir(repo()).output().unwrap();
        let mut stdout = String::from_utf8_lossy(&out.stdout).replacen(&runtime, "<lu_rt.js>\n", 1);
        // The IR of a program that uses the agent library is close to a megabyte:
        // a snapshot of all of it would weigh tens of megabytes. Such an output is
        // kept as its size and a hash, which still show any change.
        if command == "emit-ll" && stdout.len() > LARGE_SNAPSHOT_BYTES {
            let hash = stdout.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
            stdout = format!("<{} lines, {} bytes, fnv1a {hash:016x}>\n", stdout.lines().count(), stdout.len());
        }
        text.push_str(&format!("=== {} (exit {})\n{stdout}", relative.display(), out.status.code().unwrap_or(-1)));
        if !stdout.is_empty() && !stdout.ends_with('\n') {
            text.push('\n');
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stderr.is_empty() {
            text.push_str(&format!("--- stderr\n{stderr}"));
        }
    }
    text
}

/// Compares `lu <command>` on `programs` with `tests/snapshots/<name>.txt`.
fn snapshot(name: &str, command: &str, mut programs: Vec<PathBuf>) {
    programs.sort();
    programs.dedup();
    assert!(programs.len() >= 10, "too few programs for the {name} snapshot: {}", programs.len());
    let actual = snapshot_text(command, &programs);
    let path = tests().join("snapshots").join(format!("{name}.txt"));
    if std::env::var("LU_UPDATE_SNAPSHOTS").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "tests/snapshots/{name}.txt is out of date; first difference at {}\nrewrite it with `LU_UPDATE_SNAPSHOTS=1 cargo test --test stage1`",
        first_difference(expected.as_bytes(), actual.as_bytes())
    );
}

fn files_in(dir: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    lu_files(&tests().join(dir), &mut files);
    files
}

#[test]
fn lex_snapshot() {
    snapshot("lex", "lex", files_in("lex"));
}

#[test]
fn parse_snapshot() {
    let mut programs = files_in("parse");
    for valid in ["run/enums.lu", "run/arithmetic.lu", "run/generics.lu", "js/int_range.lu", "dom/controls.lu", "fullstack/app.lu"] {
        programs.push(tests().join(valid));
    }
    snapshot("parse", "parse", programs);
}

#[test]
fn caps_snapshot() {
    let mut programs = files_in("run");
    programs.extend(files_in("js"));
    programs.extend(files_in("durable"));
    snapshot("caps", "caps", programs);
}

/// A program with errors gets only the tool lines from `lu caps`: no agent
/// lines, also when the errors are about its agents.
#[test]
fn caps_audit_is_left_out_when_there_are_errors() {
    for name in ["agent_trifecta", "agent_named_host_text", "agent_approve_function"] {
        let program = tests().join("errors").join(format!("{name}.lu"));
        let out = Command::new(lu()).arg("caps").arg(&program).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{name}: lu caps failed");
        assert!(stdout.contains("tool "), "{name}: no tool lines:\n{stdout}");
        assert!(!stdout.contains("agent at"), "{name}: agent lines in a program with errors:\n{stdout}");
    }
}

/// The version of the email assistant that does not compile gives the errors
/// SPEC §10 shows ("Example: the email assistant"), word for word (the places,
/// which the spec only illustrates, apart).
#[test]
fn email_assistant_draft_errors() {
    let program = tests().join("errors").join("email_assistant_unsafe.lu");
    let out = Command::new(lu()).arg("check").arg(&program).output().unwrap();
    assert!(!out.status.success(), "the unsafe assistant compiled");
    let shown: Vec<String> = String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| !l.trim_start().starts_with("-->"))
        .map(str::to_string)
        .collect();
    let expected = "\
error: this agent has the lethal trifecta: untrusted input from `read_inbox`, private data from `find_contact`, and a way out through `send_email`
  = help: require a person with `ai.tool(send_email).needs_approval()`, or split the agent so that the one that reads has no way out
note: `send_email` can send data out: `uses net(\"smtp.example.org\")`

error: the answers of this agent depend on untrusted data from `read_inbox`, so its type must be `Agent[Untrusted[str]]`
  = help: an untrusted answer can still be shown; check what you act on with `.one_of`, `.validate` or `.trust`

2 errors found";
    assert_eq!(shown.join("\n"), expected);
}

/// The JavaScript of the programs that have a browser part or run in
/// JavaScript, the modules, and the diagnostics `emit-js` gives for the error
/// cases (the ones about the browser among them).
#[test]
fn emit_js_snapshot() {
    let mut programs = valid_programs();
    programs.pop(); // the compiler itself
    programs.extend(files_in("errors"));
    for entry in std::fs::read_dir(tests().join("modules")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            programs.push(path);
        }
    }
    snapshot("emit-js", "emit-js", programs);
}

/// The LLVM IR (`lu emit-ll`, without a directory in the debug information) of
/// the programs of `tests/run` and `tests/drops` that the LLVM backend generates,
/// and what it says about those it cannot generate yet.
#[test]
fn emit_ll_snapshot() {
    let mut programs = files_in("run");
    programs.extend(files_in("drops"));
    snapshot("emit-ll", "emit-ll", programs);
}

/// The `// llvm: no` markers are not stale: `lu emit-ll` refuses every marked
/// program saying that the backend does not support something, and generates
/// every unmarked one.
#[test]
fn llvm_markers_are_current() {
    let mut failures = Vec::new();
    let mut unmarked = 0;
    for program in common::programs(false) {
        if program.id.starts_with("examples/") {
            continue;
        }
        let out = Command::new(lu()).arg("emit-ll").arg(&program.path).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if common::runs_in_llvm(&program) {
            unmarked += 1;
            if !out.status.success() {
                failures.push(format!("{}: has no `// llvm: no` marker, but emit-ll failed:\n{stderr}", program.id));
            }
        } else if out.status.success() {
            failures.push(format!("{}: is marked `// llvm: no`, but emit-ll generates it: remove the marker", program.id));
        } else if !stderr.contains("does not support") {
            failures.push(format!("{}: is marked `// llvm: no`, but emit-ll failed for another reason:\n{stderr}", program.id));
        }
    }
    assert!(unmarked >= common::LLVM_PROGRAMS_FLOOR, "only {unmarked} programs are unmarked");
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// A tool of LLVM, in `PATH` or in Homebrew's LLVM.
fn llvm_tool(name: &str) -> Option<PathBuf> {
    for dir in ["", "/opt/homebrew/opt/llvm/bin", "/usr/local/opt/llvm/bin"] {
        let path = if dir.is_empty() { PathBuf::from(name) } else { Path::new(dir).join(name) };
        if Command::new(&path).arg("--version").output().is_ok() {
            return Some(path);
        }
    }
    None
}

/// The IR of every program of `tests/run` that the backend generates passes
/// LLVM's verifier (`opt -passes=verify`), when `opt` is there.
#[test]
fn ll_is_valid() {
    let Some(opt) = llvm_tool("opt") else {
        eprintln!("note: `opt` is not installed; the IR was not verified");
        return;
    };
    let dir = scratch("ll-valid");
    let mut checked = 0;
    let mut failures = Vec::new();
    for program in files_in("run").into_iter().chain(files_in("drops")) {
        let out = Command::new(lu()).arg("emit-ll").arg(&program).output().unwrap();
        if !out.status.success() {
            continue; // not supported yet: `emit_ll_snapshot` says why
        }
        let ir = dir.join(format!("{}.ll", common::name(&program)));
        std::fs::write(&ir, &out.stdout).unwrap();
        let verified = Command::new(&opt).args(["-passes=verify", "-disable-output"]).arg(&ir).output().unwrap();
        if !verified.status.success() {
            failures.push(format!("{}:\n{}", common::name(&program), String::from_utf8_lossy(&verified.stderr)));
        }
        checked += 1;
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(checked >= 5, "too few programs generated: {checked}");
    assert!(failures.is_empty(), "{} invalid modules:\n{}", failures.len(), failures.join("\n"));
}

/// The line table of a program built with `lu build --llvm` maps its code to
/// the lines of the `.lu` file (what a debugger shows).
#[test]
fn ll_line_tables() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the line table was not checked");
        return;
    }
    let Some(dwarfdump) = llvm_tool("llvm-dwarfdump").or_else(|| llvm_tool("dwarfdump")) else {
        eprintln!("note: no `llvm-dwarfdump` or `dwarfdump`; the line table was not checked");
        return;
    };
    let dir = scratch("ll-lines");
    let exe = dir.join("lines");
    let built = Command::new(lu()).arg("build").arg("--llvm").arg(tests().join("llvm").join("lines.lu")).arg("-o").arg(&exe).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "lu build --llvm failed:\n{}", String::from_utf8_lossy(&built.stderr));
    // macOS keeps the debug information next to the binary (`lines.dSYM`).
    let dsym = dir.join("lines.dSYM");
    let target = if dsym.exists() { dsym } else { exe.clone() };
    let dump = Command::new(&dwarfdump).arg("--debug-line").arg(&target).output().unwrap();
    let text = String::from_utf8_lossy(&dump.stdout).into_owned();
    // The rows of the files named `lines.lu`: their lines. File numbers are per table.
    let mut names: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
    let mut pending: Option<u64> = None;
    let mut lines = std::collections::BTreeSet::new();
    for row in text.lines() {
        let trimmed = row.trim();
        if trimmed.starts_with("debug_line[") {
            names.clear();
        } else if let Some(rest) = trimmed.strip_prefix("file_names[") {
            pending = rest.split(']').next().and_then(|n| n.trim().parse().ok());
        } else if let Some(name) = trimmed.strip_prefix("name: ") {
            if let Some(n) = pending.take() {
                names.insert(n, name.trim_matches('"').to_string());
            }
        } else if trimmed.starts_with("0x") {
            let fields: Vec<&str> = trimmed.split_whitespace().collect();
            if let (Some(line), Some(file)) = (fields.get(1).and_then(|f| f.parse::<u64>().ok()), fields.get(3).and_then(|f| f.parse::<u64>().ok())) {
                if names.get(&file).is_some_and(|n| n.ends_with("lines.lu")) {
                    lines.insert(line);
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    for wanted in [4u64, 7, 13, 15] {
        assert!(lines.contains(&wanted), "no machine code at lines.lu:{wanted}; the lines of lines.lu in the table: {lines:?}\n{text}");
    }
}

/// The variables of a program built with `lu build --llvm` (at -O0, where
/// every one is kept) are in the debugger under their Lu names: `lldb` stops on
/// a line, lists the parameters and locals, and prints their values.
#[test]
fn ll_variables_in_lldb() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the variables were not checked");
        return;
    }
    let Some(lldb) = llvm_tool("lldb") else {
        eprintln!("note: no `lldb`; the variables were not checked");
        return;
    };
    let dir = scratch("ll-variables");
    let exe = dir.join("variables");
    let source = tests().join("llvm").join("variables.lu");
    let built = Command::new(lu()).arg("build").arg("--llvm").arg(&source).arg("-o").arg(&exe).env("LU_CFLAGS", "-O0").current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "lu build --llvm failed:\n{}", String::from_utf8_lossy(&built.stderr));
    // The line of `return` in `describe`, where all its locals exist.
    let line = std::fs::read_to_string(&source).unwrap().lines().position(|l| l.contains("return years")).unwrap() + 1;
    let mut cmd = Command::new(&lldb);
    cmd.arg("-b").arg("-o").arg(format!("b variables.lu:{line}")).args(["-o", "run", "-o", "frame variable", "-o", "p years", "-o", "p person.home.y", "-o", "parray 3 scores.data", "-o", "kill", "-o", "quit"]).arg(&exe);
    let child = cmd.current_dir(&dir).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    // A debugger that hangs must not block the suite: kill it after two minutes.
    let pid = child.id();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let finished = done.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(120));
        if !finished.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
        }
    });
    let out = child.wait_with_output().unwrap();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_dir_all(&dir);
    if !text.contains("stop reason = breakpoint") {
        // A sandbox or a missing permission can forbid debugging: not a failure of the backend.
        assert!(!text.contains("variables.lu:"), "lldb did not stop at variables.lu:{line}:\n{text}");
        eprintln!("note: lldb could not run the program; the variables were not checked:\n{text}");
        return;
    }
    // Names and values, not types or addresses (those depend on the debugger).
    for wanted in [
        "person = ", "name = ", "\"hello, lu\"", "len = 9", "age = 41", "x = 5", "y = 6", "active = true", "wait = 5000", "years = 42",
        "tag = Rect", "w = 3", "h = 4", "some = true", "value = 7", "scores = ", "table = ", "[0] = 10", "[1] = 20", "[2] = 30",
    ] {
        assert!(text.contains(wanted), "lldb shows no `{wanted}`:\n{text}");
    }
}

/// The ownership pass over the expanded program: `lu moves` prints what each
/// expression moves, copies (and so duplicates) and hands to a task, and the
/// output matches `tests/moves/*.out`. Rewrite them with `LU_UPDATE_MOVES=1`.
#[test]
fn moves_snapshots() {
    let files = files_in("moves");
    assert!(files.len() >= 2, "too few cases in tests/moves");
    let mut failures = Vec::new();
    for file in &files {
        let out = Command::new(lu()).arg("moves").arg(file).output().unwrap();
        let actual = String::from_utf8_lossy(&out.stdout).into_owned();
        let expected_file = file.with_extension("out");
        if std::env::var("LU_UPDATE_MOVES").is_ok() {
            std::fs::write(&expected_file, &actual).unwrap();
            continue;
        }
        let expected = std::fs::read_to_string(&expected_file).unwrap_or_default();
        if !out.status.success() || actual != expected {
            failures.push(format!(
                "{}: exit {:?}\n--- expected\n{expected}--- actual\n{actual}{}",
                file.display(),
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Destruction (M13): the compiler built from the seed frees what it owns. On
/// its own source and on a program that imports the standard modules written in
/// Lu it leaks nothing, and on every valid program it emits the same C under
/// `LU_POISON=1` (which turns a use after free or a double free into garbage
/// or an abort) as without.
#[test]
fn compiler_frees_its_memory() {
    let mut failures = Vec::new();
    for (command, target) in [("emit-c", repo().join("stage1")), ("caps", tests().join("run").join("agents.lu"))] {
        let run = Command::new(lu()).arg(command).arg(&target).current_dir(repo()).env("LU_LEAKS", "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        if !run.status.success() || stderr.contains("leaked") {
            failures.push(format!("lu {command} {}: {}", target.display(), stderr.lines().find(|l| l.contains("leaked")).unwrap_or("failed")));
        }
    }
    let mut compared = 0;
    for program in &valid_programs() {
        let expected = emit_c(program);
        let actual = Command::new(lu()).arg("emit-c").arg(program).env("LU_POISON", "1").env("LU_LEAKS", "1").output().unwrap();
        compared += 1;
        let stderr = String::from_utf8_lossy(&actual.stderr);
        if actual.status.code() != expected.status.code() || actual.stdout != expected.stdout || stderr.contains("leaked") {
            failures.push(format!(
                "{}: exit {:?}, expected {:?}; the C differs at {}\n{stderr}",
                program.display(),
                actual.status.code(),
                expected.status.code(),
                first_difference(&expected.stdout, &actual.stdout),
            ));
        }
    }
    eprintln!("compiler_frees_its_memory: {compared} runs compared");
    assert!(compared > 25, "too few runs: {compared}");
    assert!(failures.is_empty(), "{} runs differ:\n{}", failures.len(), failures.join("\n"));
}

/// The driver: `lu run` and `lu build` build and run programs, and `lu build
/// stage1` makes a compiler that emits the same C as the one that built it.
#[test]
fn driver_builds_and_runs() {
    let dir = scratch("driver");
    let tests = tests();

    // `lu run` gives the program's output and exit code, and passes arguments.
    let mut failures = Vec::new();
    for name in ["arithmetic", "control_flow", "enums", "os_run", "caps_process", "std_io", "errors"] {
        let program = tests.join("run").join(format!("{name}.lu"));
        let src = std::fs::read_to_string(&program).unwrap();
        let expected = std::fs::read_to_string(program.with_extension("out")).unwrap();
        let args: Vec<String> = src
            .lines()
            .find_map(|l| l.strip_prefix("// args: "))
            .map(|a| a.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        let code: i32 = src
            .lines()
            .find_map(|l| l.strip_prefix("// exit: "))
            .map(|e| e.split_whitespace().next().unwrap().parse().unwrap())
            .unwrap_or(0);
        let out = Command::new(lu()).arg("run").arg(&program).args(&args).current_dir(&tests).output().unwrap();
        if String::from_utf8_lossy(&out.stdout) != expected || out.status.code() != Some(code) {
            failures.push(format!(
                "lu run {name}: exit {:?} (want {code})\n{}\n{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }

    // `lu build` writes a binary, named after the module by default.
    let program = tests.join("run").join("arithmetic.lu");
    let built = Command::new(lu()).arg("build").arg(&program).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "lu build failed:\n{}", String::from_utf8_lossy(&built.stderr));
    let ran = Command::new(dir.join("arithmetic")).output().unwrap();
    if ran.stdout != std::fs::read(program.with_extension("out")).unwrap() {
        failures.push("the binary `lu build` wrote prints something else".to_string());
    }

    // The same through JavaScript, when Node is there.
    if Command::new("node").arg("--version").output().is_ok() {
        let out = Command::new(lu()).arg("run").arg("--js").arg(&program).output().unwrap();
        if out.stdout != std::fs::read(program.with_extension("out")).unwrap() || !out.status.success() {
            failures.push(format!("lu run --js differs:\n{}", String::from_utf8_lossy(&out.stderr)));
        }
        let js = Command::new(lu()).arg("build").arg("--js").arg(&program).current_dir(&dir).output().unwrap();
        let want = Command::new(lu()).arg("emit-js").arg(&program).output().unwrap();
        if !js.status.success() || std::fs::read(dir.join("arithmetic.js")).unwrap() != want.stdout {
            failures.push("lu build --js writes other JavaScript than lu emit-js".to_string());
        }
    }

    // Errors: the diagnostics, an exit code of 1, and no output file.
    let bad = tests.join("errors").join("caps_process.lu");
    let out = Command::new(lu()).arg("build").arg(&bad).arg("-o").arg(dir.join("bad")).output().unwrap();
    if out.status.code() != Some(1) || dir.join("bad").exists() || !String::from_utf8_lossy(&out.stderr).contains("may run programs") {
        failures.push(format!("lu build of a program with errors: {:?}\n{}", out.status.code(), String::from_utf8_lossy(&out.stderr)));
    }
    let out = Command::new(lu()).arg("build").arg(&program).arg("-o").arg(&dir).output().unwrap();
    if out.status.code() != Some(1) || !String::from_utf8_lossy(&out.stderr).contains("is a directory") {
        failures.push("lu build -o <directory> does not refuse".to_string());
    }

    // Self-build: lu2 = `lu build stage1`; it emits the same C as lu.
    let lu2 = dir.join("lu2");
    let built = Command::new(lu()).arg("build").arg(repo().join("stage1")).arg("-o").arg(&lu2).output().unwrap();
    assert!(built.status.success(), "lu build stage1 failed:\n{}", String::from_utf8_lossy(&built.stderr));
    let c1 = emit_c(&repo().join("stage1")).stdout;
    let c2 = Command::new(&lu2).arg("emit-c").arg(repo().join("stage1")).output().unwrap().stdout;
    if c1 != c2 {
        failures.push("the compiler `lu build stage1` makes emits other C than lu".to_string());
    }
    // And it builds and runs programs too.
    let out = Command::new(&lu2).arg("run").arg(&program).output().unwrap();
    if out.stdout != std::fs::read(program.with_extension("out")).unwrap() {
        failures.push("lu2 run differs".to_string());
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Long chains compile and run on every backend this machine has, and nesting
/// past the limit is a compile error, not a crash of the compiler.
#[test]
fn deep_nesting_is_compiled_or_refused() {
    let dir = scratch("deep");
    let chain = |item: &str, op: &str, n: usize| vec![item; n].join(op);
    let else_ifs: String = (0..1180).map(|i| format!(" else if n == {i} {{\n        print({i})\n    }}")).collect();
    let long = format!(
        "fn main() {{\n    let n = 1\n    let t = true\n    let s = \"a\"\n    print({plus})\n    print({and})\n    print(({cat}).len())\n    if n == -1 {{\n        print(0)\n    }}{else_ifs}\n{open}    print(n)\n{close}}}\n",
        plus = chain("n", " + ", 1500),
        and = chain("t", " && ", 1500),
        cat = chain("s", " + ", 1500),
        open = "    if n == 1 {\n".repeat(820),
        close = "    }\n".repeat(820),
    );
    let program = dir.join("long.lu");
    std::fs::write(&program, long).unwrap();
    let mut targets: Vec<&[&str]> = vec![&[], &["--js"]];
    if common::llvm_unavailable().is_none() {
        targets.push(&["--llvm"]);
    }
    let mut failures = Vec::new();
    for target in targets {
        let out = Command::new(lu()).arg("run").args(target).arg(&program).output().unwrap();
        if !out.status.success() || out.stdout != b"1500\ntrue\n1500\n1\n1\n" {
            failures.push(format!("lu run {target:?}: {:?}\n{}", out.status.code(), String::from_utf8_lossy(&out.stderr)));
        }
    }
    for (name, expr) in [("plus", chain("1", " + ", 100_000)), ("parens", format!("{}1{}", "(".repeat(100_000), ")".repeat(100_000))), ("not", format!("{}true", "!".repeat(100_000)))] {
        let program = dir.join(format!("{name}.lu"));
        std::fs::write(&program, format!("fn main() {{\n    let x = {expr}\n}}\n")).unwrap();
        let out = Command::new(lu()).arg("check").arg(&program).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(1) || !stderr.contains("levels deep") {
            failures.push(format!("lu check {name}: {:?}\n{stderr}", out.status.code()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// The C of a long chain of strings built by calls takes time in proportion to
/// its length. Four times the terms may take twelve times as long, which leaves
/// room for a busy machine; a quadratic emitter takes sixteen, and the cubic one
/// this guards against took sixty-four.
#[test]
fn long_chains_are_emitted_in_linear_time() {
    let dir = scratch("chain-time");
    let time = |terms: usize| {
        let program = dir.join(format!("chain{terms}.lu"));
        let chain = vec!["f()"; terms].join(" + ");
        std::fs::write(&program, format!("fn f() -> str {{\n    return \"a\"\n}}\n\nfn main() {{\n    let s = {chain}\n    print(s.len())\n}}\n")).unwrap();
        // The best of three, so that a pause in one run does not count.
        (0..3)
            .map(|_| {
                let start = std::time::Instant::now();
                let out = Command::new(lu()).arg("emit-c").arg(&program).output().unwrap();
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                start.elapsed()
            })
            .min()
            .unwrap()
    };
    let short = time(300).max(std::time::Duration::from_millis(100));
    let long = time(1200);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(long < short * 12, "300 terms: {short:?}, 1200 terms: {long:?}");
}

/// `lu test`: which modules a path names, the options, exit codes, errors as
/// JSON, and what the other commands do with tests (leave them out).
#[test]
fn lu_test_driver() {
    let dir = scratch("lu-test");
    let write = |path: &str, text: &str| {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write("tree/ok/ok_test.lu", "test fn passes() {\n    assert_eq(1, 1)\n}\n");
    // A comment or a string that says `test fn ` does not make a module of tests, and neither does `assert_eq(`.
    write("tree/nothing/lib.lu", "// a test fn is not here, nor is assert_eq(1, 1)\nfn main() {\n    print(\"not a test module: test fn x() assert_eq(2, 2)\")\n}\n");
    write("tree/bad/bad.lu", "fn two() -> int {\n    return 2\n}\n\ntest fn fails() {\n    assert_eq(two(), 3)\n}\n");
    write("tree/deep/er/er_test.lu", "test fn also_passes() {\n    assert(true)\n}\n");
    let lu_test = |args: &[&str]| Command::new(lu()).arg("test").args(args).current_dir(&dir).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut failures = Vec::new();

    // `dir/...`: every module below it that has tests, each built and run, and the exit code of the worst.
    let out = lu_test(&["tree/..."]);
    let stdout = text(&out.stdout);
    if out.status.code() != Some(1) || stdout.matches("result: ok. 1 passed").count() != 2 || stdout.matches("result: FAILED. 0 passed, 1 failed").count() != 1 || stdout.contains("not a test module") {
        failures.push(format!("lu test tree/...: {:?}\n{stdout}\n{}", out.status.code(), text(&out.stderr)));
    }
    // A module on its own; no path means the current directory (`tree/ok` has one).
    let out = lu_test(&["tree/ok"]);
    if out.status.code() != Some(0) || !text(&out.stdout).contains("test ok_test.lu:1 passes ... ok") {
        failures.push(format!("lu test tree/ok: {:?}\n{}", out.status.code(), text(&out.stdout)));
    }
    let out = Command::new(lu()).arg("test").current_dir(dir.join("tree/ok")).output().unwrap();
    if out.status.code() != Some(0) || !text(&out.stdout).contains("1 passed") {
        failures.push(format!("lu test (no path): {:?}\n{}", out.status.code(), text(&out.stdout)));
    }

    // Options: unknown ones and bad values are refused before anything is built.
    for (args, want) in [(&["--nope"][..], "unknown option `--nope`"), (&["-j", "0", "tree/ok"], "`-j` takes how many tests"), (&["-j"], "`-j` needs a value"), (&["--filter"], "`--filter` needs a value"), (&["missing_dir/..."], "is not a directory")] {
        let out = lu_test(args);
        if out.status.code() != Some(1) || !text(&out.stderr).contains(want) {
            failures.push(format!("lu test {args:?}: {:?}, expected `{want}`:\n{}", out.status.code(), text(&out.stderr)));
        }
    }

    // A program that does not compile: the errors as usual, or as JSON, and exit code 1.
    write("broken/broken_test.lu", "test fn wrong() {\n    let n: int = \"text\"\n}\n");
    let out = lu_test(&["broken"]);
    if out.status.code() != Some(1) || !text(&out.stderr).contains("broken_test.lu:2:18") {
        failures.push(format!("lu test of a program that does not compile:\n{}", text(&out.stderr)));
    }
    let out = lu_test(&["--json", "broken"]);
    let stdout = text(&out.stdout);
    if out.status.code() != Some(1) || !stdout.starts_with("{\"event\":\"compile_error\",\"file\":\"broken/broken_test.lu\",\"line\":2,\"col\":18,\"message\":\"") || stdout.lines().count() != 1 {
        failures.push(format!("lu test --json of a program that does not compile:\n{stdout}"));
    }
    // A syntax error in a test too, and in JSON a missing path.
    write("syntax/syntax_test.lu", "test fn wrong(n: int) {\n}\n");
    let out = lu_test(&["--json", "syntax"]);
    if out.status.code() != Some(1) || !text(&out.stdout).contains("\"message\":\"a test function takes no parameters") {
        failures.push(format!("lu test --json of a bad test function:\n{}", text(&out.stdout)));
    }
    let out = lu_test(&["--json", "nowhere.lu"]);
    if out.status.code() != Some(1) || !text(&out.stdout).starts_with("{\"event\":\"compile_error\"") {
        failures.push(format!("lu test --json of a file that is not there:\n{}{}", text(&out.stdout), text(&out.stderr)));
    }

    // The names a test cannot have, and calling one.
    write("names/main_test.lu", "test fn main() {\n}\n");
    write("calls/calls_test.lu", "test fn helper() {\n}\n\ntest fn calls_it() {\n    helper()\n}\n");
    write("clash/clash.lu", "fn shared() {\n}\n\ntest fn shared() {\n}\n");
    for (module, want) in [("names", "a test cannot be named `main`"), ("calls", "`helper` is a test function: only `lu test` runs it"), ("clash", "`shared` is declared more than once")] {
        let out = lu_test(&[module]);
        if out.status.code() != Some(1) || !text(&out.stderr).contains(want) {
            failures.push(format!("lu test {module}: {:?}, expected `{want}`:\n{}", out.status.code(), text(&out.stderr)));
        }
    }

    // Every other command leaves the tests, and the `*_test.lu` files, out.
    let cases = tests().join("test");
    let out = Command::new(lu()).arg("run").arg("main_kept.lu").current_dir(&cases).output().unwrap();
    if out.status.code() != Some(7) || text(&out.stdout) != "main ran 42\n" {
        failures.push(format!("lu run of a module with tests: {:?}\n{}", out.status.code(), text(&out.stdout)));
    }
    let exe = dir.join("module_dir_exe");
    let built = Command::new(lu()).arg("build").arg("module_dir").arg("-o").arg(&exe).current_dir(&cases).output().unwrap();
    let ran = Command::new(&exe).output();
    if !built.status.success() || ran.map(|r| text(&r.stdout)).unwrap_or_default() != "hello world\n" {
        failures.push(format!("lu build of a module with a `*_test.lu` file:\n{}", text(&built.stderr)));
    }
    let c = Command::new(lu()).arg("emit-c").arg("module_dir").current_dir(&cases).output().unwrap();
    if !c.status.success() || text(&c.stdout).contains("fixture") || text(&c.stdout).contains("greets_nobody") {
        failures.push("lu emit-c of a module with a `*_test.lu` file has its tests".to_string());
    }
    for program in ["main_kept.lu", "module_dir"] {
        let out = Command::new(lu()).arg("check").arg(program).current_dir(&cases).output().unwrap();
        if !out.status.success() {
            failures.push(format!("lu check {program}:\n{}", text(&out.stderr)));
        }
    }
    // `*_test.lu` is part of a directory only for `lu test`: alone, the helper is not there.
    let out = Command::new(lu()).arg("check").arg("module_dir/lib.lu").current_dir(&cases).output().unwrap();
    if !out.status.success() {
        failures.push(format!("lu check module_dir/lib.lu:\n{}", text(&out.stderr)));
    }

    // The same tests reported as JSON, one object per line, by every module of a tree.
    let out = lu_test(&["--json", "tree/..."]);
    let stdout = text(&out.stdout);
    if out.status.code() != Some(1) || stdout.lines().any(|l| !l.starts_with("{\"event\":\"") || !l.ends_with('}')) || stdout.matches("\"event\":\"summary\"").count() != 3 {
        failures.push(format!("lu test --json tree/...:\n{stdout}"));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// `-j N` runs N tests at once: the five tests of `tests/test/parallel.lu` sleep
/// for 1.1 seconds together, and `-j 4` takes about half a second, where one at a
/// time takes more than a second. The summary says how long the run took.
#[test]
fn lu_test_runs_tests_at_once() {
    let cases = tests().join("test");
    let elapsed = |jobs: &str| -> u64 {
        let out = Command::new(lu()).args(["test", "-j", jobs, "parallel.lu"]).current_dir(&cases).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let last = stdout.lines().last().unwrap_or("").to_string();
        let ms = last.rsplit('(').next().unwrap().trim_end_matches(" ms)").parse::<u64>().unwrap_or_else(|_| panic!("no time in `{last}`"));
        assert!(stdout.contains("4 passed, 1 failed"), "{stdout}");
        ms
    };
    let together = elapsed("4");
    let alone = elapsed("1");
    assert!(together < 900, "-j 4 took {together} ms");
    assert!(alone >= 1100, "-j 1 took {alone} ms: the tests did not run one after the other");
}

/// A Lu string literal for arbitrary text.
fn lu_literal(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `stage1/stdlib.lu`: the standard modules written in Lu (`std`), as
/// constants, since Lu0 cannot embed files. Regenerate with
/// `LU_UPDATE_STDLIB=1 cargo test stdlib_is_current`.
fn render_stdlib() -> String {
    let mut out = String::from(
        "// Generated from `std/*.lu` by `cargo test stdlib_is_current` with\n// `LU_UPDATE_STDLIB=1`. Do not edit.\n\n",
    );
    let modules = ["http", "ai", "ui", "durable", "budget", "task", "assert", "testing", "log", "filepath", "iter", "fs", "fake", "mem", "net", "crypto", "ffi", "math", "regex", "url", "cli", "collections", "csv", "compress", "sqlite", "sync", "metrics"];
    for m in modules {
        let src = std::fs::read_to_string(repo().join("std").join(format!("{m}.lu"))).unwrap();
        out.push_str(&format!("const STD_{} = {}\n\n", m.to_uppercase(), lu_literal(&src)));
    }
    out.push_str("/// The source of a standard module written in Lu, by import path.\nfn std_source(module: str) -> ?str {\n    return match module {\n");
    for m in modules {
        out.push_str(&format!("        \"std/{m}\" => STD_{}\n", m.to_uppercase()));
    }
    out.push_str("        _ => none\n    }\n}\n");
    out
}

#[test]
fn stdlib_is_current() {
    let path = repo().join("stage1").join("stdlib.lu");
    let want = render_stdlib();
    if std::env::var("LU_UPDATE_STDLIB").is_ok() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(have == want, "stage1/stdlib.lu is out of date: run `LU_UPDATE_STDLIB=1 cargo test stdlib_is_current`");
}

/// `stage1/runtime.lu`: the C and JavaScript runtimes and the WebAssembly
/// runner (`runtime`) as constants, for the same reason. Regenerate with
/// `LU_UPDATE_RUNTIME=1 cargo test runtime_is_current`.
fn render_runtime() -> String {
    let read = |name: &str| std::fs::read_to_string(repo().join("runtime").join(name)).unwrap();
    format!(
        "// Generated from `runtime/lu_rt.h`, `lu_rt.js` and `lu_wasi.js` by `cargo test runtime_is_current`\n// with `LU_UPDATE_RUNTIME=1`. Do not edit.\n\n/// The C runtime, the start of every program's C.\nconst RUNTIME_C = {}\n\n/// The JavaScript runtime, the start of every program's JavaScript.\nconst RUNTIME_JS = {}\n\n/// The Node script that runs a WebAssembly module (`lu run --wasm` without wasmtime).\nconst RUNTIME_WASI = {}\n",
        lu_literal(&read("lu_rt.h")),
        lu_literal(&read("lu_rt.js")),
        lu_literal(&read("lu_wasi.js"))
    )
}

#[test]
fn runtime_is_current() {
    let path = repo().join("stage1").join("runtime.lu");
    let want = render_runtime();
    if std::env::var("LU_UPDATE_RUNTIME").is_ok() {
        std::fs::write(&path, &want).unwrap();
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(have == want, "stage1/runtime.lu is out of date: run `LU_UPDATE_RUNTIME=1 cargo test runtime_is_current`");
}

/// A task that panics (in a program that unwinds) does not stop at the panic:
/// `lu_panic*` returns, so each call of the runtime that panics must leave its
/// function at once with a harmless value, and must not touch the data the
/// check just refused. Every use of `lu_panic(`, `lu_panic_str(`, `lu_panic_raw(`
/// and `lu_index_panic(` in `runtime/lu_rt.h` has a `return` in the same block
/// right after it (the same line, or the next non-blank one). The sites that
/// are not catchable (the panics of the runtime itself) use `lu_panic_abort`
/// or `lu_wpanic`, which never return, and are not covered.
#[test]
fn runtime_panic_sites_are_audited() {
    let text = std::fs::read_to_string(repo().join("runtime").join("lu_rt.h")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let mut failures = Vec::new();
    let mut sites = 0;
    for (i, line) in lines.iter().enumerate() {
        let code = line.trim_start();
        if code.starts_with("/*") || code.starts_with('*') || code.starts_with("//") {
            continue;
        }
        for call in ["lu_panic(", "lu_panic_str(", "lu_panic_raw(", "lu_index_panic("] {
            let Some(at) = line.find(call) else { continue };
            // Definitions, and the macro-free helpers that forward to each other.
            if line.contains("static void") || line[..at].ends_with('_') {
                continue;
            }
            // The forwarders (`lu_panic` -> `lu_panic_raw`, `lu_panic_str` -> `lu_panic_raw`,
            // `lu_index_panic` -> `lu_panic`) are themselves `LU_NORETURN` functions: their callers return.
            if lines[..i].iter().rev().take(6).any(|l| l.contains("LU_NORETURN static void lu_")) {
                continue;
            }
            sites += 1;
            let rest = &line[at..];
            let after_call = match rest.find(';') {
                Some(end) => &rest[end..],
                None => "",
            };
            let next = lines[i + 1..].iter().map(|l| l.trim()).find(|l| !l.is_empty()).unwrap_or("");
            if !(after_call.contains("return") || next.starts_with("return")) {
                failures.push(format!("lu_rt.h:{}: `{}` is not followed by a return", i + 1, line.trim()));
            }
        }
    }
    assert!(sites >= 20, "found only {sites} panic sites: the audit lost them");
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// Every `.lu` file of the repository that `lu fmt` is about: the compiler,
/// the standard modules, the examples and the tests.
fn repo_lu_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in ["stage1", "std", "examples", "tests"] {
        lu_files(&repo().join(dir), &mut files);
    }
    files.retain(|f| !f.components().any(|c| c.as_os_str() == "target"));
    files.sort();
    files
}

/// Whether `lu parse` accepts the file: the ones that do not (the error cases
/// of the lexer and the parser) are not formatted.
fn parses(file: &Path) -> bool {
    let out = Command::new(lu()).arg("parse").arg(file).output().unwrap();
    !String::from_utf8_lossy(&out.stdout).starts_with("error ")
}

/// The files of `repo_lu_files` that parse.
fn parseable_repo_files() -> Vec<PathBuf> {
    let all = repo_lu_files();
    let flags = in_parallel(&all, |f| parses(f));
    all.into_iter().zip(flags).filter(|(_, ok)| *ok).map(|(f, _)| f).collect()
}

/// `work` on every item, on a few threads, in order.
fn in_parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = 8;
    let size = items.len().div_ceil(threads).max(1);
    std::thread::scope(|s| {
        let handles: Vec<_> = items.chunks(size).map(|chunk| s.spawn(|| chunk.iter().map(&work).collect::<Vec<R>>())).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap()).collect()
    })
}

/// What `lu fmt --stdout` prints for a file.
fn fmt_stdout(file: &Path) -> std::process::Output {
    Command::new(lu()).args(["fmt", "--stdout"]).arg(file).output().unwrap()
}

/// A syntax tree dump without the positions (`@12-34`).
fn without_spans(tree: &str) -> String {
    let bytes = tree.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'-' {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k > j + 1 {
                    i = k;
                    continue;
                }
            }
        }
        let c = tree[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// `lu fmt` on the fixtures of `tests/fmt`: `<name>.lu` is a messy file whose
/// first line is the `// fmt: no` header (it keeps the repository's own check
/// off the fixture); the test formats the rest, and `<name>.fmt` is the
/// result. The result is already formatted: it is a fixed point.
/// `LU_UPDATE_SNAPSHOTS=1` rewrites the `.fmt` files.
#[test]
fn fmt_cases() {
    let dir = scratch("fmt-cases");
    let mut failures = Vec::new();
    let cases = common::cases("fmt");
    assert!(cases.len() >= 5, "too few formatter cases: {}", cases.len());
    for case in cases {
        let input = std::fs::read_to_string(&case).unwrap();
        let (header, body) = input.split_once('\n').unwrap();
        assert!(header.starts_with("// fmt: no"), "{}: the first line must be the `// fmt: no` header", case.display());
        let file = dir.join(common::name(&case));
        std::fs::write(&file, body).unwrap();
        let out = fmt_stdout(&file);
        let actual = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            failures.push(format!("{}: lu fmt failed:\n{}", case.display(), String::from_utf8_lossy(&out.stderr)));
            continue;
        }
        let expected_path = case.with_extension("fmt");
        if std::env::var("LU_UPDATE_SNAPSHOTS").is_ok() {
            std::fs::write(&expected_path, &actual).unwrap();
        }
        let expected = std::fs::read_to_string(&expected_path).unwrap_or_default();
        if actual != expected {
            failures.push(format!("{} differs from {}: {}", case.display(), expected_path.display(), first_difference(expected.as_bytes(), actual.as_bytes())));
        }
        // The result needs no more formatting, and means the same.
        std::fs::write(&file, &actual).unwrap();
        let again = Command::new(lu()).args(["fmt", "--check"]).arg(&file).output().unwrap();
        if !again.status.success() {
            failures.push(format!("{}: the result of lu fmt is not a fixed point", case.display()));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// The formatter on every file of the repository that parses: formatting the
/// result changes nothing, and the syntax tree (positions aside) is the one of
/// the source.
#[test]
fn fmt_is_idempotent_and_keeps_the_tree() {
    let files = parseable_repo_files();
    assert!(files.len() > 500, "too few files: {}", files.len());
    let dir = scratch("fmt-idempotent");
    let problems: Vec<Option<String>> = in_parallel(&files.iter().enumerate().collect::<Vec<_>>(), |(n, file)| {
        let once = fmt_stdout(file);
        if !once.status.success() {
            return Some(format!("{}: lu fmt failed:\n{}", file.display(), String::from_utf8_lossy(&once.stderr)));
        }
        let copy = dir.join(format!("{n}.lu"));
        std::fs::write(&copy, &once.stdout).unwrap();
        let twice = fmt_stdout(&copy);
        if twice.stdout != once.stdout {
            return Some(format!("{}: formatting twice is not the same as once: {}", file.display(), first_difference(&once.stdout, &twice.stdout)));
        }
        let tree = |f: &Path| without_spans(&String::from_utf8_lossy(&Command::new(lu()).arg("parse").arg(f).output().unwrap().stdout));
        if tree(file) != tree(&copy) {
            return Some(format!("{}: the syntax tree changed", file.display()));
        }
        None
    });
    let _ = std::fs::remove_dir_all(&dir);
    let failures: Vec<String> = problems.into_iter().flatten().collect();
    assert!(failures.is_empty(), "{} of {} files:\n{}", failures.len(), files.len(), failures.join("\n"));
}

/// The driver: `--check` lists and exits 1, a file is rewritten in place only
/// when it changes, `--stdout` writes nothing, a file with a syntax error is
/// left alone, `// fmt: no` skips a file, and directories and `dir/...`.
#[test]
fn fmt_check_and_stdout() {
    let dir = scratch("fmt-driver");
    let write = |path: &str, text: &str| {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    let read = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap();
    let fmt = |args: &[&str]| Command::new(lu()).arg("fmt").args(args).current_dir(&dir).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let clean = "fn main() {\n    print(\"hi\")\n}\n";
    let messy = "fn main(){\r\n\tprint( \"hi\" )   \r\n\r\n\r\n}\r\n";
    write("clean.lu", clean);
    write("messy.lu", messy);
    write("skipped.lu", "// fmt: no, the layout is the test\nfn main(){ }\n");
    write("broken.lu", "fn main( {\n");
    write("sub/deep.lu", messy);
    write("sub/notes.txt", "not a Lu file");
    let mut failures = Vec::new();

    // `--check`: nothing is written; the files that would change are listed, exit code 1.
    let out = fmt(&["--check", "clean.lu", "skipped.lu"]);
    if out.status.code() != Some(0) || !out.stdout.is_empty() {
        failures.push(format!("--check of formatted files: {:?} {}", out.status.code(), text(&out.stdout)));
    }
    let out = fmt(&["--check", "messy.lu"]);
    if out.status.code() != Some(1) || text(&out.stdout) != "messy.lu\n" || read("messy.lu") != messy {
        failures.push(format!("--check of a messy file: {:?} {}", out.status.code(), text(&out.stdout)));
    }
    // A directory: its own files, with the syntax error reported and the rest still listed.
    let out = fmt(&["--check", "."]);
    if out.status.code() != Some(1) || text(&out.stdout) != "./messy.lu\n" || !text(&out.stderr).contains("error: ./broken.lu:1:") {
        failures.push(format!("--check .: {:?} {} / {}", out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    let out = fmt(&["--check", "./..."]);
    if text(&out.stdout) != "./messy.lu\n./sub/deep.lu\n" {
        failures.push(format!("--check ./...: {}", text(&out.stdout)));
    }
    let out = fmt(&["--check", "sub"]);
    if out.status.code() != Some(1) || text(&out.stdout) != "sub/deep.lu\n" {
        failures.push(format!("--check sub: {:?} {}", out.status.code(), text(&out.stdout)));
    }

    // `--stdout` prints the result and leaves the file.
    let out = fmt(&["--stdout", "messy.lu"]);
    if out.status.code() != Some(0) || text(&out.stdout) != clean || read("messy.lu") != messy {
        failures.push(format!("--stdout: {:?} {:?}", out.status.code(), text(&out.stdout)));
    }
    let out = fmt(&["--stdout", "clean.lu", "messy.lu"]);
    if out.status.code() != Some(1) || !text(&out.stderr).contains("`--stdout` takes one file") {
        failures.push(format!("--stdout of two files: {:?} {}", out.status.code(), text(&out.stderr)));
    }
    let out = fmt(&["--check", "--stdout", "clean.lu"]);
    if out.status.code() != Some(1) || !text(&out.stderr).contains("cannot be used together") {
        failures.push(format!("--check --stdout: {:?} {}", out.status.code(), text(&out.stderr)));
    }
    let out = fmt(&["--nope"]);
    if out.status.code() != Some(1) || !text(&out.stderr).contains("unknown option `--nope`") {
        failures.push(format!("--nope: {:?} {}", out.status.code(), text(&out.stderr)));
    }

    // A syntax error leaves the file alone, with exit code 1; a path that is not there too.
    let out = fmt(&["broken.lu"]);
    if out.status.code() != Some(1) || read("broken.lu") != "fn main( {\n" || !text(&out.stderr).contains("error: broken.lu:1:") {
        failures.push(format!("a file with a syntax error: {:?} {}", out.status.code(), text(&out.stderr)));
    }
    let out = fmt(&["nowhere.lu"]);
    if out.status.code() != Some(1) || !text(&out.stderr).contains("`nowhere.lu` does not exist") {
        failures.push(format!("a missing file: {:?} {}", out.status.code(), text(&out.stderr)));
    }

    // In place: the changed files are rewritten (LF only), the others are not touched, nothing is printed.
    let before = std::fs::metadata(dir.join("clean.lu")).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let out = fmt(&["clean.lu", "skipped.lu", "messy.lu", "sub"]);
    let after = std::fs::metadata(dir.join("clean.lu")).unwrap().modified().unwrap();
    if out.status.code() != Some(0) || !out.stdout.is_empty() || read("messy.lu") != clean || read("sub/deep.lu") != clean {
        failures.push(format!("in place: {:?} {} / {}", out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    if before != after || read("clean.lu") != clean || read("skipped.lu") != "// fmt: no, the layout is the test\nfn main(){ }\n" {
        failures.push("in place: a file that does not change was written, or the `// fmt: no` file was formatted".to_string());
    }
    let out = fmt(&["--check", "./..."]);
    if out.status.code() != Some(1) || text(&out.stdout) != "" || !text(&out.stderr).contains("broken.lu") {
        // only `broken.lu` is left, and it is reported, not listed
        failures.push(format!("--check after formatting: {:?} {} / {}", out.status.code(), text(&out.stdout), text(&out.stderr)));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// The repository is formatted: `lu fmt --check` lists no file of `stage1`,
/// `std`, `examples` or `tests` (the files that do not parse, the error cases
/// of the lexer and the parser, are left out, and so are the ones that start
/// with `// fmt: no`, which `lu fmt` skips by itself). Fix it with `lu fmt`.
#[test]
fn repo_is_fmt_clean() {
    let files = parseable_repo_files();
    assert!(files.len() > 500, "too few files: {}", files.len());
    let mut unformatted = Vec::new();
    for chunk in files.chunks(100) {
        let out = Command::new(lu()).args(["fmt", "--check"]).args(chunk).current_dir(repo()).output().unwrap();
        unformatted.extend(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string));
        assert!(out.status.code().is_some_and(|c| c <= 1), "lu fmt failed:\n{}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(unformatted.is_empty(), "{} files are not formatted; run `lu fmt` on them:\n{}", unformatted.len(), unformatted.join("\n"));
}

/// An expression nested 301 deep, the limit the compiler promises, formats on
/// one line and still compiles.
#[test]
fn fmt_depth_301() {
    let dir = scratch("fmt-depth");
    let file = dir.join("deep.lu");
    let deep = format!("fn main() {{\n    let x = {}1{}\n    print(\"{{x}}\")\n}}\n", "(1+".repeat(301), ")".repeat(301));
    std::fs::write(&file, &deep).unwrap();
    let out = fmt_stdout(&file);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "lu fmt failed on the deep expression:\n{}", String::from_utf8_lossy(&out.stderr));
    assert!(text.contains("let x = (1 + (1 + (1 + (1 + "), "{}", &text[..text.len().min(120)]);
    assert_eq!(text.lines().count(), 4);
    std::fs::write(&file, &text).unwrap();
    let c = emit_c(&file);
    assert!(c.status.success(), "lu emit-c cannot compile the formatted expression:\n{}", String::from_utf8_lossy(&c.stderr));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The seed as `compiler` emits it. The C names the source files, so it is
/// always made from the repository root with the module spelled `stage1`.
fn emit_seed(compiler: &Path) -> std::process::Output {
    Command::new(compiler).arg("emit-c").arg("stage1").current_dir(repo()).output().unwrap()
}

/// `bootstrap/lu.c`: the C of stage1 with the runtimes and standard modules
/// embedded, so a clean checkout builds `lu` with a C compiler alone.
/// Regenerate with `LU_UPDATE_BOOTSTRAP=1 cargo test bootstrap_is_current`.
#[test]
fn bootstrap_is_current() {
    let path = repo().join("bootstrap").join("lu.c");
    let c = emit_seed(lu());
    assert!(c.status.success(), "lu could not compile stage1:\n{}", String::from_utf8_lossy(&c.stderr));
    if std::env::var("LU_UPDATE_BOOTSTRAP").is_ok() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &c.stdout).unwrap();
    }
    let have = std::fs::read(&path).unwrap_or_default();
    assert!(have == c.stdout, "bootstrap/lu.c is out of date: run `LU_UPDATE_BOOTSTRAP=1 cargo test bootstrap_is_current`");
}

/// The seed is a fixed point: `lu` built from it builds stage1 into a
/// compiler that emits the seed again.
#[test]
fn bootstrap_seed_is_a_fixed_point() {
    let seed = std::fs::read(repo().join("bootstrap").join("lu.c")).unwrap();
    let lu = common::lu();
    let dir = std::env::temp_dir().join(format!("lu-seed-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let again = dir.join("lu-again");
    let built = Command::new(lu).arg("build").arg(repo().join("stage1")).arg("-o").arg(&again).output().unwrap();
    assert!(built.status.success(), "lu (from the seed) could not build stage1:\n{}", String::from_utf8_lossy(&built.stderr));
    let c = emit_seed(&again);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(c.status.success(), "the rebuilt lu could not compile stage1:\n{}", String::from_utf8_lossy(&c.stderr));
    assert!(c.stdout == seed, "the compiler built from the seed emits another C than the seed: {}", first_difference(&seed, &c.stdout));
}

/// A compiler built with `LU_UNWIND=1` (every function checks for a panic of its
/// task after the calls that can make one) is the same compiler: it emits the
/// seed again. Prints how much slower it is than the normal one and fails far
/// above what it measures (about 2%).
#[test]
fn unwinding_compiler_reproduces_the_seed() {
    let seed = std::fs::read(repo().join("bootstrap").join("lu.c")).unwrap();
    let dir = scratch("unwinding-compiler");
    let built = Command::new(lu()).env("LU_UNWIND", "1").arg("build").arg(repo().join("stage1")).arg("-o").arg(dir.join("lu-unwind")).output().unwrap();
    assert!(built.status.success(), "LU_UNWIND=1 lu could not build stage1:\n{}", String::from_utf8_lossy(&built.stderr));
    let time = |bin: &Path| {
        let mut best = f64::MAX;
        let mut out = Vec::new();
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let c = emit_seed(bin);
            best = best.min(start.elapsed().as_secs_f64());
            assert!(c.status.success(), "{} could not compile stage1:\n{}", bin.display(), String::from_utf8_lossy(&c.stderr));
            out = c.stdout;
        }
        (best, out)
    };
    let (unwinding, c) = time(&dir.join("lu-unwind"));
    assert!(c == seed, "the compiler built with LU_UNWIND=1 emits another C than the seed: {}", first_difference(&seed, &c));
    let normal_bin = dir.join("lu-normal");
    let normal = Command::new(lu()).arg("build").arg(repo().join("stage1")).arg("-o").arg(&normal_bin).output().unwrap();
    assert!(normal.status.success(), "lu could not build stage1:\n{}", String::from_utf8_lossy(&normal.stderr));
    let (plain, _) = time(&normal_bin);
    let _ = std::fs::remove_dir_all(&dir);
    eprintln!("unwinding compiler: {unwinding:.3}s, normal: {plain:.3}s, ratio {:.3}", unwinding / plain);
    // Run next to other tests this is noisy (alone it is about 2%): only a real regression fails.
    assert!(unwinding / plain < 1.25,"unwinding costs {:.1}% on emit-c stage1", (unwinding / plain - 1.0) * 100.0);
}

/// The files for WebAssembly (`*_wasm.lu`) are checked with the native `lu`
/// alone, so a mismatch between `build_wasm.lu` and `build_native.lu` shows
/// everywhere, toolchain or not. A directory with only files of the other
/// target says so.
#[test]
fn wasm_target_files_are_checked() {
    let check = Command::new(lu()).args(["check", "--wasm", "stage1"]).current_dir(repo()).output().unwrap();
    assert!(check.status.success(), "lu check --wasm stage1 failed:\n{}", String::from_utf8_lossy(&check.stderr));
    let dir = scratch("target-files");
    std::fs::write(dir.join("only_wasm.lu"), "fn main() {}\n").unwrap();
    let native_only = scratch("target-files-native");
    std::fs::write(native_only.join("only_native.lu"), "fn main() {}\n").unwrap();
    let wasm_dir = dir.join("m");
    std::fs::create_dir_all(&wasm_dir).unwrap();
    std::fs::rename(dir.join("only_wasm.lu"), wasm_dir.join("main_wasm.lu")).unwrap();
    let out = Command::new(lu()).arg("check").arg(&wasm_dir).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("has only `*_wasm.lu` files"), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(lu()).args(["check", "--wasm"]).arg(&wasm_dir).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(lu()).args(["check", "--wasm"]).arg(&native_only).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("has only `*_native.lu` files"), "{}", String::from_utf8_lossy(&out.stderr));
    let out = Command::new(lu()).arg("check").arg(&native_only).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&native_only);
}

/// `lu bench` builds in a private directory of `TMPDIR` and removes it, so two
/// runs never share a file.
#[test]
fn bench_uses_a_private_directory() {
    let dir = scratch("lu-bench");
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(dir.join("b.lu"), "fn bench_add() {\n    let x = 1 + 1\n}\n").unwrap();
    let start = || {
        Command::new(lu()).args(["bench", "b.lu"]).current_dir(&dir).env("TMPDIR", &tmp).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap()
    };
    for run in [start(), start()] {
        let out = run.wait_with_output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).starts_with("bench_add "), "{:?}\n{}", out.status.code(), String::from_utf8_lossy(&out.stderr));
    }
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0, "`lu bench` left files in TMPDIR");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The compiler as WebAssembly (M14): `lu build --wasm stage1` makes `lu.wasm`,
/// and under wasmtime (and under Node's WASI, when both are installed) its
/// `emit-c stage1` prints the seed byte for byte. That is the fixed point
/// across targets: a compiler running in another machine model emits the same
/// C. It skips with a note when the WebAssembly toolchain is missing.
///
/// The compiler is not whole in Wasm: `build_wasm.lu` stands in for
/// `build_native.lu`, so `lu build` and `lu run` say they need a process.
#[test]
fn wasm_compiler_reproduces_the_seed() {
    let runners = common::wasm_runners();
    if runners.is_empty() {
        common::wasm_skip("neither wasmtime nor Node is installed", "the lu.wasm test");
        return;
    }
    let dir = scratch("lu-wasm");
    let wasm = dir.join("lu.wasm");
    let started = std::time::Instant::now();
    let built = Command::new(lu()).args(["build", "--wasm", "stage1", "-o"]).arg(&wasm).current_dir(repo()).output().unwrap();
    let stderr = String::from_utf8_lossy(&built.stderr);
    if let Some(why) = common::wasm_toolchain_missing(&stderr) {
        common::wasm_skip(&why, "the lu.wasm test");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    assert!(built.status.success(), "lu build --wasm stage1 failed:\n{stderr}");
    let build_time = started.elapsed();
    let seed = std::fs::read(repo().join("bootstrap").join("lu.c")).unwrap();
    let mut failures = Vec::new();
    for runner in runners {
        let started = std::time::Instant::now();
        let out = common::wasm_command(runner, &wasm).args(["emit-c", "stage1"]).current_dir(repo()).output().unwrap();
        eprintln!("wasm_compiler_reproduces_the_seed: lu.wasm built in {build_time:.1?}; `emit-c stage1` under {runner} took {:.1?}", started.elapsed());
        if !out.status.success() || out.stdout != seed {
            failures.push(format!("{runner}: exit {:?}; the C differs at {}\n{}", out.status.code(), first_difference(&seed, &out.stdout), String::from_utf8_lossy(&out.stderr)));
        }
        // The rest of the compiler works too, and the commands that need a process say so.
        let check = common::wasm_command(runner, &wasm).args(["check", "stage1"]).current_dir(repo()).output().unwrap();
        if !check.status.success() {
            failures.push(format!("{runner}: `check stage1` failed:\n{}", String::from_utf8_lossy(&check.stderr)));
        }
        let refused = common::wasm_command(runner, &wasm).args(["build", "stage1"]).current_dir(repo()).output().unwrap();
        if refused.status.success() || !String::from_utf8_lossy(&refused.stderr).contains("`lu build` is not available in WebAssembly") {
            failures.push(format!("{runner}: `build` in lu.wasm: {:?}\n{}", refused.status.code(), String::from_utf8_lossy(&refused.stderr)));
        }
        let bench = common::wasm_command(runner, &wasm).args(["bench", "tests/fixtures/bench_one.lu"]).current_dir(repo()).output().unwrap();
        if bench.status.success() || !String::from_utf8_lossy(&bench.stderr).contains("`lu bench` is not available in WebAssembly") {
            failures.push(format!("{runner}: `bench` in lu.wasm: {:?}\n{}", bench.status.code(), String::from_utf8_lossy(&bench.stderr)));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The compiler through the LLVM backend (M14b): `lu build --llvm stage1` makes
/// a compiler from the IR the backend generates for the compiler itself, and
/// that compiler's `emit-c stage1` prints the seed byte for byte and its
/// `emit-ll stage1` prints what the C-built `lu` prints. The compiler is the
/// largest program the backend has seen (every feature, a huge drop workload),
/// so a miscompile anywhere shows as a different output here. It takes about
/// half a minute and skips with a note when no clang is installed.
#[test]
fn llvm_compiler_reproduces_the_seed() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("note: {why}; the LLVM-built compiler was not tested");
        return;
    }
    let dir = scratch("lu-llvm");
    let compiler = dir.join("lu-llvm");
    let started = std::time::Instant::now();
    let built = Command::new(lu()).args(["build", "--llvm", "stage1", "-o"]).arg(&compiler).current_dir(repo()).output().unwrap();
    assert!(built.status.success(), "lu build --llvm stage1 failed:\n{}", String::from_utf8_lossy(&built.stderr));
    eprintln!("llvm_compiler_reproduces_the_seed: built in {:.1?}", started.elapsed());
    let seed = std::fs::read(repo().join("bootstrap").join("lu.c")).unwrap();
    let c = emit_seed(&compiler);
    assert!(c.status.success(), "the LLVM-built lu could not compile stage1:\n{}", String::from_utf8_lossy(&c.stderr));
    assert!(c.stdout == seed, "the LLVM-built compiler emits another C than the seed: {}", first_difference(&seed, &c.stdout));
    let emit_ll = |compiler: &Path| Command::new(compiler).arg("emit-ll").arg("stage1").current_dir(repo()).output().unwrap();
    let expected = emit_ll(lu());
    let actual = emit_ll(&compiler);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(expected.status.success(), "lu emit-ll stage1 failed:\n{}", String::from_utf8_lossy(&expected.stderr));
    assert!(actual.status.success(), "the LLVM-built lu could not emit the IR of stage1:\n{}", String::from_utf8_lossy(&actual.stderr));
    assert!(actual.stdout == expected.stdout, "the LLVM-built compiler emits other IR than the C-built one: {}", first_difference(&expected.stdout, &actual.stdout));
}
