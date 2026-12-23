//! 本地 Responses 夹具：只根据当前消息中的检索和分页回执计算，不读取答案或宿主文件。
use super::{receive, send};
use futures_util::future::join_all;
use serde_json::{Value, json};
use spore::{
    agent::{Agent, State, Task},
    kernel::runtime::Runtime,
    llm::openai::OpenAi,
    tool::registry::Registry,
};
use std::{
    fs,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

const N: usize = 50;
const FILES: usize = 5;
const ROUNDS: usize = 2 + 2 * FILES;

fn next(input: &Value, n: usize) -> Value {
    let items = input["input"].as_array().unwrap();
    assert_eq!(items.len(), 1 + 2 * n);
    let results: Vec<Value> = items[1..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            assert_eq!(p[0]["call_id"], p[1]["call_id"]);
            serde_json::from_str(p[1]["output"].as_str().unwrap()).unwrap()
        })
        .collect();
    let call = |name: &str, args: Value| json!({"type":"function_call","name":name,"arguments":args.to_string(),"call_id":format!("c{n}")});
    if n == 0 {
        return call("find", json!({"pattern":".log","content":"计入:"}));
    }
    let hits = results[0]["matches"].as_array().unwrap();
    assert_eq!(hits.len(), FILES);
    assert_eq!(results[0]["truncated"], false);
    if n < ROUNDS - 1 {
        let hit = &hits[(n - 1) / 2];
        let offset = if n % 2 == 1 {
            &hit["offset"]
        } else {
            &results[n - 1]["next_offset"]
        };
        assert!(offset.is_u64());
        return call("read_text", json!({"path":hit["path"],"offset":offset}));
    }
    let amount = |v: &Value| {
        v["text"]
            .as_str()
            .unwrap()
            .split_once(':')
            .unwrap()
            .1
            .split(';')
            .next()
            .unwrap()
            .parse::<i64>()
            .unwrap()
    };
    let net: i64 = results[1..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            assert_eq!(p[0]["text"].as_str().unwrap().len(), 1023);
            assert!(p[1]["text"].as_str().unwrap().starts_with("退款:"));
            amount(&p[0]) - amount(&p[1])
        })
        .sum();
    json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":net.to_string()}]})
}

#[tokio::test]
async fn fifty_scoped_ledgers_follow_search_hits_and_page_offsets() {
    let rt = Runtime::new(N, 4, N, 8).unwrap();
    let free = rt.available();
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = OpenAi::new(
        &format!("http://{}/responses", listener.local_addr().unwrap()),
        "local",
    )
    .unwrap();
    let work = join_all((0..N).map(|id| {
        let root = dir.path().join(id.to_string());
        let archive = root.join("archive");
        fs::create_dir_all(&archive).unwrap();
        fs::write(root.join("draft.log"), "作废:300").unwrap();
        fs::write(root.join("ignore.tmp"), "计入:9999").unwrap();
        for i in 0..FILES {
            let gross = 100 + id + i * 10;
            let refund = i * 2;
            let text = format!(
                "{}计入:{gross:04};{}退款:{refund}",
                "x".repeat(4095 - i),
                "-".repeat(1011)
            );
            fs::write(archive.join(format!("{i}.log")), text).unwrap();
        }
        let task = Task {
            id: id.to_string(),
            goal: format!("{id}:查找 .log 中含计入标记的账单，按每份计入减退款汇总。"),
        };
        let mut client = model.clone();
        let rt = &rt;
        async move {
            let mut agent = Agent::new(&task, ROUNDS, Instant::now() + Duration::from_secs(30));
            let mut tools = Registry::new(&root, &|s| matches!(s, "find" | "read_text")).unwrap();
            // 用等差数列独立验算，不复用夹具的解析和累加逻辑。
            let answer = (FILES * (100 + id) + 4 * FILES * (FILES - 1)).to_string();
            rt.run(&mut agent, &mut client, &mut tools, |s| s == answer)
                .await
                .unwrap();
            assert_eq!(agent.state(), &State::Completed(answer));
            assert_eq!((tools.reads(), agent.model_calls()), (2 * FILES, ROUNDS));
        }
    }));
    let server = async {
        for n in 0..ROUNDS {
            let mut batch = Vec::new();
            let mut seen = [false; N];
            for _ in 0..N {
                let (socket, body, _) = receive(&listener).await;
                let goal = body["input"][0]["content"][0]["text"].as_str().unwrap();
                let id = goal.split_once(':').unwrap().0.parse::<usize>().unwrap();
                assert!(!std::mem::replace(&mut seen[id], true));
                batch.push((socket, next(&body, n)));
            }
            assert_eq!(rt.available().models, 0);
            for (socket, item) in batch {
                send(socket, 200, &json!({"status":"completed","output":[item]})).await;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(35), async {
        tokio::join!(work, server)
    })
    .await
    .unwrap();
    assert_eq!(rt.available(), free);
    println!("completed={N} simultaneous={N} rounds={ROUNDS} free={free:?}");
}
