//! Shared by the test suites: `lu`, the Lu compiler, built from the
//! bootstrap seed (`bootstrap/lu.c`) with the system C compiler.

#![allow(dead_code)]

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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
pub fn header(src: &str, key: &str) -> Option<String> {
    src.lines()
        .take_while(|l| l.starts_with("//"))
        .find_map(|l| l.strip_prefix(&format!("// {key}: ")).map(|s| s.trim().to_string()))
}

pub fn name(path: &Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// A program of the golden suite: a single file, or a module (a directory in
/// `tests/modules` with a `main.lu`, whose header comments apply, and an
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
}

/// Every program that runs natively: `tests/run`, then `tests/modules`, then
/// the drop-order programs of `stage1/tests/drops` (their `drop` methods
/// print, so they cannot run in the browser). With `js`, `tests/js` (the ones
/// that only run in JavaScript) are added and the drop-order programs left out.
pub fn programs(js: bool) -> Vec<Program> {
    let mut runs: Vec<Program> = cases("run")
        .into_iter()
        .map(|p| Program { id: format!("run/{}", name(&p)), header_file: p.clone(), out_file: p.with_extension("out"), path: p })
        .collect();
    if js {
        runs.extend(cases("js").into_iter().map(|p| Program {
            id: format!("js/{}", name(&p)),
            header_file: p.clone(),
            out_file: p.with_extension("out"),
            path: p,
        }));
    }
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("modules");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&modules).unwrap().map(|e| e.unwrap().path()).collect();
    dirs.sort();
    for dir in dirs {
        runs.push(Program { id: format!("modules/{}", name(&dir)), header_file: dir.join("main.lu"), out_file: dir.join("expected.out"), path: dir });
    }
    if !js {
        let drops = repo().join("stage1").join("tests").join("drops");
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
