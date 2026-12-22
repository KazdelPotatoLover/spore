use spore::environment::{
    lease::{Event, Lease},
    manager::Manager,
};
use spore::storage::sqlite::Store;
use std::collections::BTreeSet;

// 假平台不主动限流，独立统计实际打开的实例。
#[derive(Default)]
struct Platform {
    live: BTreeSet<Lease>,
    peak: usize,
}
impl Platform {
    fn open(&mut self, m: &mut Manager<'_>, q: &str) -> Lease {
        let l = m.reserve(q, 0).unwrap().unwrap();
        self.live.insert(l.clone());
        self.peak = self.peak.max(self.live.len());
        assert!(m.event(&l, Event::Opened).unwrap());
        l
    }
    fn closed(&mut self, m: &mut Manager<'_>, l: &Lease) {
        assert!(self.live.remove(l));
        assert!(m.event(l, Event::Closed).unwrap());
    }
}

#[test]
fn rotation_waits_for_confirmation_and_rejects_stale_references() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = Store::open(&dir.path().join("run.db")).unwrap();
    db.start("r", 100, 0, &[]).unwrap();
    let mut m = Manager::new(&mut db, "r");
    let mut p = Platform::default();
    let a = p.open(&mut m, "甲");
    let b = p.open(&mut m, "乙");
    p.open(&mut m, "丙");
    for _ in 0..5 {
        assert!(m.reserve("丁", 0).unwrap().is_none());
    }
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_spore"))
        .args(["run", "--fixture", "tests/fixtures/sum_once.json"])
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"42\n"); // 戊离线完成
    let mut work =
        spore::storage::workspace::Workspace::open(&dir.path().join("artifacts"), 1024, 0).unwrap();
    let saved = work
        .publish("a", "facts.txt", "独立资料".as_bytes())
        .unwrap();
    assert!(m.event(&a, Event::Stop).unwrap());
    assert!(m.event(&a, Event::Timeout).unwrap());
    assert!(!m.usable(&a).unwrap());
    assert!(m.reserve("丁", 1).unwrap().is_none());
    p.closed(&mut m, &a);
    p.open(&mut m, "丁");
    assert!(m.event(&b, Event::Stop).unwrap());
    p.closed(&mut m, &b);
    let new_a = p.open(&mut m, "甲");
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "独立资料");
    assert!(new_a.epoch > a.epoch);
    assert!(!m.usable(&a).unwrap());
    assert!(!m.event(&a, Event::Closed).unwrap());
    assert!(m.usable(&new_a).unwrap());
    assert_eq!(p.peak, 3);
    assert_eq!(m.occupied().unwrap(), 3);
    println!(
        "t0–t4 external_peak={} local={}",
        p.peak,
        m.occupied().unwrap()
    );
}

#[test]
fn opening_timeout_is_not_a_free_slot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../migrations/001_core.sql"))
        .unwrap();
    old.execute(
        "INSERT INTO runs(id,deadline_ms,budget) VALUES('r',10,0)",
        [],
    )
    .unwrap();
    drop(old);
    let mut db = Store::open(&path).unwrap();
    let mut m = Manager::new(&mut db, "r");
    let a = m.reserve("A", 1).unwrap().unwrap();
    assert!(m.event(&a, Event::Timeout).unwrap());
    assert!(!m.event(&a, Event::Opened).unwrap());
    assert!(m.reserve("A", 2).unwrap().is_none());
    assert_eq!(m.occupied().unwrap(), 1);
    assert!(m.event(&a, Event::Closed).unwrap());
    assert!(m.reserve("A", 10).unwrap().is_none());
}
