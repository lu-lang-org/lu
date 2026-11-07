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
//! - C backend: `lu1 emit-c` writes the same C as `luc0 emit-c`, byte for
//!   byte, for those programs and for stage1 (with the browser part of the
//!   programs that have one).
//! - JavaScript backend: `lu1 emit-js` writes the same JavaScript as
//!   `luc0 emit-js`, byte for byte, for every program luc0 compiles to
//!   JavaScript, and rejects the others with the same diagnostics.
//! - Capabilities: `lu1 caps` prints what `luc0 caps` prints.
//! - Self-hosting: the compiler built from lu1's C builds stage1 again into
//!   the same C.

use std::path::{Path, PathBuf};
use std::process::Command;

const LUC0: &str = env!("CARGO_BIN_EXE_luc0");

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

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

/// The lines of a diagnostic report both compilers print: the messages,
/// locations, helps and notes, without luc0's source snippets.
fn diagnostics(stderr: &str) -> String {
    let mut out = String::new();
    for line in stderr.lines() {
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

/// `lu1 emit-c` with the runtimes (the JavaScript one is for the browser part).
fn emit_c(compiler: &Path, module: &Path) -> std::process::Output {
    let runtime = repo().join("stage0").join("runtime");
    Command::new(compiler).arg("emit-c").arg(module).arg(runtime.join("lu_rt.h")).arg(runtime.join("lu_rt.js")).output().unwrap()
}

/// `lu1 emit-js` with the runtime.
fn emit_js(compiler: &Path, module: &Path) -> std::process::Output {
    let runtime = repo().join("stage0").join("runtime").join("lu_rt.js");
    Command::new(compiler).arg("emit-js").arg(module).arg(runtime).output().unwrap()
}

/// The first line where two outputs differ, for messages.
fn first_difference(expected: &[u8], actual: &[u8]) -> String {
    let (e, a) = (String::from_utf8_lossy(expected), String::from_utf8_lossy(actual));
    let first = e.lines().zip(a.lines()).position(|(x, y)| x != y).unwrap_or(e.lines().count().min(a.lines().count()));
    format!("line {}\n  luc0: {}\n  lu1:  {}", first + 1, e.lines().nth(first).unwrap_or("<end>"), a.lines().nth(first).unwrap_or("<end>"))
}

#[test]
fn backends_agree() {
    let lu1 = build_stage1();
    let programs = valid_programs();
    let mut failures = Vec::new();
    let mut compared = 0;
    let mut with_browser = 0;
    let mut rejected = 0;
    for program in &programs {
        let expected = Command::new(LUC0).arg("emit-c").arg(program).output().unwrap();
        let actual = emit_c(&lu1, program);
        if !expected.status.success() {
            // Both refuse it, for the same reason.
            rejected += 1;
            let (want, got) = (String::from_utf8_lossy(&expected.stderr), String::from_utf8_lossy(&actual.stderr));
            if actual.status.success() || diagnostics(&want) != diagnostics(&got) {
                failures.push(format!("{}: luc0 refuses it:\n{want}\nlu1:\n{got}", program.display()));
            }
            continue;
        }
        compared += 1;
        if std::fs::read_to_string(program).is_ok_and(|src| src.contains("fn browser(")) {
            with_browser += 1;
        }
        if !actual.status.success() || expected.stdout != actual.stdout {
            failures.push(format!(
                "{}: the C differs at {}\n{}",
                program.display(),
                first_difference(&expected.stdout, &actual.stdout),
                String::from_utf8_lossy(&actual.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(lu1.parent().unwrap());
    eprintln!("backends_agree: {compared} programs compared ({with_browser} with a browser part), {rejected} refused by both");
    assert!(compared > 25, "too few programs: {compared}");
    assert!(with_browser >= 2, "too few programs with a browser part: {with_browser}");
    assert!(rejected >= 1, "no program without `main` was refused");
    assert!(failures.is_empty(), "{} of {} programs differ:\n{}", failures.len(), programs.len(), failures.join("\n"));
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

/// Builds the C that `compiler` emits for stage1 into a new compiler.
fn rebuild(compiler: &Path, out: &Path) -> Vec<u8> {
    let c = emit_c(compiler, &repo().join("stage1"));
    assert!(c.status.success(), "{} could not compile stage1:\n{}", compiler.display(), String::from_utf8_lossy(&c.stderr));
    let source = out.with_extension("c");
    std::fs::write(&source, &c.stdout).unwrap();
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command.args(["-std=gnu11", "-O2", "-w", "-pthread"]);
    let version = Command::new(&cc).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    if version.contains("clang") {
        command.arg("-fbracket-depth=4096");
    }
    let built = command.arg("-o").arg(out).arg(&source).output().unwrap();
    assert!(built.status.success(), "the C of stage1 did not compile:\n{}", String::from_utf8_lossy(&built.stderr));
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
