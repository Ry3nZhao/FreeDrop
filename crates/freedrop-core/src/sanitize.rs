//! File name and path hygiene for received data.
//!
//! Names arrive from another device and are therefore hostile input. Paths
//! travel as a list of components (never as a string with separators), every
//! component is cleaned by [`sanitize_component`], and the same rules apply on
//! every platform so that a received tree stays portable.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::{Error, Result};

/// Longest file name we produce, in UTF-8 bytes (also below the 255 UTF-16
/// unit limit of NTFS because UTF-16 units never outnumber UTF-8 bytes).
pub const MAX_COMPONENT_BYTES: usize = 200;
/// Deepest directory nesting accepted inside one item.
pub const MAX_DEPTH: usize = 32;

const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "COM0", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6",
    "LPT7", "LPT8", "LPT9",
];

/// Clean one path component.
///
/// * `""`, `"."` and `".."` are rejected outright: they only show up when
///   someone attempts a traversal.
/// * Path separators, drive colons, control characters and characters that
///   are illegal on Windows are replaced with `_`.
/// * Trailing dots and spaces (silently dropped by Windows) are removed.
/// * Windows device names (`CON`, `NUL`, `COM1`, ...) get a `_` prefix.
/// * Over-long names are shortened while keeping the extension.
pub fn sanitize_component(raw: &str) -> Result<String> {
    if raw.is_empty() || raw == "." || raw == ".." {
        return Err(Error::UnsafePath(format!("illegal path component {raw:?}")));
    }

    let mut cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    let trimmed_len = cleaned.trim_end_matches(['.', ' ']).len();
    cleaned.truncate(trimmed_len);
    let leading = cleaned.len() - cleaned.trim_start_matches(' ').len();
    cleaned.drain(..leading);
    if cleaned.is_empty() {
        cleaned.push('_');
    }

    let stem = cleaned.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        cleaned.insert(0, '_');
    }

    Ok(shorten(&cleaned, MAX_COMPONENT_BYTES))
}

/// Clean every component of a relative path and enforce the depth limit.
pub fn sanitize_rel_path(components: &[String]) -> Result<Vec<String>> {
    if components.len() > MAX_DEPTH {
        return Err(Error::UnsafePath(format!(
            "path is nested deeper than {MAX_DEPTH} levels"
        )));
    }
    components.iter().map(|c| sanitize_component(c)).collect()
}

/// Shorten `name` to at most `max` bytes, keeping the extension if possible.
fn shorten(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    let ext = if ext.len() > 20 { "" } else { ext };
    let budget = max.saturating_sub(ext.len()).max(1);
    let mut end = budget.min(stem.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = stem[..end].trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out.push('_');
    }
    out.push_str(ext);
    out
}

/// Split `"photo.tar.gz"` into `("photo.tar", ".gz")`. Dot files such as
/// `".bashrc"` have no extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(idx) if idx > 0 => name.split_at(idx),
        _ => (name, ""),
    }
}

/// The `n`-th alternative for a taken name: `"a.txt"` -> `"a (1).txt"`.
pub fn numbered_name(name: &str, n: u32) -> String {
    let (stem, ext) = split_extension(name);
    let suffix = format!(" ({n})");
    let stem = shorten(
        stem,
        MAX_COMPONENT_BYTES.saturating_sub(ext.len() + suffix.len()),
    );
    format!("{stem}{suffix}{ext}")
}

/// Case-insensitive comparison key (Windows and default macOS volumes fold
/// case, so we treat names differing only in case as the same name
/// everywhere).
fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// Maps the sender's relative paths of one item to safe, collision-free
/// relative paths.
///
/// Directories keep a stable mapping (the same source directory always maps
/// to the same target directory); two distinct source names that collide
/// after cleaning or case folding get distinct targets.
#[derive(Default)]
pub struct PathMapper {
    /// Source directory path -> mapped relative path.
    dirs: HashMap<Vec<String>, PathBuf>,
    /// Mapped directory -> names (case folded) already used inside it.
    used: HashMap<PathBuf, HashSet<String>>,
}

impl PathMapper {
    pub fn new() -> Self {
        Self::default()
    }

    /// Map a source directory, creating mappings for its ancestors as needed.
    pub fn map_dir(&mut self, source: &[String]) -> Result<PathBuf> {
        if source.len() > MAX_DEPTH {
            return Err(Error::UnsafePath(format!(
                "path is nested deeper than {MAX_DEPTH} levels"
            )));
        }
        if source.is_empty() {
            return Ok(PathBuf::new());
        }
        if let Some(mapped) = self.dirs.get(source) {
            return Ok(mapped.clone());
        }
        let parent = self.map_dir(&source[..source.len() - 1])?;
        let name = self.claim(&parent, &source[source.len() - 1])?;
        let mapped = parent.join(name);
        self.dirs.insert(source.to_vec(), mapped.clone());
        Ok(mapped)
    }

    /// Map a source file. Every call yields a fresh target, so a sender that
    /// repeats a path cannot overwrite an earlier file of the same transfer.
    pub fn map_file(&mut self, source: &[String]) -> Result<PathBuf> {
        let Some((last, parents)) = source.split_last() else {
            return Err(Error::UnsafePath("file entry without a name".into()));
        };
        if source.len() > MAX_DEPTH {
            return Err(Error::UnsafePath(format!(
                "path is nested deeper than {MAX_DEPTH} levels"
            )));
        }
        let parent = self.map_dir(parents)?;
        let name = self.claim(&parent, last)?;
        Ok(parent.join(name))
    }

    fn claim(&mut self, parent: &Path, raw: &str) -> Result<String> {
        let clean = sanitize_component(raw)?;
        let used = self.used.entry(parent.to_path_buf()).or_default();
        let mut candidate = clean.clone();
        let mut n = 0;
        while !used.insert(fold(&candidate)) {
            n += 1;
            candidate = numbered_name(&clean, n);
        }
        Ok(candidate)
    }
}

/// Join already sanitised relative path onto `root`, double-checking that
/// the result cannot leave `root`.
pub fn safe_join(root: &Path, relative: &Path) -> Result<PathBuf> {
    use std::path::Component;
    for component in relative.components() {
        match component {
            Component::Normal(_) => {}
            other => {
                return Err(Error::UnsafePath(format!(
                    "unexpected path component {other:?}"
                )));
            }
        }
    }
    let joined = root.join(relative);
    if !joined.starts_with(root) {
        return Err(Error::UnsafePath(
            "path escapes the target directory".into(),
        ));
    }
    Ok(joined)
}

/// What kind of slot [`reserve_unique`] should create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    File,
    Dir,
}

/// Atomically reserve a name inside `dir` that does not exist yet, trying
/// `name`, `name (1)`, `name (2)`, ... The slot is created (empty file or
/// empty directory) so that concurrent transfers cannot pick the same name,
/// and an existing file is never overwritten.
pub fn reserve_unique(dir: &Path, name: &str, slot: Slot) -> Result<PathBuf> {
    let clean = sanitize_component(name)?;
    for n in 0..10_000u32 {
        let candidate = if n == 0 {
            clean.clone()
        } else {
            numbered_name(&clean, n)
        };
        let path = dir.join(&candidate);
        let attempt = match slot {
            Slot::File => fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map(|_| ()),
            Slot::Dir => fs::create_dir(&path),
        };
        match attempt {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            // Windows reports a name clash with a directory as "access denied".
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied && path.exists() => continue,
            Err(err) => return Err(err.into()),
        }
    }
    Err(Error::Storage(format!(
        "could not find a free name for {name:?} in {}",
        dir.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> String {
        text.to_string()
    }

    #[test]
    fn traversal_components_are_rejected() {
        for bad in ["", ".", ".."] {
            assert!(sanitize_component(bad).is_err(), "{bad:?}");
        }
        assert!(sanitize_rel_path(&[s("a"), s(".."), s("b")]).is_err());
        let mut mapper = PathMapper::new();
        assert!(mapper.map_file(&[s(".."), s("evil.txt")]).is_err());
        assert!(mapper.map_file(&[s("ok"), s("..")]).is_err());
        assert!(mapper.map_file(&[]).is_err());
    }

    #[test]
    fn separators_and_drive_letters_are_neutralised() {
        assert_eq!(
            sanitize_component("../../etc/passwd").unwrap(),
            ".._.._etc_passwd"
        );
        assert_eq!(
            sanitize_component("..\\..\\boot.ini").unwrap(),
            ".._.._boot.ini"
        );
        assert_eq!(sanitize_component("C:\\Windows").unwrap(), "C__Windows");
        assert_eq!(sanitize_component("/etc/shadow").unwrap(), "_etc_shadow");
        assert_eq!(sanitize_component("a\0b\n").unwrap(), "a_b_");
        assert_eq!(sanitize_component("what?*.txt").unwrap(), "what__.txt");
        // Alternate data stream syntax must not survive.
        assert_eq!(
            sanitize_component("file.txt:hidden").unwrap(),
            "file.txt_hidden"
        );
    }

    #[test]
    fn windows_quirks_are_handled() {
        assert_eq!(sanitize_component("report.txt. . ").unwrap(), "report.txt");
        assert_eq!(sanitize_component("...").unwrap(), "_");
        assert_eq!(sanitize_component("   ").unwrap(), "_");
        assert_eq!(sanitize_component("CON").unwrap(), "_CON");
        assert_eq!(sanitize_component("nul.txt").unwrap(), "_nul.txt");
        assert_eq!(sanitize_component("Com1.tar.gz").unwrap(), "_Com1.tar.gz");
        assert_eq!(sanitize_component("console.log").unwrap(), "console.log");
        assert_eq!(sanitize_component(" leading").unwrap(), "leading");
    }

    #[test]
    fn long_names_keep_their_extension() {
        let long = format!("{}.jpeg", "é".repeat(300));
        let cleaned = sanitize_component(&long).unwrap();
        assert!(cleaned.len() <= MAX_COMPONENT_BYTES);
        assert!(cleaned.ends_with(".jpeg"));
        assert!(cleaned.starts_with('é'));
    }

    #[test]
    fn unicode_names_pass_through() {
        assert_eq!(
            sanitize_component("照片 2026.jpg").unwrap(),
            "照片 2026.jpg"
        );
        assert_eq!(sanitize_component(".gitignore").unwrap(), ".gitignore");
    }

    #[test]
    fn numbered_names_go_before_the_extension() {
        assert_eq!(numbered_name("a.txt", 1), "a (1).txt");
        assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered_name("Makefile", 3), "Makefile (3)");
        assert_eq!(numbered_name(".env", 1), ".env (1)");
        let long = format!("{}.bin", "x".repeat(400));
        assert!(
            numbered_name(&sanitize_component(&long).unwrap(), 12).len() <= MAX_COMPONENT_BYTES
        );
    }

    #[test]
    fn mapper_separates_colliding_names() {
        let mut mapper = PathMapper::new();
        let a = mapper.map_file(&[s("Docs"), s("a.txt")]).unwrap();
        let b = mapper.map_file(&[s("Docs"), s("A.TXT")]).unwrap();
        let c = mapper.map_file(&[s("Docs"), s("a.txt")]).unwrap();
        assert_eq!(a, Path::new("Docs").join("a.txt"));
        assert_eq!(b, Path::new("Docs").join("A (1).TXT"));
        assert_eq!(c, Path::new("Docs").join("a (2).txt"));

        // Two source directories that differ only by case stay separate but stable.
        let d1 = mapper.map_dir(&[s("docs")]).unwrap();
        let d2 = mapper.map_dir(&[s("docs")]).unwrap();
        assert_eq!(d1, d2);
        assert_eq!(d1, PathBuf::from("docs (1)"));
        assert_eq!(mapper.map_dir(&[s("Docs")]).unwrap(), PathBuf::from("Docs"));

        // Names that only collide after cleaning.
        let e = mapper.map_file(&[s("a:b")]).unwrap();
        let f = mapper.map_file(&[s("a?b")]).unwrap();
        assert_eq!(e, PathBuf::from("a_b"));
        assert_eq!(f, PathBuf::from("a_b (1)"));
    }

    #[test]
    fn mapper_enforces_depth() {
        let mut mapper = PathMapper::new();
        let deep: Vec<String> = (0..=MAX_DEPTH).map(|i| format!("d{i}")).collect();
        assert!(mapper.map_file(&deep).is_err());
        assert!(mapper.map_dir(&deep).is_err());
    }

    #[test]
    fn safe_join_refuses_escapes() {
        let root = Path::new("/tmp/root");
        assert!(safe_join(root, Path::new("a/b.txt")).is_ok());
        assert!(safe_join(root, Path::new("../x")).is_err());
        assert!(safe_join(root, Path::new("/etc/passwd")).is_err());
        assert!(safe_join(root, Path::new("a/../../x")).is_err());
    }

    #[test]
    fn reserve_unique_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"original").unwrap();
        let first = reserve_unique(dir.path(), "a.txt", Slot::File).unwrap();
        let second = reserve_unique(dir.path(), "a.txt", Slot::File).unwrap();
        assert_eq!(first.file_name().unwrap(), "a (1).txt");
        assert_eq!(second.file_name().unwrap(), "a (2).txt");
        assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"original");

        fs::create_dir(dir.path().join("Trip")).unwrap();
        let folder = reserve_unique(dir.path(), "Trip", Slot::Dir).unwrap();
        assert_eq!(folder.file_name().unwrap(), "Trip (1)");
        assert!(folder.is_dir());
        // A file wanting the name of an existing directory also moves aside.
        let file = reserve_unique(dir.path(), "Trip", Slot::File).unwrap();
        assert_eq!(file.file_name().unwrap(), "Trip (2)");

        assert!(reserve_unique(dir.path(), "..", Slot::File).is_err());
    }
}
