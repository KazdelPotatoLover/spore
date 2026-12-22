//! 只管理运行时独占的工作目录。受保护产物按任务隔离，缓存可丢弃。
use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub(super) fn free(path: &Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        let stat = rustix::fs::statvfs(path)?;
        Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Err(ErrorKind::Unsupported.into())
    }
}

fn valid(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_ .".contains(&b))
}

pub struct Workspace {
    root: PathBuf,
    quota: u64,
    reserve: u64,
    used: u64,
    _owner: File,
}

impl Workspace {
    pub fn open(root: &Path, quota: u64, reserve: u64) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        let owner = File::open(&root)?;
        owner.try_lock()?;
        let mut used = 0;
        for dir in fs::read_dir(&root)? {
            let dir = dir?;
            if !dir.file_type()?.is_dir() {
                return Err(ErrorKind::InvalidData.into());
            }
            for entry in fs::read_dir(dir.path())? {
                let entry = entry?;
                if !entry.file_type()?.is_file() {
                    return Err(ErrorKind::InvalidData.into());
                }
                used += entry.metadata()?.len();
            }
        }
        Ok(Self {
            root,
            quota,
            reserve,
            used,
            _owner: owner,
        })
    }
    pub fn used(&self) -> u64 {
        self.used
    }

    fn room(&self, bytes: u64) -> io::Result<bool> {
        Ok(self.used <= self.quota
            && bytes <= self.quota - self.used
            && free(&self.root)?.saturating_sub(self.reserve) >= bytes.max(4096))
    }

    pub fn publish(&mut self, task: &str, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if !valid(task) || !valid(name) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let n = bytes.len() as u64;
        if !self.room(n)?
            && let Ok(cache) = fs::read_dir(self.root.join(".cache"))
        {
            for entry in cache {
                let entry = entry?;
                let size = entry.metadata()?.len();
                fs::remove_file(entry.path())?;
                self.used -= size;
                if self.room(n)? {
                    break;
                }
            }
        }
        self.write(task, name, bytes)
    }

    pub fn cache(&mut self, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if !valid(name) {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.write(".cache", name, bytes)
    }

    fn write(&mut self, dir: &str, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if !self.room(bytes.len() as u64)? {
            return Err(ErrorKind::StorageFull.into());
        }
        let dir = self.root.join(dir);
        if !dir.exists() {
            fs::create_dir(&dir)?;
        }
        if !dir.symlink_metadata()?.is_dir() {
            return Err(ErrorKind::InvalidInput.into());
        }
        let path = dir.join(name);
        let mut tmp = NamedTempFile::new_in(&dir)?;
        tmp.write_all(bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(&path).map_err(|e| e.error)?;
        self.used += bytes.len() as u64;
        File::open(dir)?.sync_all()?;
        Ok(path)
    }
}
