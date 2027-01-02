//! Files MCLE hands to a container: a private directory of this process whose mounted parts the
//! container's own user can read.

use mcle_runtime::container;
use mcle_sdk::traits::Mount;
use std::path::{Component, Path, PathBuf};

/// The most bytes one workload is given.
pub const MAX_STAGED: usize = 256 * 1024 * 1024;

/// Removed with everything in it when dropped.
#[derive(Debug)]
pub struct Staged {
    root: PathBuf,
}

#[cfg(unix)]
fn mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn mode(_: &Path, _: u32) -> std::io::Result<()> {
    Ok(())
}

/// Whether `name` is a relative path that stays inside its directory.
fn inside(name: &str) -> bool {
    !name.is_empty()
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

impl Staged {
    pub fn new() -> Result<Staged, String> {
        // Only this user can enter the root; the mounted directory below it is readable, as a
        // container runs as its image's own user.
        let root = container::scratch("mcle-staged").map_err(|e| e.to_string())?;
        Ok(Staged { root })
    }

    /// A directory under the root, made if needed.
    pub fn dir(&self, name: &str) -> Result<PathBuf, String> {
        if !inside(name) {
            return Err(format!("`{name}` is not a directory name"));
        }
        let mut at = self.root.clone();
        for part in Path::new(name).components() {
            at.push(part);
            if !at.is_dir() {
                std::fs::create_dir(&at).map_err(|e| e.to_string())?;
                mode(&at, 0o755).map_err(|e| e.to_string())?;
            }
        }
        Ok(at)
    }

    /// Writes `content` at `path` (relative, `/` separated) under the directory `dir`.
    pub fn write(&self, dir: &str, path: &str, content: &[u8]) -> Result<(), String> {
        if !inside(path) {
            return Err(format!(
                "`{path}` would leave the directory it is written to"
            ));
        }
        let full = format!("{dir}/{path}");
        if let Some((parent, _)) = full.rsplit_once('/') {
            self.dir(parent)?;
        }
        let at = self.root.join(&full);
        std::fs::write(&at, content).map_err(|e| e.to_string())?;
        mode(&at, 0o644).map_err(|e| e.to_string())
    }

    pub fn mount(&self, dir: &str, target: &str, read_only: bool) -> Result<Mount, String> {
        let source = self.dir(dir)?;
        if !read_only {
            // The container's user is not this one and must write here.
            mode(&source, 0o777).map_err(|e| e.to_string())?;
        }
        Ok(Mount {
            source,
            target: target.to_string(),
            read_only,
        })
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.root) {
            tracing::debug!("removing a staged directory: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_written_outside_and_everything_goes_with_it() {
        let s = Staged::new().unwrap_or_else(|e| panic!("{e}"));
        assert!(s.write("files", "../x", b"").is_err());
        assert!(s.write("files", "/etc/x", b"").is_err());
        assert!(s.write("files", "a/b.py", b"print(1)").is_ok());
        let root = s.root.clone();
        assert!(root.join("files/a/b.py").is_file());
        drop(s);
        assert!(!root.exists());
    }
}
