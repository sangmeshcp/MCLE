//! The on-disk side of `--state-dir`: one writer at a time, atomic replacement, and the
//! previous good file kept for recovery.

use crate::{parse, PersistError, Snapshot, FORMAT};
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const STATE_FILE: &str = "state.json";
const PREVIOUS_FILE: &str = "state.json.prev";
const LOCK_FILE: &str = "lock";

pub struct StateDir {
    path: PathBuf,
    // The operating system releases the lock when this closes, however the process ends.
    _lock: File,
}

pub struct Loaded {
    pub doc: Value,
    /// Why the newest file was not used, when `doc` is the previous one.
    pub recovered: Option<String>,
}

fn private() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    // Directories cannot be opened as files everywhere.
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Writes `tmp`, readable by the owner only, and forces it to disk.
fn write_synced(tmp: &Path, data: &[u8]) -> std::io::Result<()> {
    match std::fs::remove_file(tmp) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut f = private().create_new(true).open(tmp)?;
    f.write_all(data)?;
    f.sync_all()
}

/// Replaces `path` atomically with a file only the owner can read. Parent directories that do
/// not exist are created private too.
pub fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = parent(path);
    create_private_dir(dir)?;
    let tmp = with_suffix(path, &format!(".{}.tmp", std::process::id()));
    let done = write_synced(&tmp, data).and_then(|()| std::fs::rename(&tmp, path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done?;
    sync_dir(dir)
}

enum Read {
    Missing,
    Good(Value),
    Damaged(String),
}

fn read(path: &Path) -> Result<Read, PersistError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Read::Missing),
        Err(e) => return Err(PersistError::Io(e)),
    };
    let doc: Value = match serde_json::from_slice(&bytes) {
        Ok(d) => d,
        Err(e) => return Ok(Read::Damaged(e.to_string())),
    };
    // Another format is a newer release's file, not damage: replacing it would lose it.
    if let Some(f) = doc.get("format").and_then(Value::as_str) {
        if f != FORMAT {
            return Err(PersistError::Format(f.to_string()));
        }
    }
    let ok: Result<Snapshot, _> = parse(doc.clone());
    Ok(match ok {
        Ok(_) => Read::Good(doc),
        Err(e) => Read::Damaged(e.to_string()),
    })
}

impl StateDir {
    /// Creates `path` if needed and takes its lock; fails when another process holds it.
    // `File::try_lock` is newer than the declared `rust-version`, which dependencies already
    // exceed.
    #[allow(clippy::incompatible_msrv)]
    pub fn open(path: &Path) -> std::io::Result<StateDir> {
        create_private_dir(path)?;
        let lock = private()
            .create(true)
            .truncate(false)
            .open(path.join(LOCK_FILE))?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => std::io::Error::new(
                ErrorKind::WouldBlock,
                "another mcle instance is using this state directory",
            ),
            std::fs::TryLockError::Error(e) => e,
        })?;
        Ok(StateDir {
            path: path.to_path_buf(),
            _lock: lock,
        })
    }

    /// The newest readable snapshot; `None` for a directory never saved to. An error means
    /// there is data that cannot be read, which the caller must not overwrite.
    pub fn load(&self) -> Result<Option<Loaded>, PersistError> {
        let current = self.path.join(STATE_FILE);
        let damaged = match read(&current)? {
            Read::Good(doc) => {
                return Ok(Some(Loaded {
                    doc,
                    recovered: None,
                }))
            }
            Read::Missing => None,
            Read::Damaged(why) => Some(why),
        };
        match (read(&self.path.join(PREVIOUS_FILE))?, damaged) {
            (Read::Good(doc), damaged) => {
                let recovered = match damaged {
                    Some(why) => {
                        // Kept for inspection, and out of the way so the next save does not
                        // make it the previous file.
                        let aside = with_suffix(&current, ".corrupt");
                        std::fs::rename(&current, &aside).map_err(PersistError::Io)?;
                        format!(
                            "{} is unreadable ({why}); moved to {}",
                            current.display(),
                            aside.display()
                        )
                    }
                    None => format!("{} is missing", current.display()),
                };
                Ok(Some(Loaded {
                    doc,
                    recovered: Some(recovered),
                }))
            }
            (Read::Missing, None) => Ok(None),
            (_, why) => Err(PersistError::Io(std::io::Error::new(
                ErrorKind::InvalidData,
                format!(
                    "no readable state in {} ({}); move the files away to start empty",
                    self.path.display(),
                    why.unwrap_or_else(|| "only a damaged previous file".into())
                ),
            ))),
        }
    }

    /// Replaces the snapshot. A crash at any point leaves a complete `state.json`.
    pub fn save(&self, data: &[u8]) -> std::io::Result<()> {
        let current = self.path.join(STATE_FILE);
        let tmp = with_suffix(&current, ".tmp");
        write_synced(&tmp, data)?;
        if current.exists() {
            let previous = self.path.join(PREVIOUS_FILE);
            let link = with_suffix(&previous, ".tmp");
            let _ = std::fs::remove_file(&link);
            if std::fs::hard_link(&current, &link).is_err() {
                write_synced(&link, &std::fs::read(&current)?)?;
            }
            std::fs::rename(&link, &previous)?;
        }
        std::fs::rename(&tmp, &current)?;
        sync_dir(&self.path)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(test: &str) -> Tmp {
            let p = std::env::temp_dir().join(format!("mcle-dir-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            Tmp(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn doc(n: u32) -> Vec<u8> {
        json!({"format": FORMAT, "mcle_version": "0", "partitions": [], "n": n})
            .to_string()
            .into_bytes()
    }

    fn loaded(d: &StateDir) -> (u64, bool) {
        let l = d.load().unwrap().unwrap();
        (l.doc["n"].as_u64().unwrap(), l.recovered.is_some())
    }

    #[test]
    fn keeps_the_previous_file_and_recovers_from_it() {
        let t = Tmp::new("recover");
        let d = StateDir::open(&t.0).unwrap();
        assert!(d.load().unwrap().is_none());
        d.save(&doc(1)).unwrap();
        d.save(&doc(2)).unwrap();
        d.save(&doc(3)).unwrap();
        assert_eq!(loaded(&d), (3, false));

        std::fs::write(t.0.join(STATE_FILE), &doc(3)[..10]).unwrap();
        assert_eq!(loaded(&d), (2, true));
        assert!(t.0.join("state.json.corrupt").exists());
        assert_eq!(loaded(&d), (2, true));
        d.save(&doc(4)).unwrap();
        assert_eq!(loaded(&d), (4, false));

        std::fs::write(t.0.join(STATE_FILE), "{").unwrap();
        std::fs::write(t.0.join(PREVIOUS_FILE), "").unwrap();
        assert!(d.load().is_err());
    }

    #[test]
    fn refuses_a_newer_format() {
        let t = Tmp::new("format");
        let d = StateDir::open(&t.0).unwrap();
        d.save(&doc(1)).unwrap();
        d.save(&doc(2)).unwrap();
        std::fs::write(t.0.join(STATE_FILE), r#"{"format": "mcle-state/v9"}"#).unwrap();
        assert!(matches!(d.load(), Err(PersistError::Format(_))));
        assert!(t.0.join(STATE_FILE).exists());
    }

    #[test]
    fn locks_until_dropped_and_writes_private_files() {
        let t = Tmp::new("lock");
        let d = StateDir::open(&t.0).unwrap();
        assert!(StateDir::open(&t.0).is_err());
        d.save(&doc(1)).unwrap();
        d.save(&doc(2)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(t.0.clone()), 0o700);
            for f in [STATE_FILE, PREVIOUS_FILE, LOCK_FILE] {
                assert_eq!(mode(t.0.join(f)), 0o600, "{f}");
            }
        }
        drop(d);
        assert!(StateDir::open(&t.0).is_ok());
    }
}
