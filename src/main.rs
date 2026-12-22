use std::fs::File;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use spore::agent::{Agent, State};
use spore::config::Fixture;
use spore::tool::FixtureTools;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let input = match args.as_slice() {
        [cmd, flag, path] if cmd == "run" && flag == "--fixture" => File::open(path)
            .map_err(|_| "无法打开夹具")
            .and_then(Fixture::read),
        _ => Err("用法：spore run --fixture <文件>"),
    };
    let result = match input {
        Ok(fixture) => run(fixture).await,
        Err(message) => Err(message),
    };
    if let Err(message) = result {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(fixture: Fixture) -> Result<(), &'static str> {
    let allowed = FixtureTools::default();
    let mut model = fixture.model(&allowed);
    let mut tools = FixtureTools::default();
    let mut agent = Agent::new(&fixture.task, 24, Instant::now() + Duration::from_secs(5));
    let expected = &fixture.expected;
    agent
        .run(&mut model, &mut tools, Instant::now, |text| {
            text == expected.answer
        })
        .await;
    let counts = (agent.model_calls(), tools.executions());
    let (models, calls) = counts;
    match agent.state() {
        State::Completed(answer) if counts == (expected.model_calls, expected.tool_calls) => {
            println!("{answer}");
            eprintln!("state=completed model_calls={models} tool_calls={calls} reason=accepted");
            Ok(())
        }
        State::Completed(_) => Err("调用次数与夹具预期不符"),
        State::Stopped(reason) => {
            eprintln!("state=stopped model_calls={models} tool_calls={calls} reason={reason:?}");
            Err("离线任务未通过验收")
        }
        _ => Err("离线任务未结束"),
    }
}
