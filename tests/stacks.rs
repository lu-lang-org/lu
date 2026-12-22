//! The stacks of native programs: deep recursion in a task, the message when a
//! stack runs out, and `LU_TASK_STACK_KB`.

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use common::{llvm_unavailable, lu};

const DEEP: &str = "fn deep(n: int) -> int {
    if n == 0 {
        return 0
    }
    let x = deep(n - 1)
    return x + 1
}
";

fn run(name: &str, main: &str, flags: &[&str], stack_kb: Option<&str>) -> Output {
    let path = std::env::temp_dir().join(format!("lu-stacks-{name}-{}.lu", std::process::id()));
    std::fs::write(&path, format!("{DEEP}\nfn main() {{\n{main}}}\n")).unwrap();
    let mut command = Command::new(lu());
    command.arg("run").args(flags).arg(&path).env_remove("LU_TASK_STACK_KB");
    if let Some(kb) = stack_kb {
        command.env("LU_TASK_STACK_KB", kb);
    }
    command.output().unwrap()
}

/// Builds a program with `cc` flags of its own.
fn build(name: &str, source: &str, cflags: &str) -> PathBuf {
    let dir = std::env::temp_dir();
    let path = dir.join(format!("lu-stacks-{name}-{}.lu", std::process::id()));
    std::fs::write(&path, source).unwrap();
    let binary = path.with_extension("bin");
    let out = Command::new(lu()).arg("build").arg(&path).arg("-o").arg(&binary).env("LU_CFLAGS", cflags).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    binary
}

/// The fault handler is for stack overflows: a signal that another process sends
/// ends the program the first time.
#[test]
fn a_sent_fault_signal_is_not_swallowed() {
    let binary = build("sent", "import \"std/time\"\n\nfn main() {\n    print(\"up\")\n    time.sleep(20000)\n}\n", "");
    for signal in [libc_signal("SEGV"), libc_signal("BUS")] {
        let mut child = Command::new(&binary).env("LU_LINE_BUFFERED", "1").stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let kill = Command::new("kill").arg(format!("-{}", signal.0)).arg(child.id().to_string()).status().unwrap();
        assert!(kill.success());
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(signal.1), "{}: {status:?}", signal.0);
    }
}

fn libc_signal(name: &'static str) -> (&'static str, i32) {
    let number = match name {
        "SEGV" => 11,
        _ if cfg!(target_os = "macos") => 10,
        _ => 7,
    };
    (name, number)
}

/// Idle threads of the pool end while a sanitizer watches their signal stacks.
#[test]
fn pool_threads_end_cleanly_under_the_address_sanitizer() {
    let source = "import \"std/time\"\n\nfn main() {\n    scope {\n        for i in 0..300 {\n            spawn {\n                time.sleep(200)\n            }\n        }\n    }\n    time.sleep(600)\n    print(\"ok\")\n}\n";
    let binary = build("asan", source, "-fsanitize=address");
    let out = Command::new(binary).output().unwrap();
    assert!(out.status.success() && out.stdout == b"ok\n", "{}", String::from_utf8_lossy(&out.stderr).lines().take(5).collect::<Vec<_>>().join("\n"));
}

#[test]
fn deep_tasks_and_stack_overflow() {
    let mut backends: Vec<(&str, &[&str])> = vec![("c", &[])];
    if llvm_unavailable().is_none() {
        backends.push(("llvm", &["--llvm"]));
    }
    for (backend, flags) in backends {
        let task = "    let t = spawn {\n        return deep(400000)\n    }\n    print(t.wait())\n";
        let out = run(&format!("deep-{backend}"), task, flags, None);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "400000\n", "{backend}: {}", String::from_utf8_lossy(&out.stderr));

        let cases = [
            ("main", "    print(\"before\")\n    print(deep(100000000))\n"),
            ("task", "    print(\"before\")\n    let t = spawn {\n        return deep(100000000)\n    }\n    print(t.wait())\n"),
        ];
        for (place, main) in cases {
            let out = run(&format!("{place}-{backend}"), main, flags, None);
            assert_eq!(out.status.code(), Some(101), "{backend} {place}: {out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stderr), "panic: stack overflow\n", "{backend} {place}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n", "{backend} {place}");
        }

        for bad in ["12", "8m", "999999"] {
            let out = run(&format!("bad-{backend}"), task, flags, Some(bad));
            assert_eq!(out.status.code(), Some(101), "{backend} {bad}: {out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("LU_TASK_STACK_KB must be"), "{backend} {bad}: {out:?}");
        }
    }
}
