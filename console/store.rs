//! 本机单用户资料库。每次只替换一个会话，附件只落文件名。
use rusqlite::Connection;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub struct Store {
    db: Connection,
    pub root: PathBuf,
    _lock: fs::File,
}
const ERROR: &str = "本地资料库读写失败，请检查权限及剩余空间";
impl Store {
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(path).map_err(|_| ERROR)?;
        let root = path.canonicalize().map_err(|_| ERROR)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root.metadata().map_err(|_| ERROR)?.permissions().mode() & 0o077 != 0 {
                return Err("请使用仅本人可访问的资料库目录（权限 700）");
            }
        }
        let lock = fs::File::create(root.join("workbench.lock")).map_err(|_| ERROR)?;
        lock.try_lock()
            .map_err(|_| "工作台资料库正在使用，请先关闭原实例或指定其他 SPORE_DATA_DIR")?;
        let db = Connection::open(root.join("workbench.sqlite3")).map_err(|_| ERROR)?;
        db.execute_batch("PRAGMA secure_delete=ON; CREATE TABLE IF NOT EXISTS items (id TEXT UNIQUE NOT NULL, data TEXT NOT NULL);").map_err(|_|ERROR)?;
        Ok(Self {
            db,
            root,
            _lock: lock,
        })
    }
    pub fn put(&self, id: &str, item: &impl Serialize) -> Result<(), &'static str> {
        let data = serde_json::to_string(item).map_err(|_| ERROR)?;
        self.db
            .execute(
                "INSERT OR REPLACE INTO items(id,data) VALUES (?1,?2)",
                (id, data),
            )
            .map_err(|_| ERROR)?;
        Ok(())
    }
    pub fn clear_chats(&self) -> Result<(), &'static str> {
        self.db
            .execute("DELETE FROM items WHERE id<>'catalog'", [])
            .map_err(|_| ERROR)?;
        Ok(())
    }
    pub fn remove(&self, id: &str) -> Result<(), &'static str> {
        self.db
            .execute("DELETE FROM items WHERE id=?1", [id])
            .map_err(|_| ERROR)?;
        Ok(())
    }
    pub fn read<T: DeserializeOwned>(&self, catalog: bool) -> Result<Vec<T>, &'static str> {
        let mut stmt = self
            .db
            .prepare("SELECT data FROM items WHERE (id='catalog')=?1 ORDER BY rowid DESC")
            .map_err(|_| ERROR)?;
        stmt.query_map([catalog], |row| row.get::<_, String>(0))
            .map_err(|_| ERROR)?
            .map(|r| {
                serde_json::from_str(&r.map_err(|_| ERROR)?)
                    .map_err(|_| "本地资料格式不兼容，未覆盖原记录")
            })
            .collect()
    }
}

#[test]
fn reopen_in_order_and_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("db");
    let db = Store::open(&path).unwrap();
    assert!(Store::open(&path).is_err());
    db.put("catalog", &true).unwrap();
    db.put("a", &1).unwrap();
    db.put("b", &2).unwrap();
    db.put("a", &3).unwrap();
    drop(db);
    let db = Store::open(&path).unwrap();
    assert_eq!(db.root, path.canonicalize().unwrap());
    assert_eq!(db.read::<i32>(false).unwrap(), [3, 2]);
    db.remove("a").unwrap();
    assert_eq!(db.read::<i32>(false).unwrap(), [2]);
    assert_eq!(db.read::<bool>(true).unwrap(), [true]);
}
