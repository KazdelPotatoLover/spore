mod live;

use std::fs::File;
use std::process::ExitCode;
use std::time::{Duration, Instant};
use std::{
    io::Read,
    path::{Path, PathBuf},
};

use spore::agent::{Agent, State};
use spore::config::Fixture;
use spore::tool::FixtureTools;
use spore::{
    competition::{simulation::Simulation, strategy::Strategy},
    kernel::runtime::Runtime,
    storage::sqlite::Store,
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [cmd, flag, path] if cmd == "run" && flag == "--fixture" => match File::open(path)
            .map_err(|_| "无法打开夹具")
            .and_then(Fixture::read)
        {
            Ok(fixture) => run(fixture).await,
            Err(message) => Err(message),
        },
        [cmd, flag, path, g, goal] if cmd == "run" && flag == "--config" && g == "--goal" => {
            live::run(Path::new(path), goal, None).await
        }
        [cmd, flag, path, g, goal, e, expected]
            if cmd == "run" && flag == "--config" && g == "--goal" && e == "--expect" =>
        {
            live::run(Path::new(path), goal, Some(expected)).await
        }
        [cmd, flag, path] if (cmd == "simulate" || cmd == "resume") && flag == "--config" => {
            simulate(Path::new(path), cmd == "resume", usize::MAX).await
        }
        [cmd, flag, path, pause, n]
            if cmd == "simulate" && flag == "--config" && pause == "--pause-after" =>
        {
            match n.to_str().and_then(|s| s.parse::<usize>().ok()) {
                Some(limit) if limit > 0 => simulate(Path::new(path), false, limit).await,
                _ => Err("--pause-after 应为正整数"),
            }
        }
        _ => Err(
            "用法：spore run --fixture <文件> | run --config <文件> --goal <目标> [--expect <答案>] | simulate --config <文件> [--pause-after N] | resume --config <文件>",
        ),
    };
    if let Err(message) = result {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    database: PathBuf,
    run_id: String,
    strategy: Strategy,
}

fn read_config(path: &Path) -> Result<String, &'static str> {
    let mut text = String::new();
    File::open(path)
        .map_err(|_| "无法打开配置")?
        .take(4097)
        .read_to_string(&mut text)
        .map_err(|_| "无法读取配置")?;
    if text.len() > 4096 {
        return Err("配置超过 4 KiB");
    }
    Ok(text)
}

async fn simulate(path: &Path, resume: bool, limit: usize) -> Result<(), &'static str> {
    let text = read_config(path)?;
    let config: Config =
        toml::from_str(&text).map_err(|_| "检查模拟配置字段 database、run_id、strategy")?;
    let id = config.run_id.trim();
    if id.is_empty() {
        return Err("run_id 不能为空");
    }
    if resume && !config.database.is_file() {
        return Err("恢复时找不到 database");
    }
    let mut db = Store::open(&config.database)
        .map_err(|_| "无法打开 database，请检查路径、可用空间和独占锁")?;
    let mut game = if resume {
        let game = Simulation::load(&db, id)?;
        if game.report().strategy != config.strategy {
            return Err("strategy 与快照不一致");
        }
        game
    } else {
        let game = Simulation::new(config.strategy);
        game.checkpoint(&mut db, id)
            .map_err(|_| "新建失败，请检查空间或使用 resume 恢复已有 run_id")?;
        game
    };
    let rt = Runtime::new(1, 1, 1, 1)?;
    for _ in 0..limit {
        if !game.step(&rt).await? {
            break;
        }
        game.checkpoint(&mut db, id)
            .map_err(|_| "保存进度失败，已停止派发")?;
    }
    let state = if game.finished() {
        "completed"
    } else {
        "paused"
    };
    println!(
        "{}",
        serde_json::json!({"state":state,"run_id":id,"report":game.report()})
    );
    Ok(())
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
