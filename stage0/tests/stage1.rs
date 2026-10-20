//! Differential tests for stage1, the Lu compiler written in Lu: luc0
//! builds it, then both compilers must agree on every input.
//!
//! - Lexer: `lu1 lex` must print exactly the same tokens (or error) as
//!   `luc0 lex` for every `.lu` file in the repository, including stage1's
//!   own sources and the edge cases in `stage1/tests/lex`.
//! - Parser: `lu1 parse` must print the same syntax tree (or error) as
//!   `luc0 parse`, also for the cases in `stage1/tests/parse`.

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
