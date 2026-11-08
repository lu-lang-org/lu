//! Memory tests for `lu` (milestone M13: destruction).
//!
//! - `leak_ratchet`: every program of the golden suite (`tests/run`,
//!   `tests/modules`) runs with `LU_DROPS=1 LU_LEAKS=1`. The program must
//!   behave as in `golden.rs` (same output, same exit), and the runtime says
//!   on standard error how many allocations were still alive at exit. The
//!   programs that leak are listed in `tests/leaks.txt` (one name per line,
//!   `run/x.lu` or `modules/x`, with an optional `# comment`), and the list
//!   can only shrink: a program that leaks and is not listed fails, and so
//!   does a listed one that no longer leaks (the failure says which line to
//!   delete). `LU_UPDATE_LEAKS=1` rewrites the list from the current results.
//!   A program that ends with tasks still running cannot be judged and is
//!   reported as skipped.
//! - `asan` (opt-in with `LU_ASAN=1`): the same programs built with
//!   AddressSanitizer and UndefinedBehaviorSanitizer (`LU_CFLAGS`, replaced by
//!   `LU_ASAN_FLAGS` if set), which
//!   must behave as in `golden.rs` too: it finds use-after-free and double
//!   free once values are freed. Leak detection is off (`leaks.txt` does that).
//! - `runtime_counts_allocations`: a small C program checks the allocation
//!   counter and the leak report of the runtime itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

mod common;

const ASAN_FLAGS: &str = "-fsanitize=address,undefined -fno-omit-frame-pointer -g";

/// The flags of the `asan` test: `LU_ASAN_FLAGS` replaces the default, for a
/// toolchain where some sanitizer does not work (try `-fsanitize=undefined -g`).
fn asan_flags() -> String {
    std::env::var("LU_ASAN_FLAGS").unwrap_or_else(|_| ASAN_FLAGS.to_string())
}

/// Fails with a clear message when a program built with `flags` does not even
/// start (the AddressSanitizer runtime of some toolchains hangs at start-up),
/// instead of hanging every program of the suite.
fn check_sanitizers_start(flags: &str) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("asan-probe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("probe.c");
    std::fs::write(&source, "#include <stdio.h>\nint main(void) { puts(\"ok\"); return 0; }\n").unwrap();
    let exe = dir.join("probe");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let built = Command::new(&cc).args(flags.split_whitespace()).arg("-o").arg(&exe).arg(&source).output().unwrap();
    assert!(built.status.success(), "`{cc} {flags}` cannot build a program:\n{}", String::from_utf8_lossy(&built.stderr));
    let mut child = Command::new(&exe).env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0").stdout(std::process::Stdio::null()).spawn().unwrap();
    let started = std::time::Instant::now();
    let finished = loop {
        if child.try_wait().unwrap().is_some() {
            break true;
        }
        if started.elapsed() > std::time::Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert!(finished, "a program built with `{flags}` hangs at start-up: the sanitizer runtime does not work with this toolchain (set LU_ASAN_FLAGS to try other flags)");
}

fn leaks_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("leaks.txt")
}

#[derive(Debug, PartialEq)]
enum Leak {
    /// Nothing was left alive.
    Clean,
    /// This many allocations were left alive.
    Leaks(u64),
    /// Tasks were still running at exit: not judged.
    Skipped,
}

/// What the runtime said about leaks (`lu: 3 allocations leaked`,
/// `lu: leak check skipped (1 tasks running)`); the last report counts, as
/// the compiler's own comes first.
fn leak_of(stderr: &str) -> Leak {
    let mut leak = Leak::Clean;
    for line in stderr.lines() {
        if let Some(rest) = line.strip_prefix("lu: ") {
            if rest.starts_with("leak check skipped") {
                leak = Leak::Skipped;
            } else if let Some(n) = rest.strip_suffix(" allocations leaked").and_then(|n| n.parse().ok()) {
                leak = Leak::Leaks(n);
            }
        }
    }
    leak
}

struct Outcome {
    id: String,
    problems: Vec<String>,
    leak: Leak,
}

/// Runs every program of the golden suite with `configure` applied to the
/// command, a few at a time.
fn run_programs(configure: &(dyn Fn(&mut Command) + Sync)) -> Vec<Outcome> {
    let programs = common::programs(false);
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::new());
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(program) = programs.get(i) else { break };
                let mut command = Command::new(common::lu());
                command.arg("run").arg(&program.path).args(program.args());
                configure(&mut command);
                let output = command.output().unwrap();
                let outcome = Outcome {
                    id: program.id.clone(),
                    problems: common::problems(&program.source(), &program.expected(), &output),
                    leak: leak_of(&String::from_utf8_lossy(&output.stderr)),
                };
                results.lock().unwrap().insert(program.id.clone(), outcome);
            });
        }
    });
    results.into_inner().unwrap().into_values().collect()
}

fn failures_of(outcomes: &[Outcome]) -> Vec<String> {
    outcomes.iter().filter(|o| !o.problems.is_empty()).map(|o| format!("{}:\n{}", o.id, o.problems.join("\n"))).collect()
}

/// The names in `leaks.txt`, each with the comment after it.
fn read_leaks() -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(leaks_file()).unwrap_or_default();
    let mut names = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, comment) = match line.split_once('#') {
            Some((name, comment)) => (name.trim(), comment.trim()),
            None => (line, ""),
        };
        names.insert(name.to_string(), comment.to_string());
    }
    names
}

fn write_leaks(names: &BTreeMap<String, String>) {
    let mut text = String::from(
        "# Programs of tests/run and tests/modules that leak memory at exit (see tests/memory.rs).\n\
         # The list can only shrink: when a program stops leaking, delete its line.\n\
         # One name per line, with an optional `# comment`. Rewrite with LU_UPDATE_LEAKS=1.\n",
    );
    for (name, comment) in names {
        text.push_str(name);
        if !comment.is_empty() {
            text.push_str(&format!("  # {comment}"));
        }
        text.push('\n');
    }
    std::fs::write(leaks_file(), text).unwrap();
}

#[test]
fn leak_ratchet() {
    let outcomes = run_programs(&|c| {
        c.env("LU_DROPS", "1").env("LU_LEAKS", "1");
    });
    let mut failures = failures_of(&outcomes);
    let listed = read_leaks();

    if std::env::var("LU_UPDATE_LEAKS").is_ok_and(|v| v == "1") {
        let mut names = BTreeMap::new();
        for o in outcomes.iter().filter(|o| o.leak != Leak::Clean && o.leak != Leak::Skipped) {
            names.insert(o.id.clone(), listed.get(&o.id).cloned().unwrap_or_default());
        }
        write_leaks(&names);
        eprintln!("note: wrote {} ({} of {} programs leak)", leaks_file().display(), names.len(), outcomes.len());
        assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
        return;
    }

    let skipped: Vec<&str> = outcomes.iter().filter(|o| o.leak == Leak::Skipped).map(|o| o.id.as_str()).collect();
    if !skipped.is_empty() {
        eprintln!("note: not judged, tasks still running at exit: {}", skipped.join(", "));
    }
    for o in &outcomes {
        let is_listed = listed.contains_key(&o.id);
        match &o.leak {
            Leak::Leaks(n) if !is_listed => failures.push(format!(
                "{}: leaks {n} allocations. Fix the leak, or (while M13 is under way) add `{}` to tests/leaks.txt",
                o.id, o.id
            )),
            Leak::Clean if is_listed => {
                failures.push(format!("{}: no longer leaks. Delete the line `{}` from tests/leaks.txt", o.id, o.id));
            }
            _ => {}
        }
    }
    for name in listed.keys() {
        if !outcomes.iter().any(|o| &o.id == name) {
            failures.push(format!("tests/leaks.txt lists `{name}`, which is not a program of the suite: delete the line"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn asan() {
    if !std::env::var("LU_ASAN").is_ok_and(|v| v == "1") {
        eprintln!("note: set LU_ASAN=1 to run the programs under AddressSanitizer");
        return;
    }
    let flags = asan_flags();
    check_sanitizers_start(&flags);
    let outcomes = run_programs(&|c| {
        c.env("LU_DROPS", "1")
            .env("LU_CFLAGS", &flags)
            .env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0");
    });
    let failures = failures_of(&outcomes);
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

const RUNTIME_TEST: &str = r#"
#define LU_FILES {"memory_test.c"}
#include "RUNTIME_H"

static void *sleeper(void *done) {
    lu_sleep_ms(300);
    lu_task_finish(done);
    return NULL;
}

static void *quick(void *done) {
    lu_task_finish(done);
    return NULL;
}

#define CHECK(cond, code) do { if (!(cond)) { fprintf(stderr, "check %d failed (live: %lld)\n", code, (long long)lu_live_count()); return code; } } while (0)

int main(int argc, char **argv) {
    const char *mode = argc > 1 ? argv[1] : "balance";
    if (!strcmp(mode, "balance")) {
        void *a = lu_alloc(10), *b = lu_alloc(0);
        CHECK(lu_live_count() == 2, 1);
        a = lu_realloc(a, 1000); /* the same block, moved or not */
        CHECK(lu_live_count() == 2, 2);
        memset(a, 7, 1000);
        a = lu_realloc(NULL, 5); /* a new block; the old `a` is leaked on purpose */
        CHECK(lu_live_count() == 3, 3);
        lu_free(a);
        lu_free(b);
        lu_free(NULL);
        CHECK(lu_live_count() == 1, 4);
        return 0;
    }
    if (!strcmp(mode, "runtime")) {
        /* the runtime's own temporaries are all released */
        lu_buf buf = {0};
        for (int i = 0; i < 10000; i++) lu_buf_put(&buf, "x", 1);
        CHECK(lu_live_count() == 1, 10);
        lu_free(buf.ptr);
        CHECK(lu_live_count() == 0, 11);

        lu_str text;
        lu_error err;
        CHECK(lu_fs_read_file(LU_STR("RUNTIME_H", strlen("RUNTIME_H")), &text, &err), 12);
        CHECK(lu_live_count() == 1, 13); /* the content */
        lu_free((void *)text.ptr);
        CHECK(!lu_fs_read_file(LU_STR("/no/such/file", 13), &text, &err), 14);
        lu_free((void *)err.message.ptr);
        CHECK(lu_live_count() == 0, 15);
        CHECK(lu_fs_exists(LU_STR("/", 1)), 16);
        CHECK(lu_live_count() == 0, 17);

        lu_str *names;
        int64_t count;
        CHECK(lu_fs_list_dir(LU_STR("/", 1), &names, &count, &err), 18);
        CHECK(lu_live_count() == count + 1, 19); /* the names and the array */
        for (int64_t i = 0; i < count; i++) lu_free((void *)names[i].ptr);
        lu_free(names);
        CHECK(lu_live_count() == 0, 20);

        lu_str value;
        lu_os_env(LU_STR("PATH", 4), &value);
        CHECK(lu_live_count() == 0, 21);
        CHECK(lu_path_within(LU_STR("/", 1), LU_STR("/tmp/x", 6)), 22);
        CHECK(!lu_path_within(LU_STR("/usr", 4), LU_STR("/tmp/x", 6)), 23);
        CHECK(lu_live_count() == 0, 24);

        int64_t code;
        CHECK(lu_os_run(LU_STR("true", 4), NULL, 0, &code, &err) && code == 0, 25);
        lu_str args[2] = {LU_STR("-c", 2), LU_STR("exit 3", 6)};
        CHECK(lu_os_run(LU_STR("sh", 2), args, 2, &code, &err) && code == 3, 26);
        CHECK(lu_live_count() == 0, 27);

        const char *text_json = "{\"a\": [1, \"two\", {\"b\": null}], \"c\": \"x\\u00e9\"}";
        lu_jp p = lu_jp_new(LU_STR(text_json, strlen(text_json)));
        CHECK(lu_jp_skip(&p) && lu_jp_end(&p), 28);
        CHECK(lu_live_count() == 0, 29);

        bool *done = lu_alloc(1);
        *done = false;
        lu_scope sc = {0};
        lu_task_start(quick, done);
        lu_scope_add(&sc, done);
        lu_scope_wait(&sc);
        CHECK(lu_live_count() == 1, 30); /* the task's flag: the scope and boot are released */
        lu_free(done);
        CHECK(lu_live_count() == 0, 31);
        return 0;
    }
    if (!strcmp(mode, "leak")) {
        lu_alloc(8);
        lu_alloc(8);
        return 0;
    }
    if (!strcmp(mode, "panic")) {
        lu_alloc(8);
        lu_panic("boom", 0);
    }
    if (!strcmp(mode, "exit")) {
        lu_alloc(8);
        lu_os_exit(3);
    }
    if (!strcmp(mode, "tasks")) {
        bool *done = lu_alloc(1);
        *done = false;
        lu_task_start(sleeper, done);
        return 0; /* the task is still running */
    }
    return 99;
}
"#;

#[test]
fn runtime_counts_allocations() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("memory-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let runtime = common::repo().join("stage0").join("runtime").join("lu_rt.h");
    let source = dir.join("memory_test.c");
    std::fs::write(&source, RUNTIME_TEST.replace("RUNTIME_H", &runtime.to_string_lossy())).unwrap();
    let exe = dir.join("memory_test");
    common::cc(&source, &exe);

    let run = |mode: &str, leaks: bool| -> Output {
        let mut command = Command::new(&exe);
        command.arg(mode);
        if leaks {
            command.env("LU_LEAKS", "1");
        } else {
            command.env_remove("LU_LEAKS");
        }
        command.output().unwrap()
    };
    let stderr = |o: &Output| String::from_utf8_lossy(&o.stderr).into_owned();

    // alloc, realloc and free balance the counter (one block is left on purpose).
    let o = run("balance", false);
    assert_eq!(o.status.code(), Some(0), "balance: {}", stderr(&o));
    // the runtime's temporaries are released
    let o = run("runtime", false);
    assert_eq!(o.status.code(), Some(0), "runtime: {}", stderr(&o));

    // the report: only with LU_LEAKS=1, and only after a normal end
    let o = run("leak", true);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(stderr(&o), "lu: 2 allocations leaked\n");
    assert_eq!(stderr(&run("leak", false)), "", "no report without LU_LEAKS=1");
    let o = run("balance", true);
    assert_eq!(stderr(&o), "lu: 1 allocations leaked\n");
    let o = run("panic", true);
    assert_eq!(o.status.code(), Some(101));
    assert!(!stderr(&o).contains("leaked"), "no report after a panic: {}", stderr(&o));
    let o = run("exit", true);
    assert_eq!(o.status.code(), Some(3));
    assert!(!stderr(&o).contains("leaked"), "no report after os.exit: {}", stderr(&o));
    let o = run("tasks", true);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(stderr(&o), "lu: leak check skipped (1 tasks running)\n");

    let _ = std::fs::remove_dir_all(&dir);
}
