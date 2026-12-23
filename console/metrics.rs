//! 各读数以字节为单位。共享 cgroup 和 Linux 系统的占用不归算到单题。
use serde_json::{Value, json};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

fn field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let mut parts = line.split_ascii_whitespace();
        if parts.next()? != name {
            return None;
        }
        parts.next()?.parse().ok()
    })
}

fn group(root: &Path, membership: &str) -> Option<PathBuf> {
    let path = membership.lines().find_map(|s| s.strip_prefix("0::/"))?;
    let relative = Path::new(path);
    relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| root.join(relative))
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

pub fn sample() -> Value {
    let status = read("/proc/self/status");
    let host = read("/proc/meminfo");
    let kb = |text: &str, name| field(text, name)?.checked_mul(1024);
    let cg = group(Path::new("/sys/fs/cgroup"), &read("/proc/self/cgroup")).map(|dir| {
        let bytes = |name| read(dir.join(name)).trim().parse::<u64>().ok();
        let events = read(dir.join("memory.events"));
        let max = read(dir.join("memory.max"));
        json!({"current":bytes("memory.current"),"peak":bytes("memory.peak"),
            "limit":max.trim().parse::<u64>().ok(),"unlimited":max.trim()=="max",
            "oom":field(&events,"oom"),"kills":field(&events,"oom_kill")})
    });
    json!({"rss":kb(&status,"VmRSS:"),"peak":kb(&status,"VmHWM:"),"group":cg,
        "total":kb(&host,"MemTotal:"),"available":kb(&host,"MemAvailable:")})
}

#[test]
fn missing_fields_are_not_zero_or_unlimited() {
    let base = Path::new("/sys/fs/cgroup");
    assert!(group(base, "1:name:/").is_none());
    assert!(group(base, "0::/../../other").is_none());
    assert_eq!(
        group(base, "0::/init.scope").unwrap(),
        base.join("init.scope")
    );
    assert_eq!(field("oom_kill 4", "oom"), None);
    assert_eq!(field("oom 0", "oom"), Some(0));
    let memory = sample();
    if cfg!(target_os = "linux") && Path::new("/proc/self/status").exists() {
        assert!(memory["rss"].as_u64().unwrap() > 0);
    }
}
