use rusqlite::Connection;
use spore::storage::sqlite::{Disposition, Intent, Store};

fn intent<'a>(key: &'a str) -> Intent<'a> {
    Intent {
        run: "r",
        task: "q",
        kind: "submit",
        key,
        reserve: 40,
        progress: "候选已校验",
    }
}

#[test]
fn migration_and_operation_are_atomic_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spore.db");
    let mut db = Store::open(&path).unwrap();
    db.start("r", 1000, 50, &["q"]).unwrap();
    assert_eq!(db.prepare(intent("k")).unwrap(), Disposition::New);
    assert_eq!(db.prepare(intent("k")).unwrap(), Disposition::Existing);
    assert_eq!(db.balance("r").unwrap(), (50, 40, 0));
    assert!(
        db.prepare(Intent {
            progress: "不应保存",
            ..intent("next")
        })
        .is_err()
    );
    assert_eq!(db.progress("r", "q").unwrap(), ("候选已校验".into(), 1));
    drop(db);
    let mut db = Store::open(&path).unwrap();
    assert_eq!(db.prepare(intent("k")).unwrap(), Disposition::Existing);
    assert_eq!(
        db.prepare(Intent {
            reserve: 1,
            ..intent("next")
        })
        .unwrap(),
        Disposition::New
    );
    assert_eq!(db.balance("r").unwrap(), (50, 41, 0));
    assert!(
        db.prepare(Intent {
            task: "missing",
            reserve: 0,
            ..intent("other")
        })
        .is_err()
    );
}

#[test]
fn failed_migration_does_not_leave_half_a_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(
        "CREATE TABLE operations(legacy TEXT); INSERT INTO operations VALUES('keep');",
    )
    .unwrap();
    assert!(Store::open(&path).is_err());
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(raw.prepare("SELECT * FROM runs").is_err());
    assert_eq!(
        raw.query_row("SELECT legacy FROM operations", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "keep"
    );
    raw.execute_batch("PRAGMA user_version=99").unwrap();
    assert!(Store::open(&path).is_err());
}
