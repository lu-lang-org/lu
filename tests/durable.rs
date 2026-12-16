//! Durable runs (M16, SPEC §10 "Durable runs"): a run that stops and is
//! opened again must end as if it had not stopped. Stopping needs a process
//! that dies, so each case of `tests/durable/*.lu` runs as several processes,
//! one after the other, in one fresh directory (their current directory, where
//! the program keeps its journals).
//!
//! The leading comment lines of a case describe the processes. Run numbers
//! start at 1, and `<run>` is one of them:
//!
//! - `// run: <args>`: one process, with these arguments (`os.args()`). Repeat
//!   the line for the next one. There is at least one.
//! - `// crash: <run> <after|before> <kind> <id>`: the process stops at a crash
//!   point (`durable.crash_point`) for that record: the runtime, told by
//!   `LU_DURABLE_CRASH`, flushes standard output and exits with status 137
//!   right `after` (or `before`) the program writes the record `<kind>` with
//!   the id `<id>` to its journal. (As WebAssembly the status is 125:
//!   wasmtime refuses 126 and above.)
//! - `// kill: <run> <line>`: the harness reads the process's standard output
//!   until a line equals `<line>`, then kills it (SIGKILL). The output kept is
//!   up to that line.
//! - `// hold: <run> <line>`: the same wait, but the process is left running
//!   (it keeps its locks) while the next run goes, and killed when that one has
//!   ended. For two processes at the same time.
//! - `// exit: <run> <code>`: the exit status the process must have. The
//!   default is 0, 137 after a `crash`, and death by SIGKILL after a `kill`.
//! - `// stderr: <run> <text>`: its standard error must contain `<text>`.
//! - `// filesize: <run> <blocks>`: the process may write files of at most that
//!   many 512-byte blocks (`ulimit -f`), and a write past it fails (EFBIG).
//! - `// wasm: no, <reason>`: the case does not run in WebAssembly. (JavaScript
//!   never runs them: a program in a browser has no files and no processes.)
//!
//! `tests/durable/<case>.out` holds what each process printed, each under the
//! header `== run <n>`. A process that is killed or held is read only up to its
//! line. Standard output of every process is line-buffered (`LU_LINE_BUFFERED`),
//! so a line is there when the program has printed it.
//!
//! Each case runs natively and as WebAssembly (the crash hook works in both).
//! `LU_UPDATE_DURABLE=1` rewrites the `.out` files from the native run.
//!
//! The first tests (`harness_*`) check the harness itself, with programs that
//! do nothing durable.

use std::io::{BufRead, BufReader, Read};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod common;

/// How long one process may take before the harness gives up on it.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// One process of a case.
#[derive(Debug, Default, Clone, PartialEq)]
struct Run {
    args: Vec<String>,
    /// `<after|before> <kind> <id>`, the value of `LU_DURABLE_CRASH`.
    crash: Option<String>,
    kill: Option<String>,
    hold: Option<String>,
    exit: Option<i32>,
    stderr: Vec<String>,
    /// The largest file the process may write, in blocks of 512 bytes
    /// (`ulimit -f`), with SIGXFSZ ignored so a write past it fails with EFBIG.
    file_limit: Option<u32>,
}

impl Run {
    /// The exit status the process must have: `Some(code)`, or `None` for
    /// death by SIGKILL.
    fn expected_exit(&self, target: Target) -> Option<i32> {
        if self.kill.is_some() {
            return None;
        }
        // Where a crash point stops the process: 137, as a killed process
        // ends. wasmtime refuses an exit status of 126 or more, so a
        // WebAssembly program stops with 125.
        let crashed = if target == Target::Wasm { 125 } else { 137 };
        Some(self.exit.unwrap_or(if self.crash.is_some() { crashed } else { 0 }))
    }
}

/// The processes of a case, from its header comments.
fn parse_plan(src: &str) -> Result<Vec<Run>, String> {
    let lines: Vec<(String, String)> = src
        .lines()
        .take_while(|l| l.starts_with("//"))
        .filter_map(|l| {
            let (key, value) = l.trim_start_matches('/').trim().split_once(':')?;
            Some((key.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    // The processes first, so a header can come before the `run` it is about.
    let mut runs: Vec<Run> = lines
        .iter()
        .filter(|(key, _)| key == "run")
        .map(|(_, value)| Run { args: value.split_whitespace().map(str::to_string).collect(), ..Run::default() })
        .collect();
    if runs.is_empty() {
        return Err("no `// run:` line".to_string());
    }
    for (key, value) in &lines {
        if !["crash", "kill", "hold", "exit", "stderr", "filesize"].contains(&key.as_str()) {
            continue;
        }
        let (number, rest) = value.split_once(' ').unwrap_or((value.as_str(), ""));
        let n: usize = number.parse().map_err(|_| format!("`// {key}: {value}`: `{number}` is not a run number"))?;
        if n == 0 || n > runs.len() {
            return Err(format!("`// {key}: {value}`: there is no run {n} (there are {})", runs.len()));
        }
        let run = &mut runs[n - 1];
        let rest = rest.trim();
        match key.as_str() {
            "crash" => {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if parts.len() != 3 || !["after", "before"].contains(&parts[0]) {
                    return Err(format!("`// crash: {value}`: expected `<run> <after|before> <kind> <id>`"));
                }
                run.crash = Some(parts.join(" "));
            }
            "kill" | "hold" => {
                if rest.is_empty() {
                    return Err(format!("`// {key}: {value}`: expected `<run> <line>`"));
                }
                if key == "kill" { run.kill = Some(rest.to_string()) } else { run.hold = Some(rest.to_string()) }
            }
            "filesize" => {
                run.file_limit = Some(rest.parse().map_err(|_| format!("`// filesize: {value}`: expected `<run> <blocks>`"))?);
            }
            "exit" => {
                run.exit = Some(rest.parse().map_err(|_| format!("`// exit: {value}`: expected `<run> <code>`"))?);
            }
            _ => run.stderr.push(rest.to_string()),
        }
    }
    for (i, run) in runs.iter().enumerate() {
        let ways_to_stop = [run.crash.is_some(), run.kill.is_some(), run.hold.is_some()].iter().filter(|b| **b).count();
        if ways_to_stop > 1 {
            return Err(format!("run {} has more than one of `crash`, `kill` and `hold`", i + 1));
        }
    }
    Ok(runs)
}

/// A process the harness started: its output as lines, as they arrive.
struct Process {
    child: Child,
    lines: Receiver<Option<String>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl Process {
    fn start(command: &[String], cwd: &Path, run: &Run) -> Result<Process, String> {
        let mut cmd;
        if let Some(blocks) = run.file_limit {
            // The shell sets the limit, then becomes the program.
            cmd = Command::new("/bin/sh");
            cmd.args(["-c", "trap '' XFSZ; ulimit -f \"$0\"; exec \"$@\"", &blocks.to_string()]).args(command);
        } else {
            cmd = Command::new(&command[0]);
            cmd.args(&command[1..]);
        }
        cmd.args(&run.args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.env("LU_LINE_BUFFERED", "1");
        cmd.env_remove("LU_DURABLE_CRASH");
        if let Some(crash) = &run.crash {
            cmd.env("LU_DURABLE_CRASH", crash);
        }
        let mut child = cmd.spawn().map_err(|e| format!("cannot start `{}`: {e}", command[0]))?;
        let stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let out_reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(Some(line)).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(None);
        });
        let collected = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&collected);
        let err_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            sink.lock().unwrap().extend_from_slice(&buf);
        });
        Ok(Process { child, lines: rx, stderr: collected, readers: vec![out_reader, err_reader] })
    }

    /// Reads lines until one equals `wanted` (kept, with the ones before it),
    /// or the output ends.
    fn read_until(&mut self, wanted: &str, deadline: Instant) -> Result<String, String> {
        let mut seen = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(Some(line)) => {
                    seen.push_str(&line);
                    if line.trim_end_matches('\n') == wanted {
                        return Ok(seen);
                    }
                }
                Ok(None) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("the process ended without printing the line `{wanted}`; it printed:\n{seen}{}", self.stderr_text()));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("no line `{wanted}` within {RUN_TIMEOUT:?}; the process printed:\n{seen}"));
                }
            }
        }
    }

    /// Reads all the output, and waits for the process to end.
    fn finish(&mut self, deadline: Instant) -> Result<(String, ExitStatus), String> {
        let mut out = String::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(Some(line)) => out.push_str(&line),
                Ok(None) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    self.kill();
                    return Err(format!("the process did not end within {RUN_TIMEOUT:?}; it printed:\n{out}"));
                }
            }
        }
        loop {
            match self.child.try_wait().map_err(|e| e.to_string())? {
                Some(status) => {
                    self.join();
                    return Ok((out, status));
                }
                None if Instant::now() > deadline => {
                    self.kill();
                    return Err(format!("the process closed its output but did not end within {RUN_TIMEOUT:?}"));
                }
                None => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    fn kill(&mut self) -> ExitStatus {
        let _ = self.child.kill();
        let status = self.child.wait().unwrap();
        self.join();
        status
    }

    fn join(&mut self) {
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }

    fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr.lock().unwrap()).into_owned()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // A process left over by a failure must not outlive the test.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Native,
    /// The native program built through the LLVM backend (`lu build --llvm`).
    Llvm,
    Wasm,
}

impl Target {
    fn name(self) -> &'static str {
        match self {
            Target::Native => "native",
            Target::Llvm => "llvm",
            Target::Wasm => "wasm",
        }
    }
}

/// Builds `case` for the target, and gives the command that starts it.
fn build(target: Target, case: &Path, bin: &Path) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(bin).unwrap();
    if target != Target::Wasm {
        let exe = bin.join("program");
        let mut command = Command::new(common::lu());
        command.arg("build");
        if target == Target::Llvm {
            command.arg("--llvm");
        }
        let out = command.arg(case).arg("-o").arg(&exe).output().unwrap();
        if !out.status.success() {
            return Err(format!("`lu build{}` failed:\n{}", if target == Target::Llvm { " --llvm" } else { "" }, String::from_utf8_lossy(&out.stderr)));
        }
        return Ok(vec![exe.to_string_lossy().into_owned()]);
    }
    let module = bin.join("program.wasm");
    let out = Command::new(common::lu()).args(["build", "--wasm"]).arg(case).arg("-o").arg(&module).output().unwrap();
    if !out.status.success() {
        return Err(format!("`lu build --wasm` failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    let module = module.to_string_lossy().into_owned();
    // The environment is handed to the program: the crash hook reads it.
    if common::wasm_runners().first() == Some(&"wasmtime") {
        let args = ["wasmtime", "run", "-S", "inherit-env", "-W", "max-wasm-stack=67108864", "--dir", ".", module.as_str()];
        return Ok(args.iter().map(|s| s.to_string()).collect());
    }
    let script = common::repo().join("runtime").join("lu_wasi.js").to_string_lossy().into_owned();
    Ok(["node", "--no-warnings", script.as_str(), module.as_str()].iter().map(|s| s.to_string()).collect())
}

/// What a case printed, as the `.out` file writes it, and what went wrong.
struct Outcome {
    output: String,
    problems: Vec<String>,
}

/// Runs the processes of one case in `cwd`, one after the other.
fn run_case(command: &[String], plan: &[Run], cwd: &Path, target: Target) -> Outcome {
    let mut output = String::new();
    let mut problems = Vec::new();
    let mut held: Option<Process> = None;
    for (i, run) in plan.iter().enumerate() {
        let n = i + 1;
        output.push_str(&format!("== run {n}\n"));
        let deadline = Instant::now() + RUN_TIMEOUT;
        let mut process = match Process::start(command, cwd, run) {
            Ok(p) => p,
            Err(e) => {
                problems.push(format!("run {n}: {e}"));
                break;
            }
        };
        if let Some(line) = run.kill.as_ref().or(run.hold.as_ref()) {
            match process.read_until(line, deadline) {
                Ok(seen) => output.push_str(&seen),
                Err(e) => {
                    problems.push(format!("run {n}: {e}"));
                    break;
                }
            }
            if run.kill.is_some() {
                let status = process.kill();
                if status.signal() != Some(9) {
                    problems.push(format!("run {n}: expected the process to die of SIGKILL, got {status:?}"));
                }
            } else {
                // Left running; the run after it ends first.
                if let Some(mut earlier) = held.replace(process) {
                    earlier.kill();
                }
                continue;
            }
        } else {
            match process.finish(deadline) {
                Ok((out, status)) => {
                    output.push_str(&out);
                    let stderr = process.stderr_text();
                    if status.code() != run.expected_exit(target) {
                        problems.push(format!("run {n}: expected exit status {:?}, got {status:?}\n{stderr}", run.expected_exit(target)));
                    }
                    for text in &run.stderr {
                        if !stderr.contains(text.as_str()) {
                            problems.push(format!("run {n}: standard error does not contain `{text}`:\n{stderr}"));
                        }
                    }
                }
                Err(e) => {
                    problems.push(format!("run {n}: {e}"));
                    break;
                }
            }
        }
        // The process held by an earlier run ends with the run beside it.
        if let Some(mut earlier) = held.take() {
            earlier.kill();
        }
    }
    if let Some(mut last) = held.take() {
        last.kill();
    }
    Outcome { output, problems }
}

fn run_cases(target: Target) {
    let mut failures = Vec::new();
    let mut ran = 0;
    let update = std::env::var("LU_UPDATE_DURABLE").is_ok();
    for case in common::cases("durable") {
        let name = common::name(&case);
        let src = std::fs::read_to_string(&case).unwrap();
        if target == Target::Wasm && common::header(&src, "wasm").is_some() {
            continue;
        }
        let plan = match parse_plan(&src) {
            Ok(plan) => plan,
            Err(e) => {
                failures.push(format!("{name}: {e}"));
                continue;
            }
        };
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("durable-{}-{}-{}", std::process::id(), target.name(), name));
        let _ = std::fs::remove_dir_all(&root);
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let command = match build(target, &case, &root.join("bin")) {
            Ok(command) => command,
            Err(e) => {
                if target == Target::Wasm {
                    if let Some(why) = common::wasm_toolchain_missing(&e) {
                        common::wasm_skip(&why, "the WebAssembly durable cases");
                        let _ = std::fs::remove_dir_all(&root);
                        return;
                    }
                }
                failures.push(format!("{name}: {e}"));
                let _ = std::fs::remove_dir_all(&root);
                continue;
            }
        };
        let outcome = run_case(&command, &plan, &cwd, target);
        let _ = std::fs::remove_dir_all(&root);
        ran += 1;
        let out_file = case.with_extension("out");
        if update && target == Target::Native {
            std::fs::write(&out_file, &outcome.output).unwrap();
        }
        let expected = std::fs::read_to_string(&out_file).unwrap_or_else(|_| panic!("missing {}", out_file.display()));
        let mut problems = outcome.problems;
        if outcome.output != expected {
            problems.push(format!("what the processes printed differs\n--- expected\n{expected}--- actual\n{}", outcome.output));
        }
        if !problems.is_empty() {
            failures.push(format!("{name} ({}):\n{}", target.name(), problems.join("\n")));
        }
    }
    assert!(ran > 0 || !failures.is_empty(), "no durable cases ran");
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn durable_cases() {
    run_cases(Target::Native);
}

/// The same cases through the LLVM backend: a run killed or stopped at a crash
/// point must recover the same way.
#[test]
fn durable_cases_in_llvm() {
    if let Some(why) = common::llvm_unavailable() {
        eprintln!("skipping the LLVM durable cases: {why}");
        return;
    }
    run_cases(Target::Llvm);
}

#[test]
fn durable_cases_in_wasm() {
    if common::wasm_runners().is_empty() {
        common::wasm_skip("neither wasmtime nor Node is installed", "the WebAssembly durable cases");
        return;
    }
    run_cases(Target::Wasm);
}

// ------------------------------------------------ the harness, on its own

#[test]
fn harness_reads_a_plan() {
    let plan = parse_plan(
        "// run: first second\n// run:\n// run: third\n// crash: 2 after result order-77:bill:call-1\n// kill: 1 ready now\n// exit: 3 7\n// stderr: 3 boom\n// stderr: 3 and more\nfn main() {}\n",
    )
    .unwrap();
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[0].args, vec!["first", "second"]);
    assert_eq!(plan[0].kill.as_deref(), Some("ready now"));
    assert_eq!(plan[0].expected_exit(Target::Native), None);
    assert!(plan[1].args.is_empty());
    assert_eq!(plan[1].crash.as_deref(), Some("after result order-77:bill:call-1"));
    assert_eq!(plan[1].expected_exit(Target::Native), Some(137));
    assert_eq!(plan[1].expected_exit(Target::Wasm), Some(125));
    assert_eq!(plan[2].expected_exit(Target::Native), Some(7));
    assert_eq!(plan[2].stderr, vec!["boom", "and more"]);
}

#[test]
fn harness_a_plan_comes_in_any_order() {
    // The headers about a run can come before the line that starts it.
    let plan = parse_plan("// exit: 2 3\n// run: a\n// run: b\n").unwrap();
    assert_eq!(plan[0].expected_exit(Target::Native), Some(0));
    assert_eq!(plan[1].expected_exit(Target::Native), Some(3));
}

#[test]
fn harness_reads_a_file_size_limit() {
    let plan = parse_plan("// run: a\n// filesize: 1 2\n").unwrap();
    assert_eq!(plan[0].file_limit, Some(2));
    let bad = parse_plan("// run: a\n// filesize: 1 big\n").unwrap_err();
    assert!(bad.contains("expected `<run> <blocks>`"), "{bad}");
}

#[test]
fn harness_refuses_a_bad_plan() {
    let no_runs = parse_plan("// exit: 1 0\n").unwrap_err();
    assert!(no_runs.contains("no `// run:` line"), "{no_runs}");
    let missing = parse_plan("// run: a\n// kill: 2 ready\n").unwrap_err();
    assert!(missing.contains("there is no run 2"), "{missing}");
    let zero = parse_plan("// run: a\n// exit: 0 1\n").unwrap_err();
    assert!(zero.contains("there is no run 0"), "{zero}");
    let word = parse_plan("// run: a\n// exit: first 1\n").unwrap_err();
    assert!(word.contains("is not a run number"), "{word}");
    let when = parse_plan("// run: a\n// crash: 1 during result x\n").unwrap_err();
    assert!(when.contains("expected `<run> <after|before> <kind> <id>`"), "{when}");
    let line = parse_plan("// run: a\n// kill: 1\n").unwrap_err();
    assert!(line.contains("expected `<run> <line>`"), "{line}");
    let code = parse_plan("// run: a\n// exit: 1 many\n").unwrap_err();
    assert!(code.contains("expected `<run> <code>`"), "{code}");
    let both = parse_plan("// run: a\n// kill: 1 x\n// crash: 1 after result y\n").unwrap_err();
    assert!(both.contains("more than one"), "{both}");
}

#[test]
fn harness_stops_reading_a_plan_after_the_comments() {
    // A `// run:` in the program, below the header, is not a header.
    let plan = parse_plan("// run: a\nfn main() {\n    // run: b\n}\n").unwrap();
    assert_eq!(plan.len(), 1);
}

#[test]
fn harness_reports_a_run_that_never_prints_its_line() {
    // `true` ends without printing anything, so the line never comes.
    let plan = vec![Run { kill: Some("never".to_string()), ..Run::default() }];
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("durable-selftest-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let outcome = run_case(&["true".to_string()], &plan, &dir, Target::Native);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(outcome.problems.len(), 1, "{:?}", outcome.problems);
    assert!(outcome.problems[0].contains("ended without printing the line `never`"), "{:?}", outcome.problems);
}

#[test]
fn harness_reports_a_wrong_exit_status() {
    let plan = vec![Run { exit: Some(5), ..Run::default() }];
    let dir: PathBuf = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("durable-selftest-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let outcome = run_case(&["true".to_string()], &plan, &dir, Target::Native);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(outcome.problems.len(), 1, "{:?}", outcome.problems);
    assert!(outcome.problems[0].contains("expected exit status Some(5)"), "{:?}", outcome.problems);
    assert_eq!(outcome.output, "== run 1\n");
}
