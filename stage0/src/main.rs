//! luc0: the stage0 bootstrap compiler for Lu0, the subset of Lu used to
//! write the real Lu compiler. It emits C and calls the system C compiler.

mod ast;
mod caps;
mod checker;
mod codegen;
mod diag;
mod dump;
mod jsgen;
mod lexer;
mod mono;
mod ownership;
mod parser;
mod reach;
mod source;
mod tools;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use source::SourceMap;

const USAGE: &str = "luc0 - Lu0 bootstrap compiler

usage:
  luc0 run <module> [args...]     compile and run, passing the arguments
  luc0 run --js <module> [args]   compile to JavaScript and run it with Node
  luc0 build <module> [-o out]    compile to a native binary
  luc0 build --js <module> [-o out.js]
                                  compile to JavaScript: the browser part
  luc0 emit-c <module>            print the generated C
  luc0 emit-js <module>           print the generated JavaScript
  luc0 check <module>             check for errors only
  luc0 caps <module>              list what each limited function and tool may touch
  luc0 lex <file.lu>              print the tokens of a file
  luc0 parse <file.lu>            print the syntax tree of a file

A module is a `.lu` file or a directory of `.lu` files. Its browser part
starts at `fn browser()` (or at `main` when it has none).

environment:
  CC   C compiler to use (default: cc)";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run_cli(&args) {
        Ok(code) => code,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("{message}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run_cli(args: &[String]) -> Result<ExitCode, String> {
    let (command, rest) = args.split_first().ok_or_else(|| USAGE.to_string())?;
    match command.as_str() {
        "check" => {
            let checked = check_module(single_file(rest)?)?;
            if checked.info.fns.contains_key("main") {
                native_c(&checked)?;
            } else {
                browser_js(&checked)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        "emit-js" => {
            print!("{}", browser_js(&check_module(single_file(rest)?)?)?);
            Ok(ExitCode::SUCCESS)
        }
        "caps" => {
            let (_, _, expansion) = front(single_file(rest)?)?;
            for l in &expansion.limited {
                let caps: Vec<String> = l.caps.iter().map(tools::show).collect();
                let caps = if caps.is_empty() { "nothing (pure)".to_string() } else { caps.join(", ") };
                let what = if l.is_tool { "tool" } else { "fn" };
                println!("{what} {}: {caps}", l.name);
            }
            Ok(ExitCode::SUCCESS)
        }
        "emit-c" => {
            print!("{}", compile_to_c(single_file(rest)?)?);
            Ok(ExitCode::SUCCESS)
        }
        "parse" => {
            let path = single_file(rest)?;
            if path.is_dir() {
                return Err(format!("error: `{}` is a directory; `parse` takes one `.lu` file", path.display()));
            }
            let map = SourceMap::load(path)?;
            match parser::parse_module(&map) {
                Ok(program) => print!("{}", dump::program(&program)),
                Err(d) => println!("error {} {} {}", d.span.start, d.span.end, d.message),
            }
            Ok(ExitCode::SUCCESS)
        }
        "lex" => {
            let path = single_file(rest)?;
            if path.is_dir() {
                return Err(format!("error: `{}` is a directory; `lex` takes one `.lu` file", path.display()));
            }
            let map = SourceMap::load(path)?;
            let file = &map.files[0];
            match lexer::lex(&file.src) {
                Ok(tokens) => print!("{}", lexer::dump(&tokens)),
                Err(d) => println!("error {} {} {}", d.span.start, d.span.end, d.message),
            }
            Ok(ExitCode::SUCCESS)
        }
        "build" if rest.first().is_some_and(|a| a == "--js") => {
            let (file, out) = build_args(&rest[1..])?;
            let js = browser_js(&check_module(&file)?)?;
            let out = match out {
                Some(out) => out,
                None => default_output(&file)?.with_extension("js"),
            };
            std::fs::write(&out, js).map_err(|e| format!("error: cannot write `{}`: {e}", out.display()))?;
            Ok(ExitCode::SUCCESS)
        }
        "run" if rest.first().is_some_and(|a| a == "--js") => {
            let (file, program_args) = rest[1..].split_first().ok_or_else(|| USAGE.to_string())?;
            let js = browser_js(&check_module(Path::new(file))?)?;
            let work = WorkDir::new()?;
            let script = work.path.join("program.js");
            std::fs::write(&script, js).map_err(|e| format!("error: cannot write JavaScript file: {e}"))?;
            let status = Command::new("node")
                .arg(&script)
                .args(program_args)
                .status()
                .map_err(|e| format!("error: running JavaScript needs Node (`node`): {e}"))?;
            let code = status.code().unwrap_or(1);
            Ok(ExitCode::from(code.clamp(0, 255) as u8))
        }
        "build" => {
            let (file, out) = build_args(rest)?;
            let c = compile_to_c(&file)?;
            let out = match out {
                Some(out) => out,
                None => default_output(&file)?,
            };
            if out.is_dir() {
                return Err(format!("error: `{}` is a directory; choose the output with `-o <file>`", out.display()));
            }
            let work = WorkDir::new()?;
            build_binary(&c, &work, &out)?;
            Ok(ExitCode::SUCCESS)
        }
        "run" => {
            let (file, program_args) = rest.split_first().ok_or_else(|| USAGE.to_string())?;
            let c = compile_to_c(Path::new(file))?;
            let work = WorkDir::new()?;
            let exe = work.path.join("program");
            build_binary(&c, &work, &exe)?;
            let status = Command::new(&exe)
                .args(program_args)
                .status()
                .map_err(|e| format!("error: cannot run the program: {e}"))?;
            let code = status.code().unwrap_or(1);
            Ok(ExitCode::from(code.clamp(0, 255) as u8))
        }
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("error: unknown command `{other}`\n\n{USAGE}")),
    }
}

/// The binary name for a module: the file name without `.lu`, or the directory name.
fn default_output(module: &Path) -> Result<PathBuf, String> {
    let full = module.canonicalize().map_err(|e| format!("error: cannot read `{}`: {e}", module.display()))?;
    let name = if full.is_dir() { full.file_name() } else { full.file_stem() };
    match name {
        Some(name) => Ok(PathBuf::from(name)),
        None => Err("error: cannot choose an output name; use `-o <file>`".to_string()),
    }
}

fn single_file(rest: &[String]) -> Result<&Path, String> {
    match rest {
        [file] => Ok(Path::new(file)),
        _ => Err(USAGE.to_string()),
    }
}

/// The standard library modules written in Lu: (import path, file name, source).
const STD_LU: [(&str, &str, &str); 3] = [
    ("std/http", "<std>/http.lu", include_str!("../std/http.lu")),
    ("std/ai", "<std>/ai.lu", include_str!("../std/ai.lu")),
    ("std/ui", "<std>/ui.lu", include_str!("../std/ui.lu")),
];

fn build_args(rest: &[String]) -> Result<(PathBuf, Option<PathBuf>), String> {
    match rest {
        [file] => Ok((PathBuf::from(file), None)),
        [file, flag, out] if flag == "-o" => Ok((PathBuf::from(file), Some(PathBuf::from(out)))),
        _ => Err(USAGE.to_string()),
    }
}

/// Loads and parses a module, with the standard modules written in Lu that
/// it imports (and that those import), and expands tools and capabilities.
fn front(path: &Path) -> Result<(SourceMap, ast::Program, tools::Expansion), String> {
    let mut map = SourceMap::load(path)?;
    let mut program = parser::parse_module(&map).map_err(|d| diag::render_in(&d, &map))?;
    loop {
        let imports: Vec<String> = program
            .items
            .iter()
            .filter_map(|i| match i {
                ast::Item::Import { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect();
        let needed = |module: &str| imports.iter().any(|i| i == module || i.starts_with(&format!("{module}/")));
        let mut added = false;
        for (module, file, src) in STD_LU {
            if needed(module) && !map.files.iter().any(|f| f.path == file) {
                map.add(file.to_string(), src.to_string());
                added = true;
            }
        }
        if !added {
            break;
        }
        program = parser::parse_module(&map).map_err(|d| diag::render_in(&d, &map))?;
    }
    let generated = map.next_base();
    let expansion = match tools::expand(&mut program, generated) {
        Ok(expansion) => expansion,
        Err(diags) => {
            let n = diags.len();
            let mut out: String = diags.iter().map(|d| diag::render_in(d, &map) + "\n").collect();
            out.push_str(&format!("{n} error{} found", if n == 1 { "" } else { "s" }));
            return Err(out);
        }
    };
    // The generated declarations get offsets in a file of their own, and
    // may use names with `__` like the standard library.
    if expansion.used > 0 {
        map.add("<generated>".to_string(), " ".repeat(expansion.used));
        program.std_from = program.std_from.min(generated);
    }
    Ok((map, program, expansion))
}

/// A checked program, with its generics expanded.
struct Checked {
    map: SourceMap,
    program: ast::Program,
    info: checker::Info,
}

fn report(diags: &[diag::Diag], map: &SourceMap) -> String {
    let mut out: String = diags.iter().map(|d| diag::render_in(d, map) + "\n").collect();
    let n = diags.len();
    out.push_str(&format!("{n} error{} found", if n == 1 { "" } else { "s" }));
    out
}

/// Parses and checks a module (a file or a directory). Diagnostics are
/// returned as the error text.
fn check_module(path: &Path) -> Result<Checked, String> {
    let (map, program, expansion) = front(path)?;
    let info = checker::check(&program).map_err(|d| report(&d, &map))?;
    ownership::check(&program, &info).map_err(|d| report(&d, &map))?;
    caps::check(&program, &info, &expansion.limited).map_err(|d| report(&d, &map))?;
    // Generics are expanded into concrete code, which is checked again; an
    // error there is a compiler bug, since the generic code was already checked.
    let (expanded, hints) = mono::expand(&program, &info)?;
    let info = checker::check_expanded(&expanded, &hints).map_err(|diags| {
        // A type argument without a JSON form, given to generic code that
        // converts it, is only found here; anything else is a bug.
        if diags.iter().all(|d| d.message.contains("must have a JSON form")) {
            return report(&diags, &map);
        }
        format!("internal error: the expansion of generics produced invalid code (this is a luc0 bug)\n{}", report(&diags, &map))
    })?;
    Ok(Checked { map, program: expanded, info })
}

/// The entry of a side: `name`, or `name__guard` when it has a `uses` clause.
fn entry_fn(info: &checker::Info, name: &str) -> Option<String> {
    let guard = format!("{name}__guard");
    if info.fns.contains_key(&guard) {
        Some(guard)
    } else {
        info.fns.contains_key(name).then(|| name.to_string())
    }
}

/// The browser part of a program as JavaScript: from `browser`, or from
/// `main` when there is none.
fn browser_js(c: &Checked) -> Result<String, String> {
    let entry = entry_fn(&c.info, "browser").or_else(|| entry_fn(&c.info, "main")).expect("checked entry");
    let reach = reach::reach(&c.program, &c.info, &entry, &jsgen::OVERRIDES);
    jsgen::generate(&c.program, &c.info, &c.map, &reach, &entry).map_err(|errors| {
        let mut seen = std::collections::HashSet::new();
        let mut diags = Vec::new();
        for e in errors {
            let (span, message) = match &e.what {
                Some(what) => {
                    let (span, what) = reach.user_site(&e.key, e.span, what, c.program.std_from);
                    (span, format!("`{what}` is not available in the browser"))
                }
                None => (e.span, e.message.clone()),
            };
            if seen.insert((span.start, message.clone())) {
                let d = diag::Diag::new(message, span);
                let help = if entry.starts_with("browser") {
                    "this runs in the browser: `fn browser()` leads here"
                } else {
                    "the program has no `fn browser()`, so all of it runs in JavaScript"
                };
                diags.push(if e.what.is_some() { d.with_help(help) } else { d });
            }
        }
        report(&diags, &c.map)
    })
}

/// The native side as C, with the browser part inside for `http.script()`.
fn native_c(c: &Checked) -> Result<String, String> {
    let Some(entry) = entry_fn(&c.info, "main") else {
        return Err("error: the program has no `main`, so it only runs in the browser\n  = help: build it with `luc0 build --js`".to_string());
    };
    let reach = reach::reach(&c.program, &c.info, &entry, &[]);
    let has_browser = c.info.fns.contains_key("browser");
    let mut diags = Vec::new();
    if let Some((span, what)) = reach.call_into("ui__render", c.program.std_from) {
        diags.push(diag::Diag::new(format!("`{what}` only works in the browser"), span)
            .with_help("call it from `fn browser()`, which runs in the browser"));
    }
    if !has_browser {
        if let Some((span, what)) = reach.call_into("http__script", c.program.std_from) {
            diags.push(diag::Diag::new(format!("`{what}` serves the program's browser part, but there is no `fn browser()`"), span)
                .with_help("add `fn browser()`: the code that runs in the browser starts there"));
        }
    }
    if !diags.is_empty() {
        return Err(report(&diags, &c.map));
    }
    let script = if has_browser { Some(browser_js(c)?) } else { None };
    Ok(codegen::generate(&c.program, &c.info, &c.map, script.as_deref()))
}

/// Parses, checks and generates C for a module (a file or a directory).
/// Diagnostics are returned as the error text.
fn compile_to_c(path: &Path) -> Result<String, String> {
    native_c(&check_module(path)?)
}

fn build_binary(c: &str, work: &WorkDir, out: &Path) -> Result<(), String> {
    let c_path = work.path.join("program.c");
    std::fs::write(&c_path, c).map_err(|e| format!("error: cannot write C file: {e}"))?;
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command.args(["-std=gnu11", "-O2", "-w", "-pthread"]);
    // Deeply nested Lu expressions become deeply nested C; clang stops at 256 levels by default.
    if is_clang(&cc) {
        command.arg("-fbracket-depth=4096");
    }
    let output = command
        .arg("-o")
        .arg(out)
        .arg(&c_path)
        .output()
        .map_err(|e| format!("error: cannot run the C compiler `{cc}`: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "internal error: the generated C did not compile (this is a luc0 bug)\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

fn is_clang(cc: &str) -> bool {
    Command::new(cc)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("clang"))
        .unwrap_or(false)
}

/// A temporary directory removed when dropped.
struct WorkDir {
    path: PathBuf,
}

impl WorkDir {
    fn new() -> Result<WorkDir, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // An empty TMPDIR counts as unset (`temp_dir` alone would give a relative path).
        let tmp = match std::env::var_os("TMPDIR") {
            Some(v) if !v.is_empty() => std::path::PathBuf::from(v),
            _ => std::path::PathBuf::from("/tmp"),
        };
        let path = tmp.join(format!("luc0-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| format!("error: cannot create temp dir: {e}"))?;
        Ok(WorkDir { path })
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
