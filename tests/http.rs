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
        "/binary" => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n\xff\xfe");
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
    ("/binary", "error: http.fetch: the body is not valid UTF-8"),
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

/// The headers that would let a caller write a second request are refused by
/// every client, before anything is sent.
#[test]
fn a_caller_cannot_break_the_framing() {
    let port = server();
    let client = program(
        "headers.lu",
        r#"import "std/http"
import "std/os"

fn said(r: str) {
    print(if r.contains("header") { "refused" } else { r })
}

fn main() {
    let url = "http://127.0.0.1:{os.args()[0]}/x"
    for name in ["content-length", "Transfer-Encoding", "HOST", "connection", "x y", "a:b", ""] {
        var headers: map[str]str = {}
        headers.set(name, "0")
        let r = http.fetch("POST", url, "body", headers) or err {
            said(err.message())
            continue
        }
        said("sent {name}")
    }
    let folded = http.fetch("GET", url, "", {"x-a": "1\r\nx-b: 2"}) or err {
        said(err.message())
        return
    }
    for line in ["content-length: 0", "Transfer-Encoding: chunked", "host: y", "Connection: x", "x y: 1", "no colon", "x-a: 1\r\nx-b: 2"] {
        let got = http.get(url, [line]) or err {
            said(err.message())
            let posted = http.post(url, [line], "body") or err {
                said(err.message())
                continue
            }
            continue
        }
        said("sent {line}")
    }
    print(http.get(url, ["x-a: 1"]) or err { err.message() })
}
"#,
    );
    let out = run(&[], &client, &[port.to_string()]);
    // Seven names and one value of `fetch`; then the lines of `get` and `post`.
    assert_eq!(out, "refused\n".repeat(8), "{out}");
}

const SERVER: &str = r#"import "std/http"
import "std/io"
import "std/os"
import "std/time"

fn handle(req: Request, stop: chan[int]) -> Response {
    var r = http.text(200, "got {req.method} [{req.body}]")
    if req.path == "/inject" {
        r.headers.set("content-type", req.query.get("v") ?? "")
        r.headers.set("x y", "1")
        r.headers.set("x-ok", "yes")
    }
    if req.path == "/content-type" {
        var set = http.text(200, "b")
        set.content_type = req.query.get("v") ?? ""
        return set
    }
    if req.path == "/type" {
        return http.text(200, r.headers.get("content-type") ?? "none")
    }
    if req.path == "/sleep" {
        time.sleep(2000)
        io.eprint("slept")
    }
    if req.path == "/background" {
        spawn {
            time.sleep(1500)
            io.eprint("background done")
        }
    }
    if req.path == "/stop" {
        stop <- 1
    }
    return r
}

fn main() -> ! {
    let args = os.args()
    let addr = "127.0.0.1:{args[0]}"
    let stop = chan[int](1)
    let asked = stop.clone()
    let handler = fn(req: Request) -> Response { return handle(req, asked) }
    let server = spawn {
        if os.args().len() > 1 {
            http.serve_tls(addr, os.args()[1], os.args()[2], handler) or err { io.eprint(err.message()) }
        } else {
            http.serve(addr, handler) or err { io.eprint(err.message()) }
        }
        return 0
    }
    let _ = <-stop
    time.sleep(200)
    server.cancel()
    let _ = server.join() or err { 0 }
    // Still running: what closes the connections is the cancel, not the exit.
    time.sleep(20000)
}
"#;

/// A Lu server, killed when the test is over.
struct Server {
    child: std::process::Child,
    port: u16,
    /// What the program wrote to stderr.
    log: std::path::PathBuf,
    /// Whether it serves TLS.
    tls: bool,
}

/// A self-signed certificate and its key.
fn certificate() -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = program("certificate.txt", "").parent().unwrap().to_path_buf();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "rsa:2048", "-days", "1", "-nodes"])
        .args(["-subj", "/CN=localhost", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    stdout_of(&made);
    (cert, key)
}

impl Server {
    fn start(name: &str, flags: &[&str], tls: bool) -> Server {
        let path = program(&format!("server-{name}.lu"), SERVER);
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // Built first: `lu run` would leave the program running when it is killed.
        let binary = path.with_extension("bin");
        stdout_of(&Command::new(lu()).arg("build").args(flags).arg(&path).arg("-o").arg(&binary).output().unwrap());
        let log = path.with_extension("log");
        let mut command = Command::new(binary);
        command.arg(port.to_string()).stderr(std::fs::File::create(&log).unwrap());
        if tls {
            let (cert, key) = certificate();
            command.arg(cert).arg(key);
        }
        let child = command.spawn().unwrap();
        let start = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(start.elapsed() < Duration::from_secs(120), "the server did not start");
            thread::sleep(Duration::from_millis(50));
        }
        Server { child, port, log, tls }
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        stream
    }

    /// Everything the server answers until it closes the connection.
    fn send(&self, request: &str) -> String {
        let start = Instant::now();
        let out = if self.tls {
            // `-quiet` keeps the connection until the server closes it.
            let mut client = Command::new("openssl")
                .args(["s_client", "-quiet", "-connect", &format!("127.0.0.1:{}", self.port)])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut input = client.stdin.take().unwrap();
            input.write_all(request.as_bytes()).unwrap();
            let out = client.wait_with_output().unwrap().stdout;
            drop(input);
            out
        } else {
            let mut stream = self.connect();
            stream.write_all(request.as_bytes()).unwrap();
            let mut out = Vec::new();
            // A reset after the reply keeps what was read.
            let _ = stream.read_to_end(&mut out);
            out
        };
        assert!(start.elapsed() < Duration::from_secs(8), "the connection stayed open: {request:?}");
        String::from_utf8_lossy(&out).into_owned()
    }

    /// One request and its reply, on a connection that stays open.
    fn exchange(stream: &mut TcpStream, path: &str) -> String {
        stream.write_all(format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n").as_bytes()).unwrap();
        let mut out = Vec::new();
        let mut piece = [0; 4096];
        while !String::from_utf8_lossy(&out).ends_with("got GET []") {
            let n = stream.read(&mut piece).unwrap();
            assert!(n > 0, "closed: {}", String::from_utf8_lossy(&out));
            out.extend_from_slice(&piece[..n]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn reads_and_writes_strictly(server: &Server, what: &str) {
    let smuggled = "GET /smuggled HTTP/1.1\r\nhost: x\r\n\r\n";
    let refused = [
        "content-length: 40\r\ncontent-length: 0",
        "content-length: 5\r\ncontent-length: 5",
        "content-length : 5",
        "transfer-encoding : chunked",
        "transfer-encoding: gzip",
        "transfer-encoding: gzip, chunked",
        "transfer-encoding: chunked\r\ntransfer-encoding: chunked",
        "transfer-encoding: chunked\r\ncontent-length: 5",
        "content-length: 5\r\ntransfer-encoding: identity",
        "x-a: 1\r\n content-length: 5",
        "content-length: +5",
        "content-length: 99999999999999999999",
        "x-a: 1\ncontent-length: 5",
        "no colon here",
    ];
    for headers in refused {
        let out = server.send(&format!("POST / HTTP/1.1\r\nhost: x\r\n{headers}\r\n\r\n{smuggled}"));
        assert!(out.starts_with("HTTP/1.1 400 ") && out.matches("HTTP/1.1").count() == 1, "{what} {headers:?}: {out}");
    }
    let out = server.send("GET / junk\r\n\r\n");
    assert!(out.starts_with("HTTP/1.1 400 "), "{what}: {out}");
    let out = server.send("POST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n5\nhello\r\n0\r\n\r\n");
    assert!(out.starts_with("HTTP/1.1 400 ") && out.matches("HTTP/1.1").count() == 1, "{what}: {out}");

    // Requests in one write are answered in order, until one asks to close.
    let out = server.send(
        "POST / HTTP/1.1\r\ncontent-length: 5\r\n\r\nhelloPOST / HTTP/1.1\r\ntransfer-encoding: chunked\r\n\r\n2\r\nab\r\n0\r\n\r\nGET / HTTP/1.1\r\nconnection: close, te\r\n\r\nGET / HTTP/1.1\r\n\r\n",
    );
    assert_eq!(out.matches("HTTP/1.1 200 ").count(), 3, "{what}: {out}");
    assert!(out.contains("got POST [hello]") && out.contains("got POST [ab]") && out.ends_with("got GET []"), "{what}: {out}");
    let out = server.send("GET / HTTP/1.0\r\nhost: x\r\n\r\n");
    assert!(out.contains("connection: close\r\n") && out.ends_with("got GET []"), "{what}: {out}");

    let close = "connection: close\r\n\r\n";
    let out = server.send(&format!("HEAD / HTTP/1.1\r\n{close}"));
    assert!(out.starts_with("HTTP/1.1 200 ") && out.contains("content-length: 11\r\n") && out.ends_with("\r\n\r\n"), "{what}: {out}");
    let out = server.send(&format!("GET /type HTTP/1.1\r\n{close}"));
    assert!(out.ends_with("text/plain; charset=utf-8"), "{what}: {out}");
    let out = server.send(&format!("GET /inject?v=a%0d%0aset-cookie:%20evil=1 HTTP/1.1\r\n{close}"));
    assert!(out.contains("x-ok: yes") && !out.contains("set-cookie") && !out.contains("x y"), "{what}: {out}");
    let out = server.send(&format!("GET /content-type?v=a%0d%0aset-cookie:%20evil=1 HTTP/1.1\r\n{close}"));
    assert!(out.starts_with("HTTP/1.1 200 ") && !out.contains("set-cookie") && out.ends_with("\r\n\r\nb"), "{what}: {out}");
    let long = "a".repeat(2000);
    let out = server.send(&format!("GET /content-type?v={long} HTTP/1.1\r\n{close}"));
    assert!(out.contains(&format!("content-type: {long}\r\n")) && out.ends_with("\r\n\r\nb"), "{what}: {out}");
}

#[test]
fn the_server_reads_and_writes_strictly() {
    reads_and_writes_strictly(&Server::start("strict", &[], false), "C");
    if common::llvm_unavailable().is_none() {
        reads_and_writes_strictly(&Server::start("strict-llvm", &["--llvm"], false), "LLVM");
    }
}

#[test]
fn the_tls_server_reads_and_writes_strictly() {
    reads_and_writes_strictly(&Server::start("strict-tls", &[], true), "TLS");
}

#[test]
fn a_slow_client_or_handler_holds_up_no_other() {
    let server = Server::start("slow", &[], false);
    // More than any machine has cores: half a head, half a body, a sleeping handler.
    let held: Vec<TcpStream> = (0..96)
        .map(|i| {
            let mut stream = server.connect();
            let part = ["GET / HTTP/1.1\r\n", "POST / HTTP/1.1\r\ncontent-length: 9\r\n\r\nab", "GET /sleep HTTP/1.1\r\n\r\n"][i % 3];
            stream.write_all(part.as_bytes()).unwrap();
            stream
        })
        .collect();
    thread::sleep(Duration::from_millis(300));
    let start = Instant::now();
    Server::exchange(&mut server.connect(), "/");
    assert!(start.elapsed() < Duration::from_millis(1500), "{:?}", start.elapsed());
    drop(held);
}

#[test]
fn a_broken_connection_cancels_only_its_own_request() {
    let server = Server::start("broken", &[], false);
    let mut other = server.connect();
    Server::exchange(&mut other, "/");
    let mut stream = server.connect();
    // The reply is left unread, so that closing sends a reset.
    stream.write_all(b"GET /background HTTP/1.1\r\n\r\n").unwrap();
    thread::sleep(Duration::from_millis(300));
    stream.write_all(b"GET /sleep HTTP/1.1\r\n\r\n").unwrap();
    thread::sleep(Duration::from_millis(300));
    drop(stream);
    thread::sleep(Duration::from_millis(3000));
    let log = std::fs::read_to_string(&server.log).unwrap();
    // The sleeping handler was cancelled; what the request before it started went on.
    assert_eq!(log, "background done\n");
    Server::exchange(&mut other, "/");
}

#[test]
fn cancelling_the_server_closes_its_connections() {
    for tls in [false, true] {
        let server = Server::start(&format!("stop-{tls}"), &[], tls);
        let mut idle = server.connect();
        thread::sleep(Duration::from_millis(100));
        server.send("GET /stop HTTP/1.1\r\nconnection: close\r\n\r\n");
        let start = Instant::now();
        let mut out = Vec::new();
        let _ = idle.read_to_end(&mut out);
        assert!(start.elapsed() < Duration::from_secs(5), "TLS {tls}: still open after {:?}", start.elapsed());
    }
}

/// Takes 30 seconds.
#[test]
fn idle_connections_expire() {
    let server = Server::start("idle", &[], false);
    let mut used = server.connect();
    Server::exchange(&mut used, "/");
    let silent = server.connect();
    let start = Instant::now();
    for mut stream in [used, silent] {
        stream.set_read_timeout(Some(Duration::from_secs(45))).unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        assert!(out.is_empty(), "{}", String::from_utf8_lossy(&out));
    }
    let took = start.elapsed();
    assert!(took > Duration::from_secs(25) && took < Duration::from_secs(45), "{took:?}");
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
    // Built first: the time that counts is the program's, not the compiler's.
    let binary = client.with_extension("bin");
    stdout_of(&Command::new(lu()).arg("build").arg(&client).arg("-o").arg(&binary).output().unwrap());
    let start = Instant::now();
    let out = stdout_of(&Command::new(&binary).arg(port.to_string()).output().unwrap());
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
