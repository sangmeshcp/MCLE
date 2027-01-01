//! Local files a seed names: object contents and function code.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Lambda's unpacked limit, the smallest among the clouds that document one.
const MAX_CODE: u64 = 262_144_000;

/// Where relative paths start. A document sent over HTTP has no such place, and must not
/// name files on the server.
#[derive(Clone, Copy)]
pub struct Files<'a>(pub Option<&'a Path>);

impl Files<'_> {
    fn path(&self, name: &str) -> Result<PathBuf> {
        match self.0 {
            Some(dir) => Ok(dir.join(name)),
            None => bail!("`{name}`: only a seed file can name local files"),
        }
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let path = self.path(name)?;
        std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
    }

    /// Function code as a zip: `source` is a directory, or a zip file already.
    pub fn code(&self, source: &str) -> Result<Vec<u8>> {
        let path = self.path(source)?;
        if !path.is_dir() {
            let code = self.read(source)?;
            if !mcle_runtime::zip::is_zip(&code) {
                bail!("{} is neither a directory nor a zip file", path.display());
            }
            if mcle_runtime::zip::too_large(&code, MAX_CODE as usize) {
                bail!("the code is larger than {} MB", MAX_CODE >> 20);
            }
            return Ok(code);
        }
        let mut entries = Vec::new();
        collect(&path, "", &mut entries, &mut 0)
            .with_context(|| format!("packing {}", path.display()))?;
        if entries.is_empty() {
            bail!("{} holds no files", path.display());
        }
        if entries.len() > usize::from(u16::MAX) {
            bail!("{} holds too many files", path.display());
        }
        let refs: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(n, d)| (n.as_str(), d.as_slice()))
            .collect();
        Ok(mcle_runtime::zip::stored(&refs))
    }
}

fn collect(
    dir: &Path,
    prefix: &str,
    out: &mut Vec<(String, Vec<u8>)>,
    size: &mut u64,
) -> Result<()> {
    let mut entries = std::fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name();
        let Some(name) = name.to_str() else {
            bail!("the file name {} is not UTF-8", e.path().display());
        };
        let name = format!("{prefix}{name}");
        // Links to files are followed; links to directories could loop.
        let meta = std::fs::metadata(e.path())?;
        if meta.is_file() {
            *size += meta.len();
            if *size > MAX_CODE {
                bail!("the code is larger than {} MB", MAX_CODE >> 20);
            }
            out.push((name, std::fs::read(e.path())?));
        } else if e.file_type()?.is_symlink() {
            bail!("{} links to a directory", e.path().display());
        } else if meta.is_dir() {
            collect(&e.path(), &format!("{name}/"), out, size)?;
        }
    }
    Ok(())
}
