//! Shared by the test suites: `lu`, the Lu compiler, built from the
//! bootstrap seed (`bootstrap/lu.c`) with the system C compiler.

#![allow(dead_code)]

use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Compiles `source` (C) into the executable `out`, with the flags the
/// compiler itself uses for the programs it builds.
pub fn cc(source: &Path, out: &Path) {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut command = Command::new(&cc);
    command.args(["-std=gnu11", "-O2", "-w", "-pthread"]);
    let version = Command::new(&cc).arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    if version.contains("clang") {
        command.arg("-fbracket-depth=4096");
    }
    let built = command.arg("-o").arg(out).arg(source).output().unwrap();
    assert!(built.status.success(), "`{cc}` could not compile {}:\n{}", source.display(), String::from_utf8_lossy(&built.stderr));
}

/// `lu`, built once from the seed and cached in the target directory under
/// the hash of the seed, so a changed seed builds again.
pub fn lu() -> &'static Path {
    static LU: OnceLock<PathBuf> = OnceLock::new();
    LU.get_or_init(|| {
        let seed = repo().join("bootstrap").join("lu.c");
        let text = std::fs::read(&seed).unwrap_or_else(|e| panic!("cannot read {}: {e}", seed.display()));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("lu-{:016x}", hasher.finish()));
        let exe = dir.join("lu");
        if !exe.exists() {
            std::fs::create_dir_all(&dir).unwrap();
            // Built under a private name and renamed, so that suites running at
            // the same time never see half a binary.
            let part = dir.join(format!("lu.{}", std::process::id()));
            cc(&seed, &part);
            std::fs::rename(&part, &exe).unwrap();
        }
        exe
    })
}
