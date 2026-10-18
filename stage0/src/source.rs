//! Source files of a module. A module is one `.lu` file or a directory of
//! them; every file gets a distinct range of global byte offsets, so a span
//! identifies its file.

use std::path::Path;

pub struct SourceFile {
    /// The path shown in diagnostics and panics.
    pub path: String,
    pub src: String,
    /// Global offset of the first byte of this file.
    pub base: usize,
}

pub struct SourceMap {
    pub files: Vec<SourceFile>,
}

impl SourceMap {
    /// Loads a `.lu` file, or every `.lu` file in a directory (sorted by name).
    pub fn load(path: &Path) -> Result<SourceMap, String> {
        let paths = if path.is_dir() {
            let mut paths: Vec<_> = std::fs::read_dir(path)
                .map_err(|e| format!("error: cannot read `{}`: {e}", path.display()))?
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "lu"))
                .collect();
            paths.sort();
            if paths.is_empty() {
                return Err(format!("error: `{}` contains no `.lu` files", path.display()));
            }
            paths
        } else {
            if path.extension().and_then(|e| e.to_str()) != Some("lu") {
                return Err(format!("error: `{}` is not a `.lu` file", path.display()));
            }
            vec![path.to_path_buf()]
        };
        let mut map = SourceMap { files: Vec::new() };
        for p in paths {
            let src = std::fs::read_to_string(&p).map_err(|e| format!("error: cannot read `{}`: {e}", p.display()))?;
            map.add(p.display().to_string(), src);
        }
        Ok(map)
    }

    #[cfg(test)]
    pub fn single(path: &str, src: &str) -> SourceMap {
        let mut map = SourceMap { files: Vec::new() };
        map.add(path.to_string(), src.to_string());
        map
    }

    /// The global offset the next file would start at.
    pub fn next_base(&self) -> usize {
        self.files.last().map(|f| f.base + f.src.len() + 1).unwrap_or(0)
    }

    pub fn add(&mut self, path: String, src: String) {
        // Leave a one-byte gap so that end-of-file spans stay inside their file.
        let base = self.files.last().map(|f| f.base + f.src.len() + 1).unwrap_or(0);
        self.files.push(SourceFile { path, src, base });
    }

    /// The index of the file containing a global offset.
    pub fn file_index(&self, offset: usize) -> usize {
        self.files.iter().rposition(|f| f.base <= offset).unwrap_or(0)
    }

    pub fn file(&self, offset: usize) -> &SourceFile {
        &self.files[self.file_index(offset)]
    }
}
