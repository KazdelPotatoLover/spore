use spore::storage::workspace::Workspace;
use std::{fs, io::ErrorKind};

#[test]
fn logical_and_physical_limits_never_publish_partial_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut ws = Workspace::open(root, 10, 0).unwrap();
    let file = ws.publish("a", "result", b"answer").unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"answer");
    assert_eq!(
        ws.publish("b", "next", b"other").unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    assert!(!root.join("b/next").exists());
    assert!(ws.publish("a", "result", b"new").is_err());
    assert!(ws.publish("a", "../b", b"x").is_err());
    assert!(ws.publish("..", "escape", b"x").is_err());
    assert_eq!(ws.used(), 6);
    drop(ws);
    let mut ws = Workspace::open(root, 10, u64::MAX).unwrap();
    assert_eq!(ws.used(), 6);
    assert_eq!(
        ws.publish("a", "small", b"x").unwrap_err().kind(),
        ErrorKind::StorageFull
    );
    assert_eq!(fs::read(&file).unwrap(), b"answer");
}

#[test]
fn reclaim_only_disposable_cache_when_space_is_tight() {
    let dir = tempfile::tempdir().unwrap();
    let mut ws = Workspace::open(dir.path(), 12, 0).unwrap();
    let protected = ws.publish("a", "keep", b"keep").unwrap();
    let cache = ws.cache("old", b"12345678").unwrap();
    ws.publish("b", "new", b"next").unwrap();
    assert!(!cache.exists());
    assert!(protected.exists());
    assert_eq!(ws.used(), 8);
    assert!(ws.publish(".cache", "hidden", b"x").is_err());
}
