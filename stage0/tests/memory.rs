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
//! - `tsan` (opt-in with `LU_TSAN=1`): the programs that use tasks or handles,
//!   built with ThreadSanitizer. On the Mac this was written on, even a program
//!   that only returns from `main` crashes at start-up with it (the probe says
//!   so), so it has never run here.
//! - `gmalloc` (opt-in with `LU_GMALLOC=1`, macOS): the same programs run
//!   with Guard Malloc injected, where AddressSanitizer is unusable.
//! - `drop_order`: the programs of `stage1/tests/drops` have a `drop` method
//!   that prints, so their output is the order in which values die (SPEC §6,
//!   "Drop order"). They only mean something with destruction on, so they are
//!   not part of the golden suite (which runs with it off, and in JavaScript);
//!   asan and gmalloc run them too.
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
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if started.elapsed() > std::time::Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    let _ = std::fs::remove_dir_all(&dir);
    let Some(status) = status else {
        panic!("a program built with `{flags}` hangs at start-up: the sanitizer runtime does not work with this toolchain (set LU_ASAN_FLAGS to try other flags)");
    };
    assert!(status.success(), "a program built with `{flags}` crashes at start-up ({status}): the sanitizer runtime does not work with this toolchain");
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

/// The drop-order programs: `stage1/tests/drops/*.lu`, each with an `.out`.
fn drop_programs() -> Vec<common::Program> {
    let dir = common::repo().join("stage1").join("tests").join("drops");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "lu"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no programs in {}", dir.display());
    files
        .into_iter()
        .map(|p| common::Program { id: format!("drops/{}", common::name(&p)), header_file: p.clone(), out_file: p.with_extension("out"), path: p })
        .collect()
}

/// The golden suite and the drop-order programs: for the checkers of memory
/// errors, which have no leak list.
fn all_programs() -> Vec<common::Program> {
    let mut programs = common::programs(false);
    programs.extend(drop_programs());
    programs
}

/// Runs every program of the golden suite with `configure` applied to the
/// command, a few at a time.
fn run_programs(configure: &(dyn Fn(&mut Command) + Sync)) -> Vec<Outcome> {
    run_these(common::programs(false), configure)
}

fn run_these(programs: Vec<common::Program>, configure: &(dyn Fn(&mut Command) + Sync)) -> Vec<Outcome> {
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
        c.env("LU_DROPS", "1").env("LU_LEAKS", "1").env("LU_POISON", "1");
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

/// The drop methods print, so the output is the order of destruction. These
/// programs must not leak either.
#[test]
fn drop_order() {
    let outcomes = run_these(drop_programs(), &|c| {
        c.env("LU_DROPS", "1").env("LU_POISON", "1").env("LU_LEAKS", "1");
    });
    let mut failures = failures_of(&outcomes);
    for o in &outcomes {
        if let Leak::Leaks(n) = o.leak {
            failures.push(format!("{}: leaks {n} allocations", o.id));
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
    let outcomes = run_these(all_programs(), &|c| {
        c.env("LU_DROPS", "1")
            .env("LU_CFLAGS", &flags)
            .env("ASAN_OPTIONS", "abort_on_error=1:detect_leaks=0");
    });
    let failures = failures_of(&outcomes);
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// Opt-in with `LU_TSAN=1`: the programs that use tasks, channels or handles,
/// built with ThreadSanitizer (`LU_TSAN_FLAGS` replaces the flags), which finds
/// the data races in the atomic counts and in what is destroyed on another
/// thread. Like `asan`, it fails with a clear message where the sanitizer
/// runtime does not start.
#[test]
fn tsan() {
    if !std::env::var("LU_TSAN").is_ok_and(|v| v == "1") {
        eprintln!("note: set LU_TSAN=1 to run the concurrency programs under ThreadSanitizer");
        return;
    }
    let flags = std::env::var("LU_TSAN_FLAGS").unwrap_or_else(|_| "-fsanitize=thread -g".to_string());
    check_sanitizers_start(&flags);
    let uses_tasks = |source: &str| ["spawn", "chan[", "Mutex", "Shared", "Atomic", "scope {"].iter().any(|w| source.contains(w));
    let programs: Vec<common::Program> = all_programs().into_iter().filter(|p| uses_tasks(&p.source())).collect();
    assert!(!programs.is_empty(), "no concurrency programs found");
    let outcomes = run_these(programs, &|c| {
        c.env("LU_DROPS", "1").env("LU_CFLAGS", &flags).env("TSAN_OPTIONS", "halt_on_error=1");
    });
    let failures = failures_of(&outcomes);
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// Opt-in with `LU_GMALLOC=1` (macOS): the same programs run with Guard
/// Malloc (`libgmalloc`), which puts every block next to an unmapped page, so
/// a use after free or an overflow is a crash. Where AddressSanitizer does not
/// work, this is the memory checker.
#[test]
fn gmalloc() {
    if !std::env::var("LU_GMALLOC").is_ok_and(|v| v == "1") {
        eprintln!("note: set LU_GMALLOC=1 to run the programs under Guard Malloc (macOS)");
        return;
    }
    let library = "/usr/lib/libgmalloc.dylib";
    if !cfg!(target_os = "macos") || !Path::new(library).exists() {
        eprintln!("note: LU_GMALLOC=1 needs Guard Malloc ({library}), which exists on macOS only: skipped");
        return;
    }
    // `lu run` builds the program and runs it, so the library must reach only
    // the program: it is injected by a wrapper script in place of the program.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("gmalloc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let outcomes = run_programs_injected(&dir, library);
    let failures = failures_of(&outcomes);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// Builds each program of the suite (`lu build`) and runs it with `library`
/// injected (`DYLD_INSERT_LIBRARIES`), a few at a time. The programs that
/// serve HTTP go last, one at a time: Guard Malloc makes everything slow, and
/// they wait a fixed time for their server to listen (`time.sleep(100)`) and
/// poll with timeouts, so a busy machine (other programs building and running
/// at once) can make them see a server that is not ready yet. That is the
/// harness's timing, not a memory error: alone they pass.
fn run_programs_injected(dir: &Path, library: &str) -> Vec<Outcome> {
    let (servers, others): (Vec<_>, Vec<_>) = all_programs().into_iter().enumerate().partition(|(_, p)| p.source().contains("http.serve"));
    let mut outcomes = run_injected_batch(dir, library, others, true);
    outcomes.extend(run_injected_batch(dir, library, servers, false));
    outcomes
}

fn run_injected_batch(dir: &Path, library: &str, programs: Vec<(usize, common::Program)>, parallel: bool) -> Vec<Outcome> {
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::new());
    let workers = if parallel { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).clamp(1, 4) } else { 1 };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let k = next.fetch_add(1, Ordering::SeqCst);
                let Some((i, program)) = programs.get(k) else { break };
                let exe = dir.join(format!("p{i}"));
                let built = Command::new(common::lu()).arg("build").arg(&program.path).arg("-o").arg(&exe).env("LU_DROPS", "1").output().unwrap();
                let output = if built.status.success() {
                    Command::new(&exe)
                        .args(program.args())
                        .env("LU_DROPS", "1")
                        .env("DYLD_INSERT_LIBRARIES", library)
                        .env("MALLOC_PROTECT_BEFORE", "0")
                        .output()
                        .unwrap()
                } else {
                    built
                };
                let outcome = Outcome {
                    id: program.id.clone(),
                    problems: common::problems(&program.source(), &program.expected(), &output),
                    leak: Leak::Clean,
                };
                results.lock().unwrap().insert(program.id.clone(), outcome);
            });
        }
    });
    results.into_inner().unwrap().into_values().collect()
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
        lu_buf_free(&buf);
        CHECK(lu_live_count() == 0, 11);

        lu_str text;
        lu_error err;
        CHECK(lu_fs_read_file(LU_STR("RUNTIME_H", strlen("RUNTIME_H")), &text, &err), 12);
        CHECK(lu_live_count() == 1, 13); /* the content */
        lu_str_release(text);
        CHECK(!lu_fs_read_file(LU_STR("/no/such/file", 13), &text, &err), 14);
        lu_str_release(err.message);
        CHECK(lu_live_count() == 0, 15);
        CHECK(lu_fs_exists(LU_STR("/", 1)), 16);
        CHECK(lu_live_count() == 0, 17);

        lu_str *names;
        int64_t count;
        CHECK(lu_fs_list_dir(LU_STR("/", 1), &names, &count, &err), 18);
        CHECK(lu_live_count() == count + 1, 19); /* the names and the array */
        for (int64_t i = 0; i < count; i++) lu_str_release(names[i]);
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
    if (!strcmp(mode, "strings")) {
        /* new, retain, release: one counted block per heap string */
        lu_str a = lu_str_new(5);
        memcpy((uint8_t *)a.ptr, "hello", 5);
        CHECK(a.buf && a.buf->rc == 1 && a.len == 5 && lu_live_count() == 1, 40);
        lu_str b = lu_str_retain(a);
        CHECK(b.buf == a.buf && a.buf->rc == 2 && lu_live_count() == 1, 41);
        lu_str_release(b);
        CHECK(a.buf->rc == 1 && lu_live_count() == 1, 42);
        lu_str_release(a);
        CHECK(lu_live_count() == 0, 43);

        /* immortal strings: literals, "", bool_to_str; retain and release do nothing */
        lu_str lit = LU_STR("literal", 7);
        CHECK(lit.buf == NULL, 44);
        lu_str_release(lu_str_retain(lit));
        lu_str_release(lu_bool_to_str(true));
        lu_str_release(lu_str_new(0));
        CHECK(lu_live_count() == 0, 45);

        /* producers hand out owned strings; the empty-operand fast paths share the buffer */
        lu_str n = lu_int_to_str(42);
        CHECK(n.buf && n.buf->rc == 1 && lu_str_eq(n, LU_STR("42", 2)), 46);
        lu_str c = lu_str_concat(lit, n);
        CHECK(c.buf && c.buf != n.buf && lu_str_eq(c, LU_STR("literal42", 9)), 47);
        lu_str same = lu_str_concat(n, LU_STR("", 0));
        CHECK(same.buf == n.buf && n.buf->rc == 2, 48);
        lu_str_release(same);
        lu_str again = lu_str_repeat(n, 1, 0);
        CHECK(again.buf && again.buf != n.buf && n.buf->rc == 1 && lu_str_eq(again, n), 49);
        lu_str none = lu_str_repeat(c, 0, 0);
        CHECK(none.len == 0 && c.buf->rc == 1, 50);
        lu_str_release(none);
        lu_str_release(again);
        lu_str_release(n);
        CHECK(lu_live_count() == 1, 51); /* c */

        /* a slice shares the bytes and keeps the buffer alive after the original is released */
        lu_str part = lu_str_slice(c, 3, 9, 0);
        CHECK(part.buf == c.buf && c.buf->rc == 2 && part.ptr == c.ptr + 3, 52);
        lu_str tail = lu_str_concat(part, LU_STR("  ", 2));
        lu_str padded = lu_str_concat(LU_STR("  ", 2), tail);
        lu_str_release(tail);
        CHECK(lu_live_count() == 2, 53);
        lu_str trimmed = lu_str_trim(padded);
        CHECK(trimmed.buf == padded.buf && padded.buf->rc == 2, 54);
        lu_str_release(padded);
        lu_str_release(c);
        CHECK(lu_live_count() == 2, 55); /* part keeps c's buffer; trimmed keeps padded's */
        CHECK(lu_str_eq(part, LU_STR("eral42", 6)) && lu_str_eq(trimmed, LU_STR("eral42", 6)), 56);
        lu_str_release(trimmed);
        lu_str_release(part);
        CHECK(lu_live_count() == 0, 57);

        /* a buffer handed over by lu_buf_str becomes a counted string */
        lu_buf buf = {0};
        lu_buf_cstr(&buf, "abc");
        lu_str viewed = lu_buf_view(&buf);
        CHECK(viewed.buf == NULL && viewed.len == 3, 58);
        lu_str owned = lu_buf_str(&buf);
        CHECK(owned.buf && owned.buf->rc == 1 && buf.ptr == NULL && lu_live_count() == 1, 59);
        lu_str_release(owned);
        CHECK(lu_live_count() == 0, 60);

        /* JSON: raw text is a part of the input, a decoded string is new */
        const char *json = "{\"k\": \"v\"}";
        lu_str text = lu_str_new((int64_t)strlen(json));
        memcpy((uint8_t *)text.ptr, json, strlen(json));
        lu_jp jp = lu_jp_new(text);
        lu_str raw;
        CHECK(lu_jdec_raw(&jp, &raw) && raw.buf == text.buf && text.buf->rc == 2, 61);
        lu_str_release(raw);
        lu_str_release(text);
        CHECK(lu_live_count() == 0, 62);
        return 0;
    }
    if (!strcmp(mode, "uaf")) {
        /* reads a string after its last release: garbage with LU_POISON=1 */
        lu_str s = lu_str_new(4);
        memcpy((uint8_t *)s.ptr, "live", 4);
        lu_str_release(s);
        printf("%s\n", s.ptr[0] == 0xDD && s.ptr[3] == 0xDD ? "poisoned" : "intact");
        return 0;
    }
    if (!strcmp(mode, "double")) {
        lu_str s = lu_str_new(4);
        lu_str_release(s);
        lu_str_release(s);
        return 0;
    }
    if (!strcmp(mode, "double-free")) {
        void *p = lu_alloc(8);
        lu_free(p);
        lu_free(p);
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
        command.arg(mode).env_remove("LU_POISON");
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

    // counted strings: new, retain, release, immortals, slices, buffers
    let o = run("strings", false);
    assert_eq!(o.status.code(), Some(0), "strings: {}", stderr(&o));
    let o = run("strings", true);
    assert_eq!(o.status.code(), Some(0), "strings (leaks): {}", stderr(&o));
    assert_eq!(stderr(&o), "", "strings leak nothing");

    // LU_POISON=1: a freed block is filled with 0xDD and kept, and freeing it again aborts
    let poisoned = |mode: &str| -> Output { Command::new(&exe).arg(mode).env("LU_POISON", "1").output().unwrap() };
    let o = poisoned("uaf");
    assert_eq!(String::from_utf8_lossy(&o.stdout), "poisoned\n", "{}", stderr(&o));
    let o = run("uaf", false);
    assert_eq!(o.status.code(), Some(0));
    for mode in ["double", "double-free"] {
        let o = poisoned(mode);
        assert!(!o.status.success() && o.status.code() != Some(0), "{mode} with LU_POISON=1 must abort");
        assert!(stderr(&o).contains("lu: invalid free"), "{mode}: {}", stderr(&o));
    }
    let o = run("double-free", false);
    assert!(stderr(&o).contains("lu: invalid free"), "double-free: {}", stderr(&o));
    let o = Command::new(&exe).arg("strings").env("LU_POISON", "1").env("LU_LEAKS", "1").output().unwrap();
    assert_eq!(o.status.code(), Some(0), "strings under LU_POISON: {}", stderr(&o));
    assert_eq!(stderr(&o), "", "poisoned blocks are not counted as live");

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
