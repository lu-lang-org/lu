//! Golden tests for luc0.
//!
//! - `tests/run/*.lu` are compiled and run. Stdout must equal the matching
//!   `.out` file. A first line `// panic: <text>` means the program must
//!   panic (exit code 101) with `<text>` on stderr.
//! - `tests/errors/*.lu` must fail to compile. The first line is
//!   `// error: <text>`, and `<text>` must appear in the compiler output.

use std::path::{Path, PathBuf};
use std::process::Command;

const LUC0: &str = env!("CARGO_BIN_EXE_luc0");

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

fn header(src: &str, key: &str) -> Option<String> {
    let first = src.lines().next()?;
    first.strip_prefix(&format!("// {key}: ")).map(|s| s.trim().to_string())
}

fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

#[test]
fn run_cases() {
    let mut failures = Vec::new();
    for path in cases("run") {
        let src = std::fs::read_to_string(&path).unwrap();
        let expected = std::fs::read_to_string(path.with_extension("out")).unwrap_or_else(|_| {
            panic!("missing {}", path.with_extension("out").display());
        });
        let output = Command::new(LUC0).arg("run").arg(&path).output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        let mut problems = Vec::new();
        if stdout != expected {
            problems.push(format!("stdout differs\n--- expected\n{expected}--- actual\n{stdout}"));
        }
        match header(&src, "panic") {
            Some(message) => {
                if output.status.code() != Some(101) {
                    problems.push(format!("expected panic exit code 101, got {:?}", output.status.code()));
                }
                if !stderr.contains(&message) {
                    problems.push(format!("stderr does not contain `{message}`:\n{stderr}"));
                }
            }
            None => {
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
        let output = Command::new(LUC0).arg("check").arg(&path).output().unwrap();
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
    let output = Command::new(LUC0).args(["check", "main.txt"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("is not a `.lu` file"));
}
