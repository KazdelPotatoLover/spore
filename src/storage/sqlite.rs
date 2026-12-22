//! 一个 Store 对应一条写连接，事务内不等待网络或模型。
use super::workspace::free;
use rusqlite::{Connection, Result, TransactionBehavior, params};
use std::path::PathBuf;
use std::{path::Path, time::Duration};

pub struct Store {
    pub(crate) db: Connection,
    path: PathBuf,
    wal_limit: u64,
    reserve: u64,
    _owner: std::fs::File,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Disposition {
    New,
    Existing,
}

#[derive(Clone, Copy)]
pub struct Intent<'a> {
    pub run: &'a str,
    pub task: &'a str,
    pub kind: &'a str,
    pub key: &'a str,
    pub reserve: i64,
    pub progress: &'a str,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let owner = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(io_error)?;
        owner.try_lock().map_err(|e| io_error(e.into()))?;
        let path = path.canonicalize().map_err(io_error)?;
        ensure_free(&path, 2_000_000_000)?;
        let mut db = Connection::open(&path)?;
        db.busy_timeout(Duration::from_millis(500))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA wal_autocheckpoint=256; PRAGMA journal_size_limit=4194304;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let migrations = [
            include_str!("../../migrations/001_core.sql"),
            include_str!("../../migrations/002_leases.sql"),
        ];
        let version = tx.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))? as usize;
        for sql in migrations
            .get(version..)
            .ok_or(rusqlite::Error::InvalidQuery)?
        {
            tx.execute_batch(sql)?;
        }
        tx.commit()?;
        let mut store = Self {
            db,
            path,
            wal_limit: 0,
            reserve: 0,
            _owner: owner,
        };
        store.disk_limits(3_000_000_000, 1_000_000_000, 2_000_000_000)?;
        Ok(store)
    }

    pub fn disk_limits(&mut self, main: u64, wal: u64, reserve: u64) -> Result<()> {
        let size = self
            .db
            .query_row("PRAGMA page_size", [], |r| r.get::<_, u32>(0))?;
        let max = main / u64::from(size);
        if max == 0 || wal == 0 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let pages = self
            .db
            .query_row(&format!("PRAGMA max_page_count={max}"), [], |r| {
                r.get::<_, u32>(0)
            })?;
        if u64::from(pages) > max {
            return Err(io_error(std::io::ErrorKind::StorageFull.into()));
        }
        self.wal_limit = wal;
        self.reserve = reserve;
        Ok(())
    }

    pub fn checkpoint(&self) -> Result<bool> {
        self.db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok(row.get::<_, i64>(0)? == 0)
            })
    }

    pub(crate) fn before_write(&self) -> Result<()> {
        let mut wal = self.path.as_os_str().to_os_string();
        wal.push("-wal");
        match std::fs::metadata(wal) {
            Ok(info) if info.len() >= self.wal_limit && !self.checkpoint()? => {
                return Err(io_error(std::io::ErrorKind::WouldBlock.into()));
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io_error(e)),
            _ => {}
        }
        ensure_free(&self.path, self.reserve)
    }

    pub fn start(
        &mut self,
        run: &str,
        deadline_ms: i64,
        budget: i64,
        tasks: &[&str],
    ) -> Result<()> {
        self.before_write()?;
        let tx = self.db.transaction()?;
        tx.execute(
            "INSERT INTO runs(id,deadline_ms,budget) VALUES(?,?,?)",
            params![run, deadline_ms, budget],
        )?;
        for task in tasks {
            tx.execute("INSERT INTO tasks(run_id,id) VALUES(?,?)", [run, task])?;
        }
        tx.commit()
    }

    /// 只有 New 且提交成功才新建操作；重放不会覆盖现有进度。
    pub fn prepare(&mut self, i: Intent<'_>) -> Result<Disposition> {
        self.before_write()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO operations(run_id,task_id,kind,business_key,reserved)
            VALUES(?,?,?,?,?) ON CONFLICT(run_id,kind,business_key) DO NOTHING",
            params![i.run, i.task, i.kind, i.key, i.reserve],
        )?;
        if changed == 0 {
            tx.query_row("SELECT 1 FROM operations WHERE run_id=? AND kind=? AND business_key=? AND task_id=?",[i.run,i.kind,i.key,i.task],|_|Ok(()))?;
            return Ok(Disposition::Existing);
        }
        let n=tx.execute("UPDATE tasks SET revision=revision+1,progress=? WHERE run_id=? AND id=? AND state NOT IN ('completed','cancelled','failed')",[i.progress,i.run,i.task])?;
        if n != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let n = tx.execute(
            "UPDATE runs SET reserved=reserved+? WHERE id=? AND state='running'",
            params![i.reserve, i.run],
        )?;
        if n != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.commit()?;
        Ok(Disposition::New)
    }

    pub fn progress(&self, run: &str, task: &str) -> Result<(String, i64)> {
        self.db.query_row(
            "SELECT progress,revision FROM tasks WHERE run_id=? AND id=?",
            [run, task],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    }
    /// 总额、在途预留、已结算。
    pub fn balance(&self, run: &str) -> Result<(i64, i64, i64)> {
        self.db.query_row(
            "SELECT budget,reserved,spent FROM runs WHERE id=?",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
    }
}
fn io_error(e: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(e))
}

fn ensure_free(path: &Path, reserve: u64) -> Result<()> {
    if free(path).map_err(io_error)?.saturating_sub(reserve) < 256 * 1024 {
        return Err(io_error(std::io::ErrorKind::StorageFull.into()));
    }
    Ok(())
}
