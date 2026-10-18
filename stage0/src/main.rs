//! luc0: the stage0 bootstrap compiler for Lu0, the subset of Lu used to
//! write the real Lu compiler. It emits C and calls the system C compiler.

mod ast;
mod checker;
mod codegen;
mod diag;
mod lexer;
mod parser;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "luc0 - Lu0 bootstrap compiler

usage:
  luc0 run <file.lu> [args...]    compile and run, passing the arguments
  luc0 build <file.lu> [-o out]   compile to a native binary
  luc0 emit-c <file.lu>           print the generated C
  luc0 check <file.lu>            check for errors only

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
            compile_to_c(single_file(rest)?)?;
            Ok(ExitCode::SUCCESS)
        }
        "emit-c" => {
            print!("{}", compile_to_c(single_file(rest)?)?);
            Ok(ExitCode::SUCCESS)
        }
        "build" => {
            let (file, out) = build_args(rest)?;
            let c = compile_to_c(&file)?;
            let out = out.unwrap_or_else(|| PathBuf::from(file.file_stem().unwrap_or_default()));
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

fn single_file(rest: &[String]) -> Result<&Path, String> {
    match rest {
        [file] => Ok(Path::new(file)),
        _ => Err(USAGE.to_string()),
    }
}

fn build_args(rest: &[String]) -> Result<(PathBuf, Option<PathBuf>), String> {
    match rest {
        [file] => Ok((PathBuf::from(file), None)),
        [file, flag, out] if flag == "-o" => Ok((PathBuf::from(file), Some(PathBuf::from(out)))),
        _ => Err(USAGE.to_string()),
    }
}

/// Parses, checks and generates C. Diagnostics are printed to stderr.
fn compile_to_c(path: &Path) -> Result<String, String> {
    if path.extension().and_then(|e| e.to_str()) != Some("lu") {
        return Err(format!("error: `{}` is not a `.lu` file", path.display()));
    }
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("error: cannot read `{}`: {e}", path.display()))?;
    let display = path.display().to_string();

    let program = parser::parse(&src).map_err(|d| diag::render(&d, &display, &src))?;
    let info = checker::check(&program).map_err(|diags| {
        let mut out: String = diags.iter().map(|d| diag::render(d, &display, &src) + "\n").collect();
        let n = diags.len();
        out.push_str(&format!("{n} error{} found", if n == 1 { "" } else { "s" }));
        out
    })?;
    Ok(codegen::generate(&program, &info, &display, &src))
}

fn build_binary(c: &str, work: &WorkDir, out: &Path) -> Result<(), String> {
    let c_path = work.path.join("program.c");
    std::fs::write(&c_path, c).map_err(|e| format!("error: cannot write C file: {e}"))?;
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command.args(["-std=gnu11", "-O2", "-w"]);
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
        let path = std::env::temp_dir().join(format!("luc0-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| format!("error: cannot create temp dir: {e}"))?;
        Ok(WorkDir { path })
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
