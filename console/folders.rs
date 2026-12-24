//! 只读选择器：一次列一层目录名，不读文件正文，不保存浏览记录或改变项目权限。
use super::catalog::{browse_root, directory};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const PAGE: usize = 128;
const UNAVAILABLE: &str = "无法打开此文件夹。请检查目录是否存在、可读且在可选范围内。";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Query {
    path: PathBuf,
    #[serde(default)]
    filter: String,
    #[serde(default)]
    after: String,
}

#[derive(Serialize)]
pub(super) struct Page {
    path: PathBuf,
    root: PathBuf,
    selectable: bool,
    // “本机”页返回可浏览的入口路径；其余页只返回子目录名。
    folders: Vec<String>,
    more: bool,
}

fn locations(db: &Path) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::home_dir() {
        roots.push(home);
    }
    // WSL 默认将 Windows 盘符挂载到 /mnt/<字母>。不枚举用户目录的内容。
    if let Ok(mounts) = fs::read_dir("/mnt") {
        let mut drives = mounts
            .flatten()
            .map(|item| item.path())
            .filter(|path| {
                browse_root(path, db).as_ref() == Some(path)
                    && path.symlink_metadata().is_ok_and(|m| m.is_dir())
            })
            .collect::<Vec<_>>();
        drives.sort();
        if drives.iter().any(|p| p == Path::new("/mnt/c")) {
            roots.push("/mnt/c/Users".into());
        }
        roots.extend(drives);
    }
    roots.push("/tmp".into());
    roots
        .into_iter()
        .filter(|p| browse_root(p, db).is_some() && p.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .filter_map(|p| p.into_os_string().into_string().ok())
        .collect()
}

// Linux/WSL 将遍历固定到已经打开的目录，拒绝任意层级的符号链接。
#[cfg(target_os = "linux")]
fn children(path: &Path) -> std::io::Result<fs::ReadDir> {
    use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
    use std::os::fd::AsRawFd;
    let fd = openat2(
        CWD,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?;
    fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn children(path: &Path) -> std::io::Result<fs::ReadDir> {
    fs::read_dir(path)
}

pub(super) fn list(query: Query, db: &Path) -> Result<Page, &'static str> {
    let Query {
        path,
        filter,
        after,
    } = query;
    if path.as_os_str().is_empty() {
        return Ok(Page {
            path,
            root: PathBuf::new(),
            selectable: false,
            folders: locations(db),
            more: false,
        });
    }
    let root = browse_root(&path, db).ok_or(UNAVAILABLE)?;
    if path.as_os_str().len() > 4096
        || filter.len() > 384
        || after.len() > 1024
        || path.to_string_lossy().contains(['\\', '\0'])
        || !path.canonicalize().is_ok_and(|p| p == path)
    {
        return Err(UNAVAILABLE);
    }
    let filter = filter.to_lowercase();
    let mut names = BTreeSet::new();
    let mut more = false;
    for item in children(&path).map_err(|_| UNAVAILABLE)? {
        let entry = item.map_err(|_| UNAVAILABLE)?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name <= after
            || name.starts_with('.')
            || name.contains('\\')
            || name.trim() != name
            || name.chars().any(char::is_control)
            || (!filter.is_empty() && !name.to_lowercase().contains(&filter))
            || !entry.file_type().is_ok_and(|t| t.is_dir())
            || browse_root(&path.join(&name), db).is_none()
        {
            continue;
        }
        // 按名字续页，不因大目录将所有条目常驻内存。
        names.insert(name);
        if names.len() > PAGE {
            names.pop_last();
            more = true;
        }
    }
    let selectable = directory(&path, db).is_ok_and(|p| p == path);
    Ok(Page {
        path,
        root,
        selectable,
        folders: names.into_iter().collect(),
        more,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_pages_and_navigation_do_not_bypass_project_rules() {
        let tmp = tempfile::Builder::new().prefix("spore").tempdir().unwrap();
        let dir = tmp.path();
        let db = dir.join("store");
        let folder = dir.join("仓库");
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::create_dir(folder.join("分享资料")).unwrap();
        let page = |path: &Path, filter: &str, after: &str| {
            list(
                Query {
                    path: path.into(),
                    filter: filter.into(),
                    after: after.into(),
                },
                &db,
            )
            .unwrap()
        };
        let repo = page(&folder, "", "");
        assert!(!repo.selectable);
        assert_eq!(repo.folders, ["分享资料"]);
        let empty = page(&folder.join("分享资料"), "", "");
        assert!(empty.folders.is_empty() && empty.selectable);
        fs::write(folder.join("分享资料/.env"), []).unwrap();
        assert!(!page(&folder.join("分享资料"), "", "").selectable);
        for n in 0..=PAGE {
            fs::create_dir(dir.join(format!("Docs {n:03}"))).unwrap();
        }
        let first = page(dir, "docs", "");
        assert!(first.more);
        assert_eq!(first.folders.len(), PAGE);
        let second = page(dir, "DOCS", first.folders.last().unwrap());
        assert!(!second.more);
        assert_eq!(second.folders, [format!("Docs {PAGE:03}")]);
        assert!(page(dir, "分享资料", "").folders.is_empty());
    }

    #[test]
    fn only_known_mounts_and_non_private_paths_are_navigable() {
        let db = Path::new("/tmp/spore/db");
        for path in [
            "/mnt",
            "/mnt/wsl",
            "/mnt/c/WINDOWS/System32",
            "/mnt/c/Users/test/AppData",
            "/mnt/c/Program Files",
            "/mnt/c/$Recycle.Bin",
            "/tmp/spore/db/private",
            "/tmp/foo/../bar",
            "/tmp/.hidden/docs",
        ] {
            assert!(browse_root(Path::new(path), db).is_none(), "{path}");
        }
        for path in [
            "/mnt/c",
            "/mnt/c/Users",
            "/mnt/c/Users/test",
            "/mnt/c/Users/test/文档",
        ] {
            assert_eq!(
                browse_root(Path::new(path), db).unwrap(),
                Path::new("/mnt/c")
            );
        }
    }
}
