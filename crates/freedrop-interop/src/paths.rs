//! Where received files go.
//!
//! Foreign protocols send names as strings, sometimes with `/` separated
//! folders. Every name is hostile input: it is split into components and
//! cleaned with the same rules the FreeDrop core uses
//! (`freedrop_core::sanitize`), top-level names never overwrite anything in
//! the download folder, and nothing can escape it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use freedrop_core::sanitize::{PathMapper, Slot, reserve_unique, safe_join};

use crate::Result;

/// Places the files of one incoming transfer.
pub(crate) struct Placer {
    root: PathBuf,
    /// Top-level folder name as sent -> (reserved folder, mapper inside it).
    folders: HashMap<String, (PathBuf, PathMapper)>,
}

impl Placer {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            folders: HashMap::new(),
        }
    }

    /// Reserve a path for a file called `name` (`a/b/c.txt` allowed). The
    /// file is created empty; parent folders are created.
    pub fn place(&mut self, name: &str) -> Result<PathBuf> {
        let components: Vec<String> = name
            .split(['/', '\\'])
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect();
        match components.as_slice() {
            [] => Err(crate::Error::UnsafePath("empty file name".into())),
            [single] => {
                std::fs::create_dir_all(&self.root)?;
                Ok(reserve_unique(&self.root, single, Slot::File)?)
            }
            [top, rest @ ..] => {
                if !self.folders.contains_key(top) {
                    std::fs::create_dir_all(&self.root)?;
                    let dir = reserve_unique(&self.root, top, Slot::Dir)?;
                    self.folders.insert(top.clone(), (dir, PathMapper::new()));
                }
                let (dir, mapper) = self.folders.get_mut(top).expect("inserted above");
                let relative = mapper.map_file(rest)?;
                let path = safe_join(dir, &relative)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                Ok(path)
            }
        }
    }

    /// The top-level entries created so far (files are reported by the
    /// caller; this gives the folders).
    pub fn folders(&self) -> Vec<PathBuf> {
        self.folders.values().map(|(dir, _)| dir.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_and_never_escape() {
        let dir = tempfile::tempdir().unwrap();
        let mut placer = Placer::new(dir.path());
        let a = placer.place("a.txt").unwrap();
        let b = placer.place("a.txt").unwrap();
        assert_ne!(a, b);
        assert!(placer.place("../x").is_err());
        let c = placer.place("folder/sub/c.txt").unwrap();
        assert!(c.starts_with(dir.path().join("folder")));
        let d = placer.place("folder/sub/c.txt").unwrap();
        assert_ne!(c, d);
        assert!(placer.place("folder/../../evil").is_err());
        let e = placer.place("C:\\Windows\\x.dll").unwrap();
        assert!(e.starts_with(dir.path()));
        assert_eq!(placer.folders().len(), 2);
    }
}
