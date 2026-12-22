use spore::storage::sqlite::{Disposition, Intent, Store};

fn action(kind: &str) -> Intent<'_> {
    Intent {
        run: "r",
        task: "q",
        kind,
        key: "1",
        reserve: 5,
        progress: "ready",
    }
}

#[test]
fn only_unsent_work_can_be_dispatched_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.db");
    let mut db = Store::open(&path).unwrap();
    db.start("r", 100, 20, &["q"]).unwrap();
    drop(db); // 意图事务尚未开始
    for kind in ["hint", "submit"] {
        let mut db = Store::open(&path).unwrap();
        assert!(db.recover("r", 1).unwrap().is_empty());
        let op = action(kind);
        db.prepare(op).unwrap();
        drop(db);
        let mut db = Store::open(&path).unwrap();
        assert!(!db.recover("r", 2).unwrap()[0].query_only);
        assert!(db.claim("r", kind, "1", 2).unwrap());
        drop(db); // 外部已接受，回执未入库
        for _ in 0..2 {
            let mut db = Store::open(&path).unwrap();
            let pending = db.recover("r", 3).unwrap();
            assert_eq!(pending.len(), 1);
            assert!(pending[0].query_only);
            assert_eq!(db.prepare(op).unwrap(), Disposition::Existing);
            assert!(!db.claim("r", kind, "1", 3).unwrap());
        }
        let mut db = Store::open(&path).unwrap();
        assert!(db.resolve("r", kind, "1", "receipt", Some(3)).unwrap());
        drop(db);
        let mut db = Store::open(&path).unwrap();
        assert!(db.recover("r", 4).unwrap().is_empty());
        assert!(!db.resolve("r", kind, "1", "receipt", Some(3)).unwrap());
    }
    assert_eq!(
        Store::open(&path).unwrap().balance("r").unwrap(),
        (20, 0, 6)
    );
}

#[test]
fn expired_run_is_reconciliation_only_and_exclusively_owned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.db");
    let mut db = Store::open(&path).unwrap();
    assert!(Store::open(&path).is_err());
    db.start("r", 10, 20, &["q"]).unwrap();
    db.prepare(action("hint")).unwrap();
    db.prepare(action("submit")).unwrap();
    assert!(db.claim("r", "submit", "1", 9).unwrap());
    drop(db);
    let mut db = Store::open(&path).unwrap();
    assert!(!db.claim("r", "hint", "1", 10).unwrap());
    assert_eq!(db.recover("r", 10).unwrap().len(), 1);
    assert!(!db.claim("r", "hint", "1", 9).unwrap());
    assert!(db.prepare(action("new")).is_err());
    assert!(db.resolve("r", "submit", "1", "late", None).unwrap());
    assert_eq!(db.balance("r").unwrap(), (20, 0, 0));
}
#[test]
fn child_identity_and_reservation_survive_repeated_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.db");
    let mut db = Store::open(&path).unwrap();
    db.start("r", 100, 20, &["q"]).unwrap();
    let spawn = Intent {
        key: "q/1",
        ..action("spawn")
    };
    db.prepare(spawn).unwrap();
    assert!(!db.claim("r", "spawn", "q/1", 1).unwrap());
    assert!(db.start_child("r", "q/1", 1).unwrap());
    drop(db);
    for _ in 0..2 {
        let mut db = Store::open(&path).unwrap();
        assert!(db.recover("r", 2).unwrap().is_empty());
        assert_eq!(db.children("r", "q").unwrap(), ["q/1"]);
        assert_eq!(db.prepare(spawn).unwrap(), Disposition::Existing);
        assert!(!db.start_child("r", "q/1", 2).unwrap());
        assert_eq!(db.balance("r").unwrap(), (20, 5, 0));
    }
    let mut db = Store::open(&path).unwrap();
    assert!(db.resolve("r", "spawn", "q/1", "done", Some(2)).unwrap());
    assert!(db.children("r", "q").unwrap().is_empty());
    assert_eq!(db.balance("r").unwrap(), (20, 0, 2));
}

#[cfg(unix)]
#[test]
fn wal_survives_kill_after_last_dispatch() {
    use std::{fs, os::unix::process::ExitStatusExt, path::Path, process::Command};
    const COUNT: i64 = 128;
    fn write_batch(path: &Path, interrupt: bool) {
        let mut db = Store::open(path).unwrap();
        db.disk_limits(2 << 20, 1 << 20, 2_000_000_000).unwrap();
        db.start("r", 1000, COUNT * 5, &["q"]).unwrap();
        let mut max_wal = 0;
        let mut min_free = u64::MAX;
        for n in 1..=COUNT {
            let key = n.to_string();
            let progress = char::from(b'a' + (n % 26) as u8).to_string().repeat(32768);
            db.prepare(Intent {
                key: &key,
                progress: &progress,
                ..action("submit")
            })
            .unwrap();
            assert!(db.claim("r", "submit", &key, n).unwrap());
            if n < COUNT || !interrupt {
                assert!(db.resolve("r", "submit", &key, &key, Some(3)).unwrap());
            }
            let stat = rustix::fs::statvfs(path).unwrap();
            min_free = min_free.min(stat.f_bavail * stat.f_frsize);
            max_wal = max_wal.max(fs::metadata(path.with_extension("db-wal")).unwrap().len());
        }
        println!(
            "interrupted={interrupt} operations={COUNT} max_wal={max_wal} min_free={min_free}"
        );
        assert!(min_free >= 2_000_000_000);
        if interrupt {
            // 只终止测试子进程：跳过析构和 SQLite 正常关库检查点。
            use rustix::process::{Signal, getpid, kill_process};
            kill_process(getpid(), Signal::KILL).unwrap();
        }
    }
    if std::env::var_os("SPORE_TEST_WAL_CHILD").is_some() {
        write_batch(Path::new("crash.db"), true);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("control.db");
    write_batch(&control, false);
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "wal_survives_kill_after_last_dispatch",
            "--nocapture",
        ])
        .env("SPORE_TEST_WAL_CHILD", "1")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.signal(), Some(9));
    let wal = dir.path().join("crash.db-wal");
    assert!(fs::metadata(&wal).unwrap().len() > 0);
    let mut db = Store::open(&dir.path().join("crash.db")).unwrap();
    let pending = db.recover("r", COUNT + 1).unwrap();
    assert_eq!(pending.len(), 1);
    let key = COUNT.to_string();
    assert!(pending[0].query_only && pending[0].key == key);
    assert!(!db.claim("r", "submit", &key, COUNT + 1).unwrap());
    assert!(db.resolve("r", "submit", &key, &key, Some(3)).unwrap());
    assert!(db.recover("r", COUNT + 2).unwrap().is_empty());
    let reference = Store::open(&control).unwrap();
    assert_eq!(
        db.progress("r", "q").unwrap(),
        reference.progress("r", "q").unwrap()
    );
    assert_eq!(db.balance("r").unwrap(), reference.balance("r").unwrap());
    assert_eq!(db.balance("r").unwrap(), (COUNT * 5, 0, COUNT * 3));
    assert!(db.checkpoint().unwrap());
    assert_eq!(fs::metadata(wal).unwrap().len(), 0);
    db.prepare(action("next")).unwrap();
}
