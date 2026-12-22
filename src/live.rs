//! 只在显式指定在线单题时加载模型配置和认证信息。
use spore::{
    agent::{Agent, State, Task},
    llm::{Model, openai::OpenAi},
    tool::registry::Registry,
};
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    endpoint: String,
    model: String,
    workspace: PathBuf,
    max_calls: usize,
    max_output_tokens: u64,
}

pub async fn run(path: &Path, goal: &OsStr, expected: Option<&OsStr>) -> Result<(), &'static str> {
    let goal = goal
        .to_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("任务目标须为非空文本")?;
    let expected = match expected {
        None => None,
        Some(value) => Some(
            value
                .to_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("验收答案须为非空文本")?,
        ),
    };
    let config: Config = toml::from_str(&super::read_config(path)?)
        .map_err(|_| "检查单题配置字段 endpoint、model、workspace、max_calls、max_output_tokens")?;
    if !(1..=24).contains(&config.max_calls) || !(1..=2048).contains(&config.max_output_tokens) {
        return Err("max_calls 范围 1–24，max_output_tokens 范围 1–2048");
    }
    let root = path.with_file_name(&config.workspace);
    if config.workspace.as_os_str().is_empty() || !root.is_dir() {
        return Err("请单独指定可向模型提供内容的工作目录");
    }
    let mut tools =
        Registry::new(&root, &|s| s == "read_text").map_err(|_| "无法打开单题工作目录")?;
    let mut model = OpenAi::new(&config.endpoint, &config.model)
        .map_err(|_| "无法初始化模型客户端")?
        .with_api_key(&std::env::var("SPORE_API_KEY").map_err(|_| "未设置 SPORE_API_KEY")?)
        .map_err(|_| "检查 HTTPS 端点、模型名与凭证格式")?;
    model.set_output_limit(config.max_output_tokens);
    let task = Task {
        id: "single".into(),
        goal: goal.into(),
    };
    let mut agent = Agent::new(
        &task,
        config.max_calls,
        Instant::now() + Duration::from_secs(120),
    );
    agent
        .run(&mut model, &mut tools, Instant::now, |s| {
            expected.is_none_or(|answer| s.trim() == answer)
        })
        .await;
    let (reported, tokens) = model.confirmed_usage();
    let calls = agent.model_calls();
    let reads = tools.reads();
    let missing = calls - reported;
    let summary = format!(
        "model_calls={calls} reads={reads} confirmed_tokens={tokens} unreported_calls={missing}"
    );
    match agent.state() {
        State::Completed(text) => {
            let reason = if expected.is_some() {
                "accepted"
            } else {
                "unverified"
            };
            println!("{text}");
            eprintln!("state=completed {summary} reason={reason}");
            Ok(())
        }
        State::Stopped(reason) => {
            eprintln!("state=stopped {summary} reason={reason:?}");
            Err("单题停止，未输出答案")
        }
        _ => Err("单题未结束"),
    }
}
