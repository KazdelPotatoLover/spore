use std::process::{Command, Output};

fn run(path: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spore"))
        .env_clear()
        .args(["run", "--fixture", path])
        .output()
        .unwrap()
}

#[test]
fn offline_contest_can_resume_across_processes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let config = "database='run.db'\nrun_id='demo'\nstrategy='dynamic'";
    std::fs::write(&path, config).unwrap();
    let invoke = |cmd: &str, extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_spore"))
            .env_clear()
            .current_dir(dir.path())
            .args([cmd, "--config", "config.toml"])
            .args(extra)
            .output()
            .unwrap()
    };
    let report = |out: Output| {
        assert!(out.status.success(), "{:?}", out.stderr);
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    assert!(!invoke("resume", &[]).status.success());
    let paused = report(invoke("simulate", &["--pause-after", "1"]));
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["report"]["model_calls"], 2);
    assert!(!invoke("simulate", &[]).status.success());
    let done = report(invoke("resume", &[]));
    assert_eq!(done["state"], "completed");
    assert_eq!(done["report"]["score"]["net"], 300);
    assert_eq!(report(invoke("resume", &[])), done);
    std::fs::write(path, config.replace("dynamic", "ordered")).unwrap();
    assert!(!invoke("resume", &[]).status.success());
}

#[test]
fn offline_answer_is_separate_from_diagnostics() {
    let output = run("tests/fixtures/sum_once.json");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"42\n");
    let summary = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        summary.trim(),
        "state=completed model_calls=2 tool_calls=1 reason=accepted"
    );
}

#[test]
fn invalid_or_exhausted_fixture_never_prints_an_answer() {
    for (path, reason) in [
        ("Cargo.toml", "夹具格式"),
        ("tests/fixtures/exhausted.json", "ScriptExhausted"),
    ] {
        let output = run(path);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8(output.stderr).unwrap().contains(reason));
    }
}
