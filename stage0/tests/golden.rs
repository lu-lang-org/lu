//! Golden tests for `lu`, the compiler built from the bootstrap seed.
//!
//! - `tests/run/*.lu` are compiled and run. Stdout must equal the matching
//!   `.out` file. Leading comment lines can set expectations:
//!   - `// panic: <text>`: the program panics (exit code 101) with `<text>` on stderr.
//!   - `// exit: <code> <text>`: the program exits with `<code>` and `<text>` on stderr.
//!   - `// args: a b c`: arguments passed to the program.
//!   - `// js: no, <reason>`: the program does not run in JavaScript.
//!   Every other one is also compiled to JavaScript and run with Node (when
//!   it is installed), and must give the same results. `tests/js/*.lu` run
//!   only in JavaScript.
//! - `tests/errors/*.lu` must fail to compile. The first line is
//!   `// error: <text>`, and `<text>` must appear in the compiler output.

use std::path::{Path, PathBuf};
use std::process::Command;

mod common;

fn cases(dir: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join(dir);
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
fn header(src: &str, key: &str) -> Option<String> {
    src.lines()
        .take_while(|l| l.starts_with("//"))
        .find_map(|l| l.strip_prefix(&format!("// {key}: ")).map(|s| s.trim().to_string()))
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn run_cases() {
    run_all(false);
}

#[test]
fn run_cases_in_javascript() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("note: Node is not installed; the JavaScript cases did not run");
        return;
    }
    run_all(true);
}

fn run_all(js: bool) {
    let mut failures = Vec::new();
    // Single files, and modules: directories in `tests/modules` with a
    // `main.lu` (whose header comments apply) and an `expected.out`.
    let mut runs: Vec<(PathBuf, PathBuf, PathBuf)> =
        cases("run").into_iter().map(|p| (p.clone(), p.clone(), p.with_extension("out"))).collect();
    // `tests/js`: programs that only run in JavaScript.
    if js {
        runs.extend(cases("js").into_iter().map(|p| (p.clone(), p.clone(), p.with_extension("out"))));
    }
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("modules");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&modules).unwrap().map(|e| e.unwrap().path()).collect();
    dirs.sort();
    for dir in dirs {
        runs.push((dir.clone(), dir.join("main.lu"), dir.join("expected.out")));
    }
    for (path, header_file, out_file) in runs {
        let src = std::fs::read_to_string(&header_file).unwrap();
        if js && header(&src, "js").is_some() {
            continue;
        }
        let expected = std::fs::read_to_string(&out_file).unwrap_or_else(|_| {
            panic!("missing {}", out_file.display());
        });
        let args: Vec<String> = header(&src, "args")
            .map(|a| a.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        let mut command = Command::new(common::lu());
        command.arg("run");
        if js {
            command.arg("--js");
        }
        let output = command.arg(&path).args(&args).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let mut problems = Vec::new();
        if stdout != expected {
            problems.push(format!("stdout differs\n--- expected\n{expected}--- actual\n{stdout}"));
        }
        let expected_exit = header(&src, "exit").map(|e| {
            let (code, text) = e.split_once(' ').unwrap_or((&e, ""));
            (code.parse::<i32>().expect("exit code"), text.to_string())
        });
        match (header(&src, "panic"), expected_exit) {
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
        if !problems.is_empty() {
            failures.push(format!("{}:\n{}", name(&path), problems.join("\n")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn error_cases() {
    let mut failures = Vec::new();
    for path in cases("errors") {
        let src = std::fs::read_to_string(&path).unwrap();
        let expected = header(&src, "error").unwrap_or_else(|| panic!("{} has no `// error:` header", name(&path)));
        let output = Command::new(common::lu()).arg("check").arg(&path).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            failures.push(format!("{}: compiled, but expected error `{expected}`", name(&path)));
        } else if !stderr.contains(&expected) {
            failures.push(format!("{}: expected `{expected}`, got:\n{stderr}", name(&path)));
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
