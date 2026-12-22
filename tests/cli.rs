use std::process::{Command, Output};

fn run(path: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spore"))
        .env_clear()
        .args(["run", "--fixture", path])
        .output()
        .unwrap()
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
