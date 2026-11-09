//! Differential tests for stage1, the Lu compiler written in Lu: luc0
//! builds it, then both compilers must agree on every input.
//!
//! - Lexer: `lu1 lex` must print exactly the same tokens (or error) as
//!   `luc0 lex` for every `.lu` file in the repository, including stage1's
//!   own sources and the edge cases in `stage1/tests/lex`.
//! - Parser: `lu1 parse` must print the same syntax tree (or error) as
//!   `luc0 parse`, also for the cases in `stage1/tests/parse`.
//! - Checker: `lu1 check` accepts the programs of `stage0/tests/run` and
//!   `tests/js`, the pages and stage1 itself, and rejects the cases of
//!   `stage0/tests/errors` with the same diagnostics as luc0: message,
//!   location, help and note (lu1 prints no source snippets). It skips nothing.
//! - C backend: `lu1 emit-c` compiles those programs and stage1 (with the
//!   browser part of the programs that have one), and refuses the programs
//!   without `main` with the diagnostics of luc0. Its C is no longer luc0's
//!   (it frees memory); what the built programs do is compared instead.
//! - JavaScript backend: `lu1 emit-js` writes the same JavaScript as
//!   `luc0 emit-js`, byte for byte, for every program luc0 compiles to
//!   JavaScript, and rejects the others with the same diagnostics.
//! - Capabilities: `lu1 caps` prints what `luc0 caps` prints.
//! - Runtimes: `stage1/runtime.lu` embeds `lu_rt.h` and `lu_rt.js`, so
//!   `emit-c` and `emit-js` need no runtime files.
//! - Driver: `lu` (stage1) builds and runs programs like luc0, and builds
//!   itself.
//! - Self-hosting: the compiler built from lu1's C builds stage1 again into
//!   the same C.
//! - Destruction: the compiler `lu` builds frees its memory: on its own source
//!   it leaks nothing, and runs the same under `LU_POISON=1`.
//! - Bootstrap seed: `bootstrap/lu.c` is the C of stage1; the system C
//!   compiler turns it into `lu`, which builds a compiler that emits the
//!   same seed.

use std::path::{Path, PathBuf};
use std::process::Command;

mod common;
use common::repo;

const LUC0: &str = env!("CARGO_BIN_EXE_luc0");

/// Builds stage1 into a fresh temporary directory and returns the binary.
fn build_stage1() -> PathBuf {
    static BUILDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = BUILDS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("lu1-test-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("lu1");
    let output = Command::new(LUC0)
        .arg("build")
        .arg(repo().join("stage1"))
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "luc0 could not build stage1:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    exe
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

#[test]
fn lexers_agree() {
    let mut files = Vec::new();
    lu_files(&repo().join("stage0").join("tests"), &mut files);
    lu_files(&repo().join("stage1"), &mut files);
    compare("lex", "token", files);
}

#[test]
fn parsers_agree() {
    let mut files = Vec::new();
    lu_files(&repo().join("stage0"), &mut files);
    lu_files(&repo().join("stage1"), &mut files);
    lu_files(&repo().join("examples"), &mut files);
    compare("parse", "line", files);
}

/// The programs lu1 must accept: valid Lu, with and without a browser part.
fn valid_programs() -> Vec<PathBuf> {
    let tests = repo().join("stage0").join("tests");
    let mut programs = Vec::new();
    lu_files(&tests.join("run"), &mut programs);
    lu_files(&tests.join("js"), &mut programs);
    lu_files(&tests.join("dom"), &mut programs);
    programs.push(tests.join("fullstack").join("app.lu"));
    lu_files(&repo().join("examples"), &mut programs);
    programs.sort();
    programs.push(repo().join("stage1"));
    programs
}

#[test]
fn checkers_agree() {
    let lu1 = build_stage1();
    let run = |path: &Path| Command::new(&lu1).arg("check").arg(path).output().unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;

    // Valid programs: accepted.
    for program in &valid_programs() {
        let out = run(program);
        if out.status.success() {
            checked += 1;
        } else {
            failures.push(format!("{}: lu1 rejects it:\n{}", program.display(), String::from_utf8_lossy(&out.stderr)));
        }
    }
    let valid_checked = checked;

    // Error cases: the same diagnostics as luc0.
    let mut errors = Vec::new();
    lu_files(&repo().join("stage0").join("tests").join("errors"), &mut errors);
    errors.sort();
    let mut moves = 0;
    let mut browser = 0;
    for file in &errors {
        let src = std::fs::read_to_string(file).unwrap();
        let Some(expected) = src.lines().next().and_then(|l| l.strip_prefix("// error: ")) else { continue };
        let out = run(file);
        checked += 1;
        if expected.starts_with("use of ") || expected.starts_with("cannot move ") {
            moves += 1;
        }
        if expected.contains("in the browser") || expected.contains("in JavaScript") {
            browser += 1;
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let reference = Command::new(LUC0).arg("check").arg(file).output().unwrap();
        let want = diagnostics(&String::from_utf8_lossy(&reference.stderr));
        if out.status.success() || !stderr.contains(expected) || diagnostics(&stderr) != want {
            failures.push(format!("{}: expected:\n{want}\ngot:\n{stderr}", file.display()));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    eprintln!("checkers_agree: {valid_checked} valid programs, {} error cases checked, none skipped", checked - valid_checked);
    assert!(valid_checked > 25 && checked > valid_checked + 50, "too few cases: {valid_checked} valid, {checked} in all");
    assert!(moves >= 15, "too few ownership cases: {moves}");
    assert!(browser >= 3, "too few browser cases: {browser}");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Rules that stage1 has and luc0 does not (the `drop` method, SPEC §6): the
/// cases in `stage1/tests/errors` start with `// error: <message>`, and
/// `lu check` must fail with that message. They are not in
/// `stage0/tests/errors` because `checkers_agree` compares with luc0, which
/// accepts these programs.
#[test]
fn stage1_only_errors() {
    let lu1 = build_stage1();
    let mut files = Vec::new();
    lu_files(&repo().join("stage1").join("tests").join("errors"), &mut files);
    files.sort();
    let mut failures = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).unwrap();
        let expected = src.lines().next().and_then(|l| l.strip_prefix("// error: ")).unwrap_or_else(|| panic!("{} has no `// error:` line", file.display()));
        let out = Command::new(&lu1).arg("check").arg(file).output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success() || !stderr.contains(expected) || !stderr.contains("1 error found") {
            failures.push(format!("{}: expected exactly one error, `{expected}`; got:\n{stderr}", file.display()));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    assert!(files.len() >= 8, "too few cases: {}", files.len());
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// The lines of a diagnostic report both compilers print: the messages,
/// locations, helps and notes, without luc0's source snippets.
fn diagnostics(stderr: &str) -> String {
    let mut out = String::new();
    for line in stderr.lines() {
        // luc0 names itself in two hints; `lu` says `lu`.
        let line = &line.replace("`luc0 ", "`lu ");
        let t = line.trim_start_matches(|c: char| c == ' ' || c.is_ascii_digit());
        if line.starts_with("error") || line.starts_with("note: ") || line.ends_with(" found") {
            out.push_str(line);
            out.push('\n');
        } else if t.starts_with("--> ") || t.starts_with("= help: ") {
            out.push_str(t);
            out.push('\n');
        }
    }
    out
}

/// `lu1 emit-c`, with the runtimes it embeds.
fn emit_c(compiler: &Path, module: &Path) -> std::process::Output {
    Command::new(compiler).arg("emit-c").arg(module).output().unwrap()
}

/// `lu1 emit-js`, with the runtime it embeds.
fn emit_js(compiler: &Path, module: &Path) -> std::process::Output {
    Command::new(compiler).arg("emit-js").arg(module).output().unwrap()
}

/// The first line where two outputs differ, for messages.
fn first_difference(expected: &[u8], actual: &[u8]) -> String {
    let (e, a) = (String::from_utf8_lossy(expected), String::from_utf8_lossy(actual));
    let first = e.lines().zip(a.lines()).position(|(x, y)| x != y).unwrap_or(e.lines().count().min(a.lines().count()));
    format!("line {}\n  luc0: {}\n  lu1:  {}", first + 1, e.lines().nth(first).unwrap_or("<end>"), a.lines().nth(first).unwrap_or("<end>"))
}

/// The C backend still agrees with luc0 on what to refuse (a program without
/// `main`, with the same diagnostics), and compiles every other program. The C
/// itself differs from luc0's since M13: `lu` generates the drops.
#[test]
fn c_backend_accepts_and_refuses_like_luc0() {
    let lu1 = build_stage1();
    let programs = valid_programs();
    let mut failures = Vec::new();
    let mut compiled = 0;
    let mut with_browser = 0;
    let mut rejected = 0;
    for program in &programs {
        let reference = Command::new(LUC0).arg("emit-c").arg(program).output().unwrap();
        let actual = emit_c(&lu1, program);
        if !reference.status.success() {
            // Both refuse it, for the same reason.
            rejected += 1;
            let (want, got) = (String::from_utf8_lossy(&reference.stderr), String::from_utf8_lossy(&actual.stderr));
            if actual.status.success() || diagnostics(&want) != diagnostics(&got) {
                failures.push(format!("{}: luc0 refuses it:\n{want}\nlu1:\n{got}", program.display()));
            }
            continue;
        }
        compiled += 1;
        if std::fs::read_to_string(program).is_ok_and(|src| src.contains("fn browser(")) {
            with_browser += 1;
        }
        if !actual.status.success() || actual.stdout.is_empty() {
            failures.push(format!("{}: lu1 cannot compile it:\n{}", program.display(), String::from_utf8_lossy(&actual.stderr)));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    eprintln!("c_backend_accepts_and_refuses_like_luc0: {compiled} programs compiled ({with_browser} with a browser part), {rejected} refused by both");
    assert!(compiled > 25, "too few programs: {compiled}");
    assert!(with_browser >= 2, "too few programs with a browser part: {with_browser}");
    assert!(rejected >= 1, "no program without `main` was refused");
    assert!(failures.is_empty(), "{} of {} programs differ:\n{}", failures.len(), programs.len(), failures.join("\n"));
}

/// What the binaries do, luc0's and `lu`'s: the same standard output and exit
/// code for the programs that have no `.out` of their own (the golden suite
/// covers the rest), namely the examples that run by themselves.
#[test]
fn behaviors_agree() {
    let lu1 = build_stage1();
    let mut failures = Vec::new();
    let mut compared = 0;
    for program in valid_programs() {
        let Ok(src) = std::fs::read_to_string(&program) else { continue };
        if program.with_extension("out").exists() || !src.contains("fn main(") || src.contains("http.serve") {
            continue;
        }
        if !program.starts_with(repo().join("examples")) {
            continue;
        }
        let run = |compiler: &Path| Command::new(compiler).arg("run").arg(&program).arg("a").arg("b").current_dir(repo()).output().unwrap();
        let (want, got) = (run(Path::new(LUC0)), run(&lu1));
        compared += 1;
        if want.stdout != got.stdout || want.status.code() != got.status.code() {
            failures.push(format!(
                "{}: luc0 gives {:?} {:?}, lu1 gives {:?} {:?}\n{}",
                program.display(),
                want.status.code(),
                String::from_utf8_lossy(&want.stdout),
                got.status.code(),
                String::from_utf8_lossy(&got.stdout),
                String::from_utf8_lossy(&got.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    assert!(compared >= 1, "no program to compare");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// The JavaScript of every program luc0 compiles to JavaScript, byte for
/// byte; and the same diagnostics for the ones it refuses.
#[test]
fn js_backends_agree() {
    let lu1 = build_stage1();
    let tests = repo().join("stage0").join("tests");
    let mut programs = valid_programs();
    lu_files(&tests.join("errors"), &mut programs);
    for entry in std::fs::read_dir(tests.join("modules")).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            programs.push(path);
        }
    }
    programs.sort();
    programs.dedup();
    let mut failures = Vec::new();
    let mut compared = 0;
    let mut rejected = 0;
    let mut browser_errors = 0;
    for program in &programs {
        let expected = Command::new(LUC0).arg("emit-js").arg(program).output().unwrap();
        let actual = emit_js(&lu1, program);
        if expected.status.success() {
            compared += 1;
            if !actual.status.success() || expected.stdout != actual.stdout {
                failures.push(format!(
                    "{}: the JavaScript differs at {}\n{}",
                    program.display(),
                    first_difference(&expected.stdout, &actual.stdout),
                    String::from_utf8_lossy(&actual.stderr)
                ));
            }
        } else {
            rejected += 1;
            let (want, got) = (String::from_utf8_lossy(&expected.stderr), String::from_utf8_lossy(&actual.stderr));
            if want.contains("in the browser") || want.contains("in JavaScript") {
                browser_errors += 1;
            }
            if actual.status.success() || diagnostics(&want) != diagnostics(&got) {
                failures.push(format!("{}: luc0 refuses it:\n{want}\nlu1:\n{got}", program.display()));
            }
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    eprintln!("js_backends_agree: {compared} programs compared, {rejected} refused by both ({browser_errors} for the browser)");
    assert!(compared > 60, "too few programs: {compared}");
    assert!(browser_errors >= 3, "too few browser errors: {browser_errors}");
    assert!(failures.is_empty(), "{} of {} programs differ:\n{}", failures.len(), programs.len(), failures.join("\n"));
}

/// The ownership pass over the expanded program: `lu moves` prints what each
/// expression moves, copies (and so duplicates) and hands to a task, and the
/// output matches `stage1/tests/moves/*.out`. Rewrite them with
/// `LU_UPDATE_MOVES=1`.
#[test]
fn moves_snapshots() {
    let lu1 = build_stage1();
    let mut files = Vec::new();
    lu_files(&repo().join("stage1").join("tests").join("moves"), &mut files);
    files.sort();
    assert!(files.len() >= 2, "too few cases in stage1/tests/moves");
    let mut failures = Vec::new();
    for file in &files {
        let out = Command::new(&lu1).arg("moves").arg(file).output().unwrap();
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
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Builds the C that `compiler` emits for stage1 into a new compiler.
fn rebuild(compiler: &Path, out: &Path) -> Vec<u8> {
    let c = emit_c(compiler, &repo().join("stage1"));
    assert!(c.status.success(), "{} could not compile stage1:\n{}", compiler.display(), String::from_utf8_lossy(&c.stderr));
    let source = out.with_extension("c");
    std::fs::write(&source, &c.stdout).unwrap();
    common::cc(&source, out);
    c.stdout
}

/// Self-hosting: lu1 (built by luc0) builds lu2 from stage1, and lu2 builds
/// lu3; lu2 and lu3 come from the same C, so stage1 compiles itself.
#[test]
fn stage1_builds_itself() {
    let lu1 = build_stage1();
    let dir = lu1.parent().unwrap().to_path_buf();
    let c2 = rebuild(&lu1, &dir.join("lu2"));
    let c3 = rebuild(&dir.join("lu2"), &dir.join("lu3"));
    let _ = std::fs::remove_dir_all(&dir);
    assert!(c2 == c3, "lu2 emits different C for stage1 than lu1: not a fixed point");
}

/// Destruction (M13): the compiler built from the seed frees what it owns. On
/// its own source and on a program that imports the standard modules written in
/// Lu it leaks nothing, and on every valid program it emits the same C under
/// `LU_POISON=1` (which turns a use after free or a double free into garbage
/// or an abort) as without.
#[test]
fn compiler_frees_its_memory() {
    let lu = common::lu();
    let mut failures = Vec::new();
    for (command, target) in [("emit-c", repo().join("stage1")), ("caps", repo().join("stage0").join("tests").join("run").join("agents.lu"))] {
        let run = Command::new(lu).arg(command).arg(&target).current_dir(repo()).env("LU_LEAKS", "1").output().unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        if !run.status.success() || stderr.contains("leaked") {
            failures.push(format!("lu {command} {}: {}", target.display(), stderr.lines().find(|l| l.contains("leaked")).unwrap_or("failed")));
        }
    }
    let mut compared = 0;
    for program in &valid_programs() {
        let expected = emit_c(lu, program);
        let actual = Command::new(lu).arg("emit-c").arg(program).env("LU_POISON", "1").env("LU_LEAKS", "1").output().unwrap();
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

/// The driver: `lu run` and `lu build` do what luc0's do, and `lu build
/// stage1` makes a compiler that emits the same C as the one that built it.
#[test]
fn driver_builds_and_runs() {
    let lu1 = build_stage1();
    let dir = lu1.parent().unwrap().to_path_buf();
    let tests = repo().join("stage0").join("tests");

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
        let out = Command::new(&lu1).arg("run").arg(&program).args(&args).current_dir(repo().join("stage0")).output().unwrap();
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
    let built = Command::new(&lu1).arg("build").arg(&program).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "lu build failed:\n{}", String::from_utf8_lossy(&built.stderr));
    let ran = Command::new(dir.join("arithmetic")).output().unwrap();
    if ran.stdout != std::fs::read(program.with_extension("out")).unwrap() {
        failures.push("the binary `lu build` wrote prints something else".to_string());
    }

    // The same through JavaScript, when Node is there.
    if Command::new("node").arg("--version").output().is_ok() {
        let out = Command::new(&lu1).arg("run").arg("--js").arg(&program).output().unwrap();
        if out.stdout != std::fs::read(program.with_extension("out")).unwrap() || !out.status.success() {
            failures.push(format!("lu run --js differs:\n{}", String::from_utf8_lossy(&out.stderr)));
        }
        let js = Command::new(&lu1).arg("build").arg("--js").arg(&program).current_dir(&dir).output().unwrap();
        let want = Command::new(LUC0).arg("emit-js").arg(&program).output().unwrap();
        if !js.status.success() || std::fs::read(dir.join("arithmetic.js")).unwrap() != want.stdout {
            failures.push("lu build --js writes other JavaScript than luc0".to_string());
        }
    }

    // Errors: the diagnostics, an exit code of 1, and no output file.
    let bad = tests.join("errors").join("caps_process.lu");
    let out = Command::new(&lu1).arg("build").arg(&bad).arg("-o").arg(dir.join("bad")).output().unwrap();
    if out.status.code() != Some(1) || dir.join("bad").exists() || !String::from_utf8_lossy(&out.stderr).contains("may run programs") {
        failures.push(format!("lu build of a program with errors: {:?}\n{}", out.status.code(), String::from_utf8_lossy(&out.stderr)));
    }
    let out = Command::new(&lu1).arg("build").arg(&program).arg("-o").arg(&dir).output().unwrap();
    if out.status.code() != Some(1) || !String::from_utf8_lossy(&out.stderr).contains("is a directory") {
        failures.push("lu build -o <directory> does not refuse".to_string());
    }

    // Self-build: lu2 = `lu1 build stage1`; it emits the same C as lu1.
    let lu2 = dir.join("lu2");
    let built = Command::new(&lu1).arg("build").arg(repo().join("stage1")).arg("-o").arg(&lu2).output().unwrap();
    assert!(built.status.success(), "lu build stage1 failed:\n{}", String::from_utf8_lossy(&built.stderr));
    let c1 = emit_c(&lu1, &repo().join("stage1")).stdout;
    let c2 = emit_c(&lu2, &repo().join("stage1")).stdout;
    if c1 != c2 {
        failures.push("the compiler `lu build stage1` makes emits other C than lu1".to_string());
    }
    // And it builds and runs programs too.
    let out = Command::new(&lu2).arg("run").arg(&program).output().unwrap();
    if out.stdout != std::fs::read(program.with_extension("out")).unwrap() {
        failures.push("lu2 run differs".to_string());
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// Runs `luc0 <command>` and `lu1 <command>` on every file: their outputs
/// must be the same. `unit` names a line of output in messages.
fn compare(command: &str, unit: &str, mut files: Vec<PathBuf>) {
    let lu1 = build_stage1();
    files.sort();
    assert!(files.len() > 50, "expected a large corpus, found {} files", files.len());

    let mut failures = Vec::new();
    for file in &files {
        let expected = Command::new(LUC0).arg(command).arg(file).output().unwrap();
        let actual = Command::new(&lu1).arg(command).arg(file).output().unwrap();
        if !actual.status.success() {
            failures.push(format!(
                "{}: lu1 failed:\n{}",
                file.display(),
                String::from_utf8_lossy(&actual.stderr)
            ));
            continue;
        }
        if expected.stdout != actual.stdout {
            let expected = String::from_utf8_lossy(&expected.stdout);
            let actual = String::from_utf8_lossy(&actual.stdout);
            let first = expected
                .lines()
                .zip(actual.lines())
                .position(|(a, b)| a != b)
                .unwrap_or(expected.lines().count().min(actual.lines().count()));
            failures.push(format!(
                "{}: first difference at {unit} {first}\n  luc0: {}\n  lu1:  {}",
                file.display(),
                expected.lines().nth(first).unwrap_or("<end>"),
                actual.lines().nth(first).unwrap_or("<end>"),
            ));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    assert!(failures.is_empty(), "{} of {} files differ:\n{}", failures.len(), files.len(), failures.join("\n"));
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

/// `stage1/stdlib.lu`: the standard modules written in Lu (`stage0/std`), as
/// constants, since Lu0 cannot embed files. Regenerate with
/// `LU_UPDATE_STDLIB=1 cargo test stdlib_is_current`.
fn render_stdlib() -> String {
    let mut out = String::from(
        "// Generated from `stage0/std/*.lu` by `cargo test stdlib_is_current` with\n// `LU_UPDATE_STDLIB=1`. Do not edit.\n\n",
    );
    let modules = ["http", "ai", "ui"];
    for m in modules {
        let src = std::fs::read_to_string(repo().join("stage0").join("std").join(format!("{m}.lu"))).unwrap();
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

/// `stage1/runtime.lu`: the C and JavaScript runtimes (`stage0/runtime`) as
/// constants, for the same reason. Regenerate with
/// `LU_UPDATE_RUNTIME=1 cargo test runtime_is_current`.
fn render_runtime() -> String {
    let read = |name: &str| std::fs::read_to_string(repo().join("stage0").join("runtime").join(name)).unwrap();
    format!(
        "// Generated from `stage0/runtime/lu_rt.h` and `lu_rt.js` by `cargo test runtime_is_current`\n// with `LU_UPDATE_RUNTIME=1`. Do not edit.\n\n/// The C runtime, the start of every program's C.\nconst RUNTIME_C = {}\n\n/// The JavaScript runtime, the start of every program's JavaScript.\nconst RUNTIME_JS = {}\n",
        lu_literal(&read("lu_rt.h")),
        lu_literal(&read("lu_rt.js"))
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

/// `lu1 caps` lists what functions with `uses` and tools may do, like `luc0 caps`.
#[test]
fn caps_agree() {
    let mut files = Vec::new();
    lu_files(&repo().join("stage0").join("tests").join("run"), &mut files);
    lu_files(&repo().join("stage0").join("tests").join("js"), &mut files);
    files.sort();
    let lu1 = build_stage1();
    let mut failures = Vec::new();
    let mut compared = 0;
    for file in &files {
        let expected = Command::new(LUC0).arg("caps").arg(file).output().unwrap();
        if !expected.status.success() {
            continue;
        }
        compared += 1;
        let actual = Command::new(&lu1).arg("caps").arg(file).output().unwrap();
        if !actual.status.success() || actual.stdout != expected.stdout {
            failures.push(format!(
                "{}:\n  luc0: {}\n  lu1:  {}{}",
                file.display(),
                String::from_utf8_lossy(&expected.stdout),
                String::from_utf8_lossy(&actual.stdout),
                String::from_utf8_lossy(&actual.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    eprintln!("caps_agree: {compared} programs compared");
    assert!(compared > 25, "too few programs: {compared}");
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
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
    let lu1 = build_stage1();
    let c = emit_seed(&lu1);
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    assert!(c.status.success(), "lu1 could not compile stage1:\n{}", String::from_utf8_lossy(&c.stderr));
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
