//! Pages, run by Node against a small DOM (`tests/fullstack/harness.js`).
//!
//! - Programs with both sides: the server of `tests/fullstack/app.lu` (and
//!   of `examples/agent_ui.lu`) is built natively and started, and the page
//!   it serves (its `fn browser()`, compiled to JavaScript) follows the
//!   steps in `tests/fullstack`. What the steps print must equal the
//!   matching `.out` file.
//! - `tests/dom/*.lu`: pages alone, compiled with `--js`, each following its
//!   `.steps` file; what they print must equal its `.out` file.

use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const LUC0: &str = env!("CARGO_BIN_EXE_luc0");

/// The server, stopped when the test ends (also when it fails).
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn has_node() -> bool {
    if Command::new("node").arg("--version").output().is_ok() {
        return true;
    }
    eprintln!("note: Node is not installed; the page tests did not run");
    false
}

#[test]
fn pages() {
    if !has_node() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let work = std::env::temp_dir().join(format!("luc0-dom-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let mut cases: Vec<_> = std::fs::read_dir(root.join("dom"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "lu"))
        .collect();
    cases.sort();
    let mut failures = Vec::new();
    for case in cases {
        let script = work.join(case.with_extension("js").file_name().unwrap());
        let build = Command::new(LUC0).args(["build", "--js"]).arg(&case).arg("-o").arg(&script).output().unwrap();
        let name = case.file_name().unwrap().to_string_lossy().into_owned();
        if !build.status.success() {
            failures.push(format!("{name}: build failed:\n{}", String::from_utf8_lossy(&build.stderr)));
            continue;
        }
        let out = Command::new("node")
            .arg(root.join("fullstack").join("harness.js"))
            .arg(&script)
            .arg(case.with_extension("steps"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let expected = std::fs::read_to_string(case.with_extension("out")).unwrap();
        if !out.status.success() || stdout != expected {
            failures.push(format!(
                "{name}:\n--- expected\n{expected}--- actual\n{stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&work);
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn page_and_server() {
    serve_and_browse("tests/fullstack/app.lu", "127.0.0.1:18960", "steps.txt", "expected.out");
}

#[test]
fn agent_with_approvals() {
    serve_and_browse("../examples/agent_ui.lu", "127.0.0.1:18961", "agent_ui.steps", "agent_ui.out");
}

/// Builds and starts the program at `program` (relative to stage0), which
/// listens on `addr`, and runs its page with `steps`, comparing with `expected`.
fn serve_and_browse(program: &str, addr: &str, steps: &str, expected: &str) {
    if !has_node() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = root.join("tests").join("fullstack");
    let work = std::env::temp_dir().join(format!("luc0-fullstack-{}-{}", std::process::id(), addr.replace([':', '.'], "-")));
    std::fs::create_dir_all(&work).unwrap();
    let exe = work.join("app");
    let build = Command::new(LUC0).arg("build").arg(root.join(program)).arg("-o").arg(&exe).output().unwrap();
    assert!(build.status.success(), "build failed:\n{}", String::from_utf8_lossy(&build.stderr));

    let _server = Server(Command::new(&exe).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let mut listening = false;
    for _ in 0..200 {
        if TcpStream::connect(addr).is_ok() {
            listening = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(listening, "the server did not start listening on {addr}");

    let out = Command::new("node")
        .arg(dir.join("harness.js"))
        .arg(format!("http://{addr}"))
        .arg(dir.join(steps))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&work);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "the page failed:\n{}{stdout}", String::from_utf8_lossy(&out.stderr));
    let expected = std::fs::read_to_string(dir.join(expected)).unwrap();
    assert_eq!(stdout, expected);
}
