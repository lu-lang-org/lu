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
//!   only in JavaScript. The programs of `stage1/tests/drops` (their `drop`
//!   methods print, so their output is the order in which values die) run
//!   natively only.
//! - `tests/errors/*.lu` must fail to compile. The first line is
//!   `// error: <text>`, and `<text>` must appear in the compiler output.

use std::process::Command;

mod common;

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
    for program in common::programs(js) {
        let src = program.source();
        if js && common::header(&src, "js").is_some() {
            continue;
        }
        let mut command = Command::new(common::lu());
        command.arg("run");
        if js {
            command.arg("--js");
        }
        let output = command.arg(&program.path).args(program.args()).output().unwrap();
        let problems = common::problems(&src, &program.expected(), &output);
        if !problems.is_empty() {
            failures.push(format!("{}:\n{}", program.id, problems.join("\n")));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn error_cases() {
    let mut failures = Vec::new();
    for path in common::cases("errors") {
        let src = std::fs::read_to_string(&path).unwrap();
        let expected = common::header(&src, "error").unwrap_or_else(|| panic!("{} has no `// error:` header", common::name(&path)));
        let output = Command::new(common::lu()).arg("check").arg(&path).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            failures.push(format!("{}: compiled, but expected error `{expected}`", common::name(&path)));
        } else if !stderr.contains(&expected) {
            failures.push(format!("{}: expected `{expected}`, got:\n{stderr}", common::name(&path)));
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
