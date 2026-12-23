//! 默认离线验算资料。显式 --live 时要求模型答对，并给出查找及逐份续读的工具证据。
use serde_json::{Value, json};
use spore::{
    agent::{Agent, State, Task},
    llm::{Model, ModelError, Request, Turn, openai::OpenAi},
    tool::{ToolCall, Tools, registry::Registry},
};
use std::{
    fs,
    process::ExitCode,
    time::{Duration, Instant},
};
const BILLS: [(&str, i32, i32); 5] = [
    ("a3", 173, 18),
    ("b8", 241, 36),
    ("c4", 189, 24),
    ("d2", 326, 57),
    ("e7", 114, 29),
];
const GOAL: &str = "请核对本任务资料：递归查找所有文件名以 .log 结尾、含“计入:”的有效账单，排除其他文件。每份从计入标记开始有计入额、说明和末尾退款额。求所有有效账单的计入总额减去退款总额，只输出整数。请使用查找及分段读取工具，利用命中的 offset 和截断后的 next_offset，不要手算偏移。可以在同一轮并行读取不同账单。";
#[derive(Default)]
struct Evidence {
    finds: usize,
    complete: [bool; BILLS.len()],
    next: [Option<u64>; BILLS.len()],
}
impl Evidence {
    fn observe(&mut self, c: &ToolCall, v: &Value) {
        if c.name == "find" && v["matches"].as_array().is_some_and(|hits| !hits.is_empty()) {
            self.finds += 1;
            return;
        }
        if c.name != "read_text" {
            return;
        }
        let text = v["text"].as_str().unwrap_or_default();
        for (i, (id, gross, refund)) in BILLS.iter().enumerate() {
            if c.arguments["path"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches("./")
                != format!("archive/{id}.log")
            {
                continue;
            }
            let continued =
                self.next[i].is_some() && self.next[i] == c.arguments["offset"].as_u64();
            if continued && text.contains(&format!("退款:{refund};")) {
                self.complete[i] = true;
            }
            if continued || text.contains(&format!("计入:{gross};")) {
                self.next[i] = v["next_offset"].as_u64();
            }
            break;
        }
    }
    fn complete(&self) -> usize {
        self.complete.iter().filter(|&&done| done).count()
    }
}
struct Audit {
    model: OpenAi,
    proof: Evidence,
}
impl Model for Audit {
    fn retry_after(&self) -> Option<Duration> {
        self.model.retry_after()
    }
    async fn respond(&mut self, req: Request<'_>) -> Result<Turn, ModelError> {
        for e in req.previous {
            if let Ok(v) = &e.result.outcome {
                self.proof.observe(&e.call, v);
            }
        }
        self.model.respond(req).await
    }
}
#[derive(serde::Deserialize)]
struct Endpoint {
    endpoint: String,
    model: String,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let limit = match args.as_slice() {
        [] => Some(0),
        [mode] if mode == "--self-check" => Some(0),
        [mode] if mode == "--live" => Some(512),
        [mode, flag, n] if mode == "--live" && flag == "--max-output-tokens" => {
            n.parse::<u64>().ok().filter(|n| (1..=2048).contains(n))
        }
        _ => None,
    };
    let Some(max_output_tokens) = limit else {
        eprintln!(
            "用法：bash examples/check-ledger.sh [--self-check | --live [--max-output-tokens 1–2048]]"
        );
        return ExitCode::from(2);
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("archive")).unwrap();
    fs::write(root.join("draft.log"), "作废:810;").unwrap();
    fs::write(root.join("skip.tmp"), "计入:280;退款:5;").unwrap();
    for (i, (id, gross, refund)) in BILLS.iter().enumerate() {
        let data = format!(
            "{}计入:{gross};{}退款:{refund};",
            "x".repeat(4095 - i * 13),
            "-".repeat(1012)
        );
        fs::write(root.join(format!("archive/{id}.log")), data).unwrap();
    }
    let expected = BILLS.iter().map(|(_, a, b)| a - b).sum::<i32>().to_string();
    let mut tools = Registry::new(root, &|s| matches!(s, "read_text" | "find")).unwrap();
    if max_output_tokens == 0 {
        let mut proof = Evidence::default();
        let find = ToolCall {
            id: "q".into(),
            name: "find".into(),
            arguments: json!({"pattern":".log","content":"计入:"}),
        };
        let result = tools.invoke(&find).await.outcome.unwrap();
        proof.observe(&find, &result);
        let mut total = 0;
        for hit in result["matches"].as_array().unwrap() {
            let mut offset = hit["offset"].as_u64().unwrap();
            for sign in [1, -1] {
                let c = ToolCall {
                    id: "r".into(),
                    name: "read_text".into(),
                    arguments: json!({"path":hit["path"],"offset":offset}),
                };
                let v = tools.invoke(&c).await.outcome.unwrap();
                proof.observe(&c, &v);
                total += sign
                    * v["text"]
                        .as_str()
                        .unwrap()
                        .split_once(':')
                        .unwrap()
                        .1
                        .split(';')
                        .next()
                        .unwrap()
                        .parse::<i32>()
                        .unwrap();
                offset = v["next_offset"].as_u64().unwrap_or_default();
            }
        }
        assert_eq!(proof.finds, 1);
        assert_eq!(
            (proof.complete(), tools.reads(), total.to_string()),
            (5, 10, expected)
        );
        println!("离线资料自检通过：7 份文件、5 份有效、10 次读取，净额 {total}，模型请求 0");
        return ExitCode::SUCCESS;
    }
    let Ok(key) = std::env::var("SPORE_API_KEY") else {
        eprintln!("未设置 SPORE_API_KEY，未发送模型请求");
        return ExitCode::from(2);
    };
    let config: Endpoint = toml::from_str(include_str!("live.toml")).unwrap();
    let Ok(mut model) =
        OpenAi::new(&config.endpoint, &config.model).and_then(|m| m.with_api_key(key.trim()))
    else {
        eprintln!("认证格式检查未通过，未发送模型请求");
        return ExitCode::from(2);
    };
    drop(key);
    model.set_output_limit(max_output_tokens);
    let mut audit = Audit {
        model,
        proof: Evidence::default(),
    };
    let task = Task {
        id: "ledger".into(),
        goal: GOAL.into(),
    };
    let start = Instant::now();
    let mut agent = Agent::new(&task, 12, start + Duration::from_secs(120));
    agent
        .run(&mut audit, &mut tools, Instant::now, |s| {
            s.trim() == expected
        })
        .await;
    let (reported, tokens) = audit.model.confirmed_usage();
    let calls = agent.model_calls();
    println!(
        "model={} model_calls={calls} reads={} find_evidence={} complete_bills={}/5 confirmed_tokens={tokens} unreported_calls={} elapsed_ms={} max_output_tokens={max_output_tokens}",
        config.model,
        tools.reads(),
        audit.proof.finds,
        audit.proof.complete(),
        calls - reported,
        start.elapsed().as_millis()
    );
    match agent.state() {
        State::Completed(_) if audit.proof.finds > 0 && audit.proof.complete() == BILLS.len() => {
            println!("answer={expected} reason=accepted");
            ExitCode::SUCCESS
        }
        State::Completed(_) => {
            println!("答案正确，但查找或续读证据不足");
            ExitCode::FAILURE
        }
        State::Stopped(reason) => {
            println!("state=stopped reason={reason:?}");
            if let Some(issue) = audit.model.response_issue() {
                println!("response_issue={issue:?}");
                if let Some(usage) = audit.model.usage() {
                    println!(
                        "last_input_tokens={} last_output_tokens={}",
                        usage.prompt_tokens, usage.completion_tokens
                    );
                }
            }
            ExitCode::FAILURE
        }
        _ => ExitCode::FAILURE,
    }
}

#[test]
fn evidence_requires_a_continuous_chain_in_the_same_file() {
    let mut proof = Evidence::default();
    let page = |id: &str, at: u64| ToolCall {
        id: "read".into(),
        name: "read_text".into(),
        arguments: json!({"path": format!("archive/{id}.log"), "offset": at}),
    };
    let refund = json!({"text":"退款:18;"});
    proof.observe(
        &page("a3", 0),
        &json!({"text":"计入:173;","next_offset":100}),
    );
    proof.observe(&page("b8", 100), &refund);
    proof.observe(&page("a3", 101), &refund);
    assert_eq!(proof.complete(), 0);
    proof.observe(&page("a3", 100), &json!({"text":"---","next_offset":103}));
    proof.observe(&page("a3", 103), &refund);
    assert_eq!(proof.complete(), 1);
}
