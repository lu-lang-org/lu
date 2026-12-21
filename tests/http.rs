//! `http.fetch` against a localhost server that answers with raw bytes:
//! replies that are cut short or not HTTP, the framing of bodies, the time
//! limit of the exchange, and `fake.http`.

mod common;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use common::lu;

/// The reply to a path, as it goes on the wire.
fn reply(path: &str) -> Vec<u8> {
    let ok = "HTTP/1.1 200 OK\r\n";
    let chunked = "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n";
    let text = match path {
        "/no-length" => format!("{ok}\r\nhello"),
        "/no-length-long" => format!("{ok}\r\n{}", "a".repeat(5000)),
        "/length" => format!("{ok}content-length: 5\r\n\r\nhello"),
        "/short" => format!("{ok}content-length: 9\r\n\r\nhello"),
        "/bad-length" => format!("{ok}content-length: abc\r\n\r\nhello"),
        "/negative-length" => format!("{ok}content-length: -1\r\n\r\nhello"),
        "/two-lengths" => format!("{ok}content-length: 1\r\ncontent-length: 5\r\n\r\nhello"),
        "/huge-length" => format!("{ok}content-length: 99999999999\r\n\r\nx"),
        "/huge-head" => format!("{ok}x: {}\r\n\r\n", "a".repeat(70000)),
        "/chunked" => format!("{chunked}5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nx-trailer: 1\r\n\r\n"),
        "/chunked-no-end" => format!("{chunked}5\r\nhello\r\n"),
        "/chunked-no-trailer-end" => format!("{chunked}5\r\nhello\r\n0\r\n"),
        "/chunked-cut" => format!("{chunked}9\r\nhello"),
        "/chunked-bad-size" => format!("{chunked}5\r\nhello\r\nzz\r\nworld\r\n0\r\n\r\n"),
        "/chunked-long-chunk" => format!("{chunked}3\r\nhello\r\n0\r\n\r\n"),
        "/empty" => String::new(),
        "/not-http" => "SSH-2.0-x\r\n\r\n".to_string(),
        "/bad-status" => "HTTP/1.1 abc\r\n\r\n".to_string(),
        "/no-content" => "HTTP/1.1 204 No Content\r\ncontent-length: 5\r\n\r\n".to_string(),
        "/not-modified" => "HTTP/1.1 304 Not Modified\r\ncontent-length: 5\r\n\r\n".to_string(),
        "/continue" => format!("HTTP/1.1 100 Continue\r\n\r\n{ok}content-length: 2\r\n\r\nok"),
        "/head" => format!("{ok}content-length: 10\r\n\r\n"),
        "/not-found" => "HTTP/1.1 404 Not Found\r\ncontent-length: 4\r\n\r\ngone".to_string(),
        _ => format!("{ok}content-length: 2\r\n\r\nok"),
    };
    text.into_bytes()
}

fn serve(mut stream: TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => return,
            Ok(n) => request.extend_from_slice(&buffer[..n]),
        }
    }
    let line = String::from_utf8_lossy(&request);
    let path = line.split(' ').nth(1).unwrap_or("").to_string();
    match path.as_str() {
        // Never answers.
        "/hang" => thread::sleep(Duration::from_secs(45)),
        // A byte now and then: no single read takes long, the whole does.
        "/drip" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 45\r\n\r\n");
            for _ in 0..45 {
                thread::sleep(Duration::from_secs(1));
                if stream.write_all(b"x").is_err() {
                    break;
                }
            }
        }
        _ => {
            let _ = stream.write_all(&reply(&path));
        }
    }
}

/// A server on a free port of the loopback, for as long as the tests run.
fn server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            thread::spawn(move || serve(stream));
        }
    });
    port
}

/// Writes a program to a file of its own and gives its path.
fn program(name: &str, source: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lu-http-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, source).unwrap();
    path
}

fn stdout_of(output: &Output) -> String {
    assert!(output.status.success(), "exit {:?}\n{}", output.status.code(), String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `lu run` with the flags, and the arguments of the program.
fn run(flags: &[&str], path: &PathBuf, args: &[String]) -> String {
    stdout_of(&Command::new(lu()).arg("run").args(flags).arg(path).args(args).output().unwrap())
}

const CLIENT: &str = r#"import "std/http"
import "std/os"

fn main() {
    let args = os.args()
    for i in 1..args.len() {
        let method = if args[i] == "/head" { "HEAD" } else { "GET" }
        let r = http.fetch(method, "http://127.0.0.1:{args[0]}{args[i]}", "", {}) or err {
            print("{args[i]} error: {err.message()}")
            continue
        }
        print("{args[i]} {r.status} {r.body.len()} {if r.body.len() > 20 { "" } else { r.body }}")
    }
}
"#;

const EXPECTED: &[(&str, &str)] = &[
    ("/no-length", "200 5 hello"),
    ("/no-length-long", "200 5000 "),
    ("/length", "200 5 hello"),
    ("/short", "error: bad HTTP reply: the connection closed in the middle of the body"),
    ("/bad-length", "error: bad HTTP reply: the content-length is not a number"),
    ("/negative-length", "error: bad HTTP reply: the content-length is not a number"),
    ("/two-lengths", "error: bad HTTP reply: two different content-length headers"),
    ("/huge-length", "error: bad HTTP reply: the body is too large"),
    ("/huge-head", "error: the message is too long"),
    ("/chunked", "200 11 hello world"),
    ("/chunked-no-end", "error: bad HTTP reply: the connection closed in the middle of the body"),
    ("/chunked-no-trailer-end", "error: bad HTTP reply: the trailers do not end"),
    ("/chunked-cut", "error: bad HTTP reply: the connection closed in the middle of the body"),
    ("/chunked-bad-size", "error: bad HTTP reply: a chunk size is missing or not valid"),
    ("/chunked-long-chunk", "error: bad HTTP reply: a chunk is longer than its size"),
    ("/empty", "error: bad HTTP reply: the connection closed without one"),
    ("/not-http", "error: bad HTTP reply: no valid status line"),
    ("/bad-status", "error: bad HTTP reply: no valid status line"),
    ("/no-content", "204 0 "),
    ("/not-modified", "304 0 "),
    ("/continue", "200 2 ok"),
    ("/head", "200 0 "),
    ("/not-found", "404 4 gone"),
];

#[test]
fn replies_are_framed_and_checked() {
    let port = server();
    let client = program("client.lu", CLIENT);
    let mut args = vec![port.to_string()];
    args.extend(EXPECTED.iter().map(|(path, _)| path.to_string()));
    let expected: String = EXPECTED.iter().map(|(path, line)| format!("{path} {line}\n")).collect();
    assert_eq!(run(&[], &client, &args), expected);
    if common::llvm_unavailable().is_none() {
        assert_eq!(run(&["--llvm"], &client, &args), expected, "--llvm");
    }
}

/// Takes 30 seconds: the limit of an exchange when no budget sets a shorter one.
#[test]
fn an_exchange_has_a_time_limit() {
    let port = server();
    let client = program(
        "limits.lu",
        r#"import "std/http"
import "std/os"

fn one(port: str, path: str) {
    let r = http.fetch("GET", "http://127.0.0.1:{port}{path}", "", {}) or err {
        print("{path} error: {err.message()}")
        return
    }
    print("{path} {r.status}")
}

fn main() -> ! {
    let port = os.args()[0]
    scope(Limits{ time: 1s }) {
        one(port, "/drip")
    }
    let hang = spawn {
        one(port, "/hang")
    }
    one(port, "/drip")
    hang.wait()
}
"#,
    );
    let start = Instant::now();
    let out = run(&[], &client, &[port.to_string()]);
    let took = start.elapsed();
    let mut lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.remove(0), "/drip error: the budget ran out of time: 1s", "{out}");
    lines.sort();
    let url = format!("http://127.0.0.1:{port}");
    assert_eq!(lines, [format!("/drip error: http.fetch: timed out after 30000 ms: {url}/drip"), format!("/hang error: http.fetch: timed out after 30000 ms: {url}/hang")], "{out}");
    assert!(took >= Duration::from_secs(30) && took < Duration::from_secs(44), "{took:?}");
}

#[test]
fn a_fake_answers_fetch() {
    let test = program(
        "fake_test.lu",
        r#"import "std/fake"
import "std/http"

test fn answered() {
    fake.http("POST", "http://127.0.0.1:1/*", 404, "no such thing")
    let r = http.fetch("POST", "http://127.0.0.1:1/x", "sent", {}) or err { panic(err.message()) }
    assert_eq(r.status, 404)
    assert_eq(r.body, "no such thing")
    let seen = fake.requests()
    assert_eq(seen.len(), 1)
    assert_eq(seen[0].method, "POST")
    assert_eq(seen[0].url, "http://127.0.0.1:1/x")
    assert_eq(seen[0].body, "sent")
}

test fn failed() {
    fake.http_fail("GET", "*", "down")
    var message = ""
    http.fetch("GET", "http://127.0.0.1:1/x", "", {}) or err {
        message = err.message()
        return
    }
    assert_eq(message, "request failed: down")
}

fn limited() -> str uses net("example.org") {
    http.fetch("GET", "http://127.0.0.1:1/x", "", {}) or err {
        return err.message()
    }
    return "answered"
}

test fn a_fake_does_not_widen_a_capability() {
    fake.http("*", "*", 200, "faked")
    assert(limited().contains("net("))
}
"#,
    );
    let mut flags = vec![vec!["test"]];
    if common::llvm_unavailable().is_none() {
        flags.push(vec!["test", "--llvm"]);
    }
    for f in flags {
        let out = Command::new(lu()).args(&f).arg(&test).output().unwrap();
        assert!(out.status.success(), "{f:?}:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("3 passed"), "{f:?}");
    }
}
