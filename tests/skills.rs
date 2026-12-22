use spore::skill::loader::Skill;
use std::fs;

fn package() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("answer-review");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("SKILL.md"), "---\nname: answer-review\ndescription: >-\n  核对答案格式\nallowed-tools: shell\n---\n检查题面和答案。").unwrap();
    dir
}

#[test]
fn minimal_package_is_lazy_and_does_not_grant_tools() {
    let dir = package();
    let root = dir.path().join("answer-review");
    let skill = Skill::discover(&root).unwrap();
    assert_eq!(skill.description, "核对答案格式");
    let active = skill.activate(&["read"]).unwrap();
    assert_eq!(active.instructions, "检查题面和答案。");
    assert!(!active.allows("shell", &["shell"]));
    assert!(!active.allows("read", &[]));
    fs::create_dir(root.join("references")).unwrap();
    fs::write(root.join("references/check.txt"), "规则").unwrap();
    assert_eq!(
        active.resource("references/check.txt").unwrap(),
        "规则".as_bytes()
    );
    assert!(active.resource("../SKILL.md").is_err());
}

#[test]
fn broken_extension_only_blocks_activation_and_permissions_cannot_expand() {
    let dir = package();
    let root = dir.path().join("answer-review");
    fs::write(root.join("skill.toml"), "[broken").unwrap();
    let skill = Skill::discover(&root).unwrap();
    assert!(skill.activate(&[]).is_err());
    fs::write(root.join("skill.toml"), "permissions = ['read', 'shell']").unwrap();
    let active = skill.activate(&["read", "write"]).unwrap();
    assert!(active.allows("read", &["read"]));
    assert!(!active.allows("write", &["write"]));
    assert!(!active.allows("shell", &["shell"]));
    assert!(!active.allows("read", &[]));
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape_the_package() {
    use std::os::unix::fs::symlink;
    let dir = package();
    let root = dir.path().join("answer-review");
    let skill = Skill::discover(&root).unwrap();
    let active = skill.activate(&[]).unwrap();
    fs::write(dir.path().join("outside"), "越界").unwrap();
    symlink(dir.path(), root.join("references")).unwrap();
    assert!(active.resource("references/outside").is_err());
    symlink(dir.path().join("outside"), root.join("skill.toml")).unwrap();
    assert!(skill.activate(&[]).is_err());
}
#[test]
fn discovery_skips_the_body_and_activation_skips_resources() {
    let dir = package();
    let root = dir.path().join("answer-review");
    let entry = root.join("SKILL.md");
    let original = fs::read_to_string(&entry).unwrap();
    fs::write(&entry, format!("{original}{}", "x".repeat(65536))).unwrap();
    let skill = Skill::discover(&root).unwrap();
    assert!(skill.activate(&[]).is_err());
    fs::write(&entry, original).unwrap();
    fs::create_dir(root.join("scripts")).unwrap();
    fs::write(root.join("scripts/large"), vec![0; 65537]).unwrap();
    let active = skill.activate(&[]).unwrap();
    assert!(active.resource("scripts/large").is_err());
    fs::write(&entry, "---\nname: different\ndescription: 错误目录\n---\n").unwrap();
    assert!(Skill::discover(&root).is_err());
}
