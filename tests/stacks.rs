//! The stacks of native programs: deep recursion in a task, the message when a
//! stack runs out, and `LU_TASK_STACK_KB`.

mod common;

use std::process::{Command, Output};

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
