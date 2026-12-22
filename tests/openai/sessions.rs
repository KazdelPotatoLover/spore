//! 每题一个独立的 4×4 费用表。模拟模型只能从回送的读文件结果算最短路。
use super::{local, receive, send};
use futures_util::future::join_all;
use serde_json::{Value, json};
use spore::{
    agent::{Agent, State, Task},
    kernel::runtime::Runtime,
    tool::registry::Registry,
};
use std::{
    fs,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;

const N: usize = 50;
const CELLS: usize = 16;

fn next(input: &Value, n: usize) -> (usize, Value) {
    let messages = input["messages"].as_array().unwrap();
    let goal = messages[0]["content"].as_str().unwrap();
    let id = goal.split_once(':').unwrap().0.parse::<usize>().unwrap();
    assert_eq!(messages.len(), 1 + 2 * n);
    // 每轮重新从当前 HTTP 请求计算，不保留跨轮服务端状态。
    let mut best = [usize::MAX; 4];
    best[0] = 0;
    for (i, pair) in messages[1..].as_chunks::<2>().0.iter().enumerate() {
        let call = &pair[0]["tool_calls"][0];
        assert_eq!(call["id"], pair[1]["tool_call_id"]);
        assert_eq!(pair[1]["role"], "tool");
        let data: Value = serde_json::from_str(pair[1]["content"].as_str().unwrap()).unwrap();
        let (key, cost) = data["text"].as_str().unwrap().split_once('=').unwrap();
        assert_eq!(key, format!("{id}/{i}"));
        let x = i % 4;
        let left = if x == 0 { usize::MAX } else { best[x - 1] };
        best[x] = best[x].min(left) + cost.parse::<usize>().unwrap();
    }
    let choice = if n == CELLS {
        json!({"finish_reason":"stop","message":{"role":"assistant","content":best[3].to_string()}})
    } else {
        let args = json!({"path":n.to_string()});
        json!({"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
            "id":"read","type":"function","function":{"name":"read_text","arguments":args.to_string()}
        }]}})
    };
    (id, json!({"choices":[choice]}))
}

// 与模拟模型的动态规划独立：枚举合法路径作验收。
fn minimum(grid: &[usize; CELLS], i: usize) -> usize {
    let mut next = usize::MAX;
    if i % 4 < 3 {
        next = minimum(grid, i + 1);
    }
    if i < 12 {
        next = next.min(minimum(grid, i + 4));
    }
    grid[i] + if i == 15 { 0 } else { next }
}

fn sample(label: &str) {
    if std::env::var_os("SPORE_SESSION_BATCHES").is_some()
        && let Ok(current) = fs::read_to_string("/sys/fs/cgroup/memory.current")
    {
        println!("{label} current={}", current.trim());
    }
}

#[tokio::test]
async fn fifty_live_sessions_solve_separate_grids() {
    let batches = std::env::var("SPORE_SESSION_BATCHES").map_or(1, |s| s.parse::<usize>().unwrap());
    assert!(batches > 0);
    let large = std::env::var_os("SPORE_LONG_CONTEXT").is_some();
    let rt = Runtime::new(N, 4, N, 8).unwrap();
    for _ in 0..batches {
        batch(&rt, large).await;
        sample("released");
    }
}

async fn batch(rt: &Runtime, large: bool) {
    let dir = tempfile::tempdir().unwrap();
    let free = rt.available();
    let (listener, model) = local().await;
    let start = Instant::now();
    let work = join_all((0..N).map(|id| {
        let mut client = model.clone();
        let root = dir.path().join(id.to_string());
        fs::create_dir(&root).unwrap();
        let grid = std::array::from_fn(|i| (id * 7 + i * 13 + i * id) % 53 + 1);
        let expected = minimum(&grid, 0).to_string();
        for (i, cost) in grid.iter().enumerate() {
            fs::write(root.join(i.to_string()), format!("{id}/{i}={cost}")).unwrap();
        }
        async move {
            let mut task = Task {
                id: id.to_string(),
                goal: format!("{id}:按行读取 0 至 15，求仅向右或向下时从左上到右下的最低总费用。"),
            };
            if large {
                task.goal.push_str(&"x".repeat(60 * 1024));
            }
            let mut agent = Agent::new(&task, CELLS + 1, Instant::now() + Duration::from_secs(30));
            if large {
                agent.context_window(256 * 1024, |_| None);
            }
            let mut tools = Registry::new(&root, &|s| s == "read_text").unwrap();
            rt.run(&mut agent, &mut client, &mut tools, |s| s == expected)
                .await
                .unwrap();
            assert_eq!(agent.state(), &State::Completed(expected));
            assert_eq!(agent.model_calls(), CELLS + 1);
        }
    }));
    let server = async {
        for n in 0..=CELLS {
            let mut batch = Vec::new();
            let mut seen = [false; N];
            let mut max_bytes = 0;
            for _ in 0..N {
                let (socket, input, bytes) = receive(&listener).await;
                max_bytes = max_bytes.max(bytes);
                let (id, mut reply) = next(&input, n);
                if large && n < CELLS {
                    reply["choices"][0]["message"]["content"] = Value::String("a".repeat(7 * 1024));
                }
                assert!(!std::mem::replace(&mut seen[id], true));
                batch.push((socket, reply));
            }
            assert_eq!((rt.available().agents, rt.available().models), (0, 0));
            if n.is_multiple_of(8) {
                sample(&format!("round={} max_request={max_bytes}", n + 1));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
            if large && n == CELLS {
                // 复用一份填充，将每个合法 JSON 响应补至 1 MiB，最后一字节统一放行。
                let pad = vec![b' '; 1 << 20];
                for (socket, reply) in &mut batch {
                    let body = reply.to_string();
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\nConnection: close\r\n\r\n").await.unwrap();
                    socket.write_all(body.as_bytes()).await.unwrap();
                    socket.write_all(&pad[body.len() + 1..]).await.unwrap();
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                assert_eq!(rt.available().models, 0);
                sample("before_last_byte");
                for (mut socket, _) in batch {
                    socket.write_all(b" ").await.unwrap();
                }
                break;
            }
            for (socket, reply) in batch {
                send(socket, 200, &reply).await;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(35), async {
        tokio::join!(work, server)
    })
    .await
    .unwrap();
    assert_eq!(rt.available(), free);
    println!(
        "completed={N} simultaneous={N} rounds={} elapsed_ms={} free={free:?}",
        CELLS + 1,
        start.elapsed().as_millis()
    );
}
