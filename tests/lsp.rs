//! `lu lsp` driven over pipes as an editor drives it (standard input stays
//! open), and `lu check --json` against `lu check`.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::Duration;

use common::lu;

struct Server {
    child: Child,
    stdin: ChildStdin,
    messages: Receiver<String>,
}

impl Server {
    fn start() -> Server {
        let mut child = Command::new(lu()).arg("lsp").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (send, messages) = channel();
        thread::spawn(move || loop {
            let mut length = 0;
            loop {
                let mut line = String::new();
                if stdout.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            if stdout.read_exact(&mut body).is_err() || send.send(String::from_utf8(body).unwrap()).is_err() {
                return;
            }
        });
        Server { child, stdin, messages }
    }

    /// Sends a message and waits for the answer, with standard input open.
    fn ask(&mut self, message: &str) -> String {
        write!(self.stdin, "Content-Length: {}\r\n\r\n{message}", message.len()).unwrap();
        self.stdin.flush().unwrap();
        self.messages.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|e| panic!("no answer to {message}: {e}"))
    }

    /// Opens a document whose text is `text` (already escaped for JSON).
    fn open(&mut self, uri: &str, text: &str) -> String {
        self.ask(&format!(r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":"{uri}","languageId":"lu","version":1,"text":"{text}"}}}}}}"#))
    }

    fn request(&mut self, id: &str, method: &str, uri: &str, line: usize, character: usize) -> String {
        self.ask(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{{"textDocument":{{"uri":"{uri}"}},"position":{{"line":{line},"character":{character}}}}}}}"#))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn range(line: usize, start: usize, end: usize) -> String {
    format!(r#""range":{{"start":{{"line":{line},"character":{start}}},"end":{{"line":{line},"character":{end}}}}}"#)
}

/// A directory of its own, with a name that is not ASCII.
fn workspace(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lu-lsp-{label}-é-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// The `file://` URI of a path, percent-encoded as editors send it.
fn uri_of(path: &PathBuf) -> String {
    let mut uri = String::from("file://");
    for b in path.to_str().unwrap().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[test]
fn answers_while_input_is_open_with_utf16_columns() {
    let mut server = Server::start();
    let hello = server.ask(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#);
    assert!(hello.contains(r#""id":1"#) && hello.contains(r#""documentFormattingProvider":true"#), "{hello}");

    // An emoji is two UTF-16 code units, written raw or as a surrogate pair.
    for emoji in ["😀", r"\ud83d\ude00"] {
        let text = format!(r#"fn main() {{\n    let a = \"{emoji}\"; nope()\n}}\n"#);
        let found = server.open("file:///tmp/a.lu", &text);
        assert!(found.contains(&range(1, 18, 22)) && found.contains("`nope` is not declared"), "{found}");
    }
    // `\f` and `\b` are decoded, and the control character they give is quoted back.
    let found = server.open("file:///tmp/a.lu", r"fn main() {\b\n}\n");
    assert!(found.contains(r"unexpected character `\u0008`"), "{found}");
    // Non-ASCII text in a message, and a position after it.
    let found = server.open("file:///tmp/a.lu", r#"fn main() {\n    let é = 1\n}\n"#);
    assert!(found.contains("unexpected character `é`"), "{found}");

    let source = r#"fn f() {}\nfn main() {\n    let a = \"éé😀\"; f()\n}\n"#;
    assert!(server.open("file:///tmp/a.lu", source).contains(r#""diagnostics":[]"#));
    let hover = server.request(r#""abc""#, "textDocument/hover", "file:///tmp/a.lu", 2, 20);
    assert!(hover.contains(r#""id":"abc""#) && hover.contains("`fn f()`"), "{hover}");
    let definition = server.request("3", "textDocument/definition", "file:///tmp/a.lu", 2, 20);
    assert!(definition.contains(&range(0, 3, 4)), "{definition}");

    // A file that does not parse is not rewritten.
    server.open("file:///tmp/a.lu", r"fn main( {\n// keep me\n}\n");
    let edits = server.request("4", "textDocument/formatting", "file:///tmp/a.lu", 0, 0);
    assert!(edits.contains(r#""result":[]"#), "{edits}");
    server.open("file:///tmp/a.lu", r"fn main() {\nprint(1)\n}\n");
    let edits = server.request("5", "textDocument/formatting", "file:///tmp/a.lu", 0, 0);
    assert!(edits.contains(r#""newText":"fn main() {\n    print(1)\n}\n""#), "{edits}");

    let unknown = server.request("6", "textDocument/completion", "file:///tmp/a.lu", 0, 0);
    assert!(unknown.contains(r#""id":6"#) && unknown.contains("-32601"), "{unknown}");

    // A closed document is forgotten: it gets no edits (a notification, then a request).
    let close = r#"{"jsonrpc":"2.0","method":"textDocument/didClose","params":{"textDocument":{"uri":"file:///tmp/a.lu"}}}"#;
    write!(server.stdin, "Content-Length: {}\r\n\r\n{close}", close.len()).unwrap();
    server.open("file:///tmp/b.lu", r"fn main() {\n}\n");
    let hover = server.request("7", "textDocument/formatting", "file:///tmp/a.lu", 0, 0);
    assert!(hover.contains(r#""result":[]"#), "{hover}");

    let bye = server.ask(r#"{"jsonrpc":"2.0","id":"s","method":"shutdown","params":[]}"#);
    assert!(bye.contains(r#""id":"s""#) && bye.contains(r#""result":null"#), "{bye}");
    let late = server.request("8", "textDocument/hover", "file:///tmp/b.lu", 0, 3);
    assert!(late.contains(r#""id":8"#) && late.contains("-32600"), "{late}");
}

#[test]
fn diagnostics_follow_imports() {
    let dir = workspace("imports");
    std::fs::write(dir.join("util.lu"), "pub fn double(n: int) -> int {\n    return n * 2\n}\n").unwrap();
    // The file on disk is wrong: the open buffer is what is checked.
    let main = dir.join("main.lu");
    std::fs::write(&main, "fn main() {\n    nope()\n}\n").unwrap();
    let uri = uri_of(&main);
    let mut server = Server::start();
    let text = r#"import \"std/http\"\nimport \"./util\"\n\nfn main() {\n    print(http.text(200, \"a\").status + util.double(1))\n}\n"#;
    let found = server.open(&uri, text);
    assert!(found.contains(r#""diagnostics":[]"#), "{found}");
    let found = server.open(&uri, r#"import \"./util\"\n\nfn main() {\n    print(util.double(\"a\"))\n}\n"#);
    assert!(found.contains("expected `int`, found `str`"), "{found}");

    // An error inside an imported module is shown, and says where it is.
    std::fs::write(dir.join("broken.lu"), "pub fn f() {\n    nope()\n}\n").unwrap();
    let found = server.open(&uri, r#"import \"./broken\"\n\nfn main() {\n    broken.f()\n}\n"#);
    assert!(found.contains("broken.lu:2:5: ") && found.contains(&range(0, 0, 0)), "{found}");
}

#[test]
fn a_file_of_a_directory_module_is_checked_with_the_others() {
    let dir = workspace("directory");
    std::fs::write(dir.join("a.lu"), "fn helper() -> int {\n    return 1\n}\n").unwrap();
    let file = dir.join("b.lu");
    let source = "fn main() {\n    print(helper())\n}\n";
    std::fs::write(&file, source).unwrap();
    let mut server = Server::start();
    let text = r#"fn main() {\n    print(helper())\n}\n"#;
    let found = server.open(&uri_of(&file), text);
    assert!(found.contains(r#""diagnostics":[]"#), "{found}");
    let found = server.open(&uri_of(&file), r#"fn main() {\n    print(helpr())\n}\n"#);
    assert!(found.contains(&range(1, 10, 15)), "{found}");

    // Two programs side by side are not one module.
    std::fs::write(dir.join("other.lu"), "fn main() {}\n").unwrap();
    let found = server.open(&uri_of(&file), text);
    assert!(found.contains("`helper` is not declared"), "{found}");
}

#[test]
fn check_json_agrees_with_check() {
    let dir = workspace("json");
    let cases: &[(&str, &str, &[&str])] = &[
        ("run.lu", "import \"std/os\"\n\nfn main() {\n    let r = os.run(\"ls\", [])\n}\n", &["--wasm"]),
        ("tests.lu", "test fn a() {\n    nope()\n}\n\nfn main() {}\n", &[]),
        ("wrong.lu", "fn main() {\n    nope()\n}\n", &[]),
        ("fake.lu", "import \"std/fake\"\n\nfn main() {}\n", &[]),
        ("missing.lu", "", &[]),
    ];
    for (name, source, flags) in cases {
        let path = dir.join(name);
        if *name != "missing.lu" {
            std::fs::write(&path, source).unwrap();
        }
        let text = Command::new(lu()).arg("check").args(*flags).arg(&path).output().unwrap();
        let json = Command::new(lu()).args(["check", "--json"]).args(*flags).arg(&path).output().unwrap();
        assert_eq!(text.status.code(), json.status.code(), "{name}");
        let out = String::from_utf8_lossy(&json.stdout);
        assert!(out.starts_with('[') && out.trim_end().ends_with(']'), "{name}: {out}");
        assert_eq!(out.trim_end() == "[]", text.status.success(), "{name}: {out}");
    }
}
