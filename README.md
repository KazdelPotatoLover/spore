# Spore

**A multi-agent runtime for memory-constrained environments, written in Rust.**

**English** · [简体中文](README.zh-CN.md)　|　[Quickstart](#quickstart) · [Local console](#local-console) · [Architecture](#architecture) · [Memory benchmarks](#memory-benchmarks) · [Live tasks](#live-tasks) · [Simulation](#simulation)

In Spore’s [ledger test](tests/openai/research.rs), 50 agents read the same path, `archive/1.log`, and each finds a different amount. They run in one process and share the definitions of `find` and `read_text`. Each task keeps its own workspace, permissions, and conversation.

Spore is built for timed agent competitions. You can run a single task against a real model, exercise concurrent sessions locally, or pause and resume a simulated contest. **There is no live contest adapter or MCP client yet.**

## Quickstart

On Linux or WSL, install a current stable Rust toolchain (edition 2024) and a C compiler for bundled SQLite. The first build may download dependencies. **No model or API key is needed.**

```sh
git clone https://github.com/KazdelPotatoLover/spore.git
cd spore
cargo run --locked --quiet --example ledger
```

The [example](examples/ledger.rs) creates seven temporary files. It uses `find` to locate five valid bills, then `read_text` to read each charge and follow a page boundary to its refund. The net total is **879** from **10 reads**. The program prints:

```text
离线资料自检通过：7 份文件、5 份有效、10 次读取，净额 879，模型请求 0
```

This checks the real file tools directly. To let a model choose the calls and verify its evidence, run the [live ledger](#live-ledger).

<details>
<summary>Exercise the agent loop without a model provider</summary>

```sh
cargo run --locked --quiet -- run --fixture tests/fixtures/sum_once.json
```

A [scripted model](tests/fixtures/sum_once.json) requests a sum, receives the tool result, and answers `42`. The answer goes to stdout; stderr reports `model_calls=2 tool_calls=1 reason=accepted`.

</details>

## Architecture

```mermaid
flowchart TD
    Sim["Contest simulator"] --- DB[(SQLite)]
    Sim --> Runtime["Shared runtime"]
    Runtime --> Agent["Agent loop"]
    CLI["Single task CLI / local console"] --> Runtime
    Agent <--> Model["Model"]
    Agent <--> Tools["Allowed tools"]
    Agent --> Check["Local answer check"]
```

- **Share definitions, not access.** Each [tool registry](src/tool/registry.rs) references only the schemas its task can use. File access and read counters are local to the task. Models still receive the allowed schemas on each request.
- **Release execution slots while waiting.** The [scheduler](src/kernel/scheduler.rs) gives up its slot during model and tool calls. The [runtime](src/kernel/runtime.rs) limits active agents, execution, model requests, and tool jobs separately.
- **Bound the conversation.** The [context manager](src/agent/context.rs) keeps tool calls paired with their results. When history exceeds the budget, it shortens large results before dropping whole rounds. The default is 64 KiB of internal JSON, not a token count.

To support another contest, keep the [agent loop](src/agent/executor.rs) and supply the model, permitted tools, and answer check. The [competition layer](src/competition) owns task selection, scoring, and submission receipts. The simulator uses a fake platform; changing a URL will not connect it to a contest.

## Memory benchmarks

In these local tests the HTTP model simulator waits for **50 distinct tasks on every round** before replying. The runtime uses 50 agent slots, 4 execution slots, 50 model slots, and 8 tool slots. These are test settings, not CLI defaults.

| Workload | Batches × agents × rounds | Peak container memory |
| --- | ---: | ---: |
| [Ledger reconciliation](tests/openai/research.rs) | 1 × 50 × 12 | 13.65 MiB |
| [Minimum-cost grid paths](tests/openai/sessions.rs) | 3 × 50 × 17 | 16.05 MiB |
| Same grids, long context, final responses padded to 1 MiB each | 3 × 50 × 17 | 115.40 MiB |

These are **whole-container** cgroup v2 `memory.peak` readings from static release builds on WSL2, with a 4 GB limit and no swap. They include the simulator, sockets, caches, and temporary files. They do not measure external model inference or a full contest.

Run both concurrency checks locally without a key:

```sh
cargo test --locked --test openai fifty_ -- --nocapture
```

This command checks correctness and concurrency. To measure memory, follow the [container benchmark instructions](docs/RESOURCES.md). The deployment targets of 6 GB host memory, 10 GB free disk, and an image no larger than 100 MB still need full-contest validation.

## Live tasks

> [!WARNING]
> Live runs send the goal and tool results to the configured provider and may incur charges. Review [the endpoint and model](examples/live.toml) and [sample workspace](examples/live) first. Use a dedicated directory containing only files you can share.

Spore supports OpenAI-compatible Responses and Chat Completions endpoints and Anthropic-compatible Messages endpoints. The sample uses `deepseek-flash` with Responses. Set `SPORE_API_KEY` securely or enter the key without the `Bearer` prefix when prompted. The script hides your input. Keep secrets out of arguments, config files, and workspaces.

```sh
cargo build --locked --release
bash examples/check-live.sh
```

The model reads `entry.txt`, follows its reference to a second file, and adds 39 + 74. The [script](examples/check-live.sh) requires **113**, two successful reads, three or four model calls, and `reason=accepted`. Each call allows up to 512 output tokens.

### Live ledger

Give the model the seven-file task from the quickstart. The [ledger script](examples/check-ledger.sh) builds offline, so run `cargo fetch --locked` first if dependencies are missing. Without `--live` it only runs the offline self-check.

```sh
bash examples/check-ledger.sh --live --max-output-tokens 2048
```

This uses only the endpoint and model from `examples/live.toml` and generates a fresh workspace. The limit is 12 requests including retries, with a 120-second deadline. The command raises the per-call output limit from 512 to 2,048 tokens.

The script exits successfully only if the model finds matching files, follows the page offsets to all five refunds (`complete_bills=5/5`), and returns the right total (`answer=879 reason=accepted`). The `find_evidence` counter tracks nonempty search results sent back to the model, including repeats on retries.

<details>
<summary>Custom tasks, configuration, and file tools</summary>

Run from the repository root after a release build. The CLI reads `SPORE_API_KEY` from the environment; only the helper scripts prompt for it.

```text
target/release/spore run --config <FILE> --goal <GOAL> [--expect <ANSWER>]
```

| TOML field | Behavior |
| --- | --- |
| `endpoint`, `model` | Use a trusted, complete HTTPS URL. Paths ending in `/responses` use streaming Responses; Spore acts only on the complete final response. Paths ending in `/messages` use non-streaming Messages. Other paths use non-streaming Chat Completions. There is no automatic fallback. |
| `workspace` | Relative paths resolve from the config file’s directory. Keep the directory stable during the run. Never use your home directory or the repository root. |
| `tools` | Omit for `read_text` only. Use `[]` to disable tools or `["read_text", "find"]` for both. Unknown or duplicate names fail before a request is sent. |
| `max_calls`, `max_output_tokens` | 1–24 requests including retries, 1–2,048 output tokens per request. Timeouts: 30 seconds per request and 120 seconds per task. |

- `find` lists one directory or searches recursively with case-sensitive substring filters (`pattern` for names, `content` for text, 1–128 bytes each). Content search also requires `read_text`. The tool skips symlinks and returns paths and first-match byte offsets, not file bodies.
- Each search descends at most 4 levels, inspects 256 entries, and scans up to 1 MiB of text. It returns 8 results by default, at most 16, with a combined path limit of 1,024 bytes. Narrow the search on `truncated=true`.
- `read_text` reads a page of 1–1,024 bytes (default 1,024). Start at a match’s `offset` or byte zero. Use a UTF-8 character boundary and allow room for at least one character. Follow `next_offset` rather than adding the page size. `reads` counts successful pages, not searches.
- `--expect` compares trimmed answers locally without sending the expected value. The model can retry within budget. A failed check prints no answer; omitting the flag returns an answer marked `reason=unverified` on stderr.
- `confirmed_tokens` sums reported input and output tokens. `unreported_calls` counts requests without usage data. Missing usage does not imply zero cost. These limits are not a spending cap.

</details>

## Simulation

The offline simulator saves task checkpoints in SQLite. Try stopping after one problem and resuming in another process:

```sh
cargo build --locked --quiet
d=$(mktemp -d)
cp target/debug/spore examples/simulation.toml "$d/"
(cd "$d" && ./spore simulate --config simulation.toml --pause-after 1)
(cd "$d" && ./spore resume --config simulation.toml)
```

The [sample contest](examples/simulation.toml) goes from `paused` to `completed` with a net score of **300**. SQLite paths are relative to the working directory. Resuming a finished run returns its report. To compare `dynamic` with `ordered`, change `strategy` and use a fresh `run_id`. These checkpoints do not restore live model conversations.

<details>
<summary>Package the offline simulator with Docker Compose</summary>

On Linux x86-64, install the static glibc development libraries. The [Dockerfile](Dockerfile) copies a prebuilt binary, so rebuild it after source changes.

```sh
RUSTFLAGS=-Ctarget-feature=+crt-static cargo build --locked --release --no-default-features --bin spore --target x86_64-unknown-linux-gnu
docker build -t spore:local .
docker compose config --quiet
docker compose run --rm spore simulate --config /etc/spore.toml --pause-after 1
docker compose run --rm spore resume --config /etc/spore.toml
```

[Compose](compose.yaml) disables networking and uses a read-only root filesystem, a non-root user, and a 256 MiB memory limit. The named volume at `/data` persists after container removal. Keep more than 2 GB free for database writes. To repeat the demo, use a fresh Compose project name for both runs. This image starts the simulator, not a contest submission service.

</details>

## Local console

Start the [local workbench](console/main.rs) from the repository root on Linux or WSL:

```sh
bash examples/workbench.sh
```

The [launcher](examples/workbench.sh) imports [examples/live.toml](examples/live.toml) by default and starts without a key prompt. Open the printed loopback address (normally [127.0.0.1:7878](http://127.0.0.1:7878/); a busy port triggers a new one). **Opening, previewing and refreshing never call the model.**

- **新建会话**: Manage models under **设置 → 模型管理**, then choose one beside the send arrow. Ordinary chats have no directory access. Use **项目 +** to browse local folders (including Windows drives mounted in WSL) or enter a path manually. Open a dedicated, shareable folder, click **选择此文件夹**, then confirm read-only permissions and save. Browsing alone does not grant access or upload files. Removing a project leaves the files intact and makes its chats read-only.
- **发送**: Press Enter or click the arrow to send ordinary text (8192 bytes maximum) and recent conversation directly to the selected model. Shift+Enter adds a newline. Charges may apply. Attachments, directory tools, deep tasks, reviewers and forwarding history to a different model or endpoint still require confirmation. Attach up to three nonempty UTF-8 text files (16 KiB combined) per turn. The files are not replayed, but responses may quote them. Live answers are unverified.
- Follow-ups reuse recent successful question/answer pairs (24 KiB internal JSON budget), not raw tool transcripts. Changing models requires explicit confirmation before sharing history; changing projects requires a new chat. Use Ctrl+K to search projects and messages. The last 20 search terms and the theme preference are local to the browser origin. The theme initially follows the system. Use the moon or sun in the top right to switch modes.
- **工具 / 运行详情**: Narrow tool access and request/output limits or set tool concurrency (1–4). Restrictions carry over. Optional reviewers default to off each turn. Each of 1–3 reviewers reserves one request and inherits no tools or conversation; at least three requests must remain for the parent. Inspect activity, usage receipts and memory. One chat turn runs at a time. Stopping cannot recall requests already sent.

Choose **工具 → 本轮运行模式** before sending. Both modes share the confirmed request budget, per-request output ceiling and 120-second deadline. Only explicit length truncation triggers regeneration. The workbench discards partial output and never executes a partial tool call.

| Mode | Behavior |
| --- | --- |
| 日常对话 (default) | At most one retry for consecutive truncations, no handoff. |
| 深度任务 (this turn only) | Requires at least three parent requests after reserving reviewers. Stages reuse evidence and tool counts, prompt a change of approach when stuck and reserve the last request for answering without tools. The parent starts at half the output ceiling (at least 1,024 tokens where allowed) and can raise the limit on up to two consecutive retries, never above that ceiling. |

Projects with read access can select a page size of 1, 2 or 4 KiB (default 4 KiB). **运行详情** shows handoff and truncation retry counts. Handoffs do not reset the stagnation guard or write files to the project. Stopped or interrupted turns do not restart automatically.

Under **模型管理 → 添加模型**, enter the API address and key. Select Chat Completions (default), Responses or Messages (Anthropic) directly in the form, or paste a complete endpoint. **获取模型** sends the entered key to that service’s `/models` endpoint without chat or file data. Select a model and save, or enter the model ID manually. New entries default to 8,192 output tokens per request, adjustable up to 16,384 in **高级设置**. Existing settings and launch-time limits remain in force.

**测试** sends one fixed message, shows the result in place and may incur charges. It never creates a chat, includes history or files, or invokes tools. Follow-ups in legacy test chats no longer inherit the probe budget. Page-entered keys stay in server memory for that entry, endpoint and model, not in browser storage or SQLite. Re-enter them after a service restart. Only exact HTTPS endpoints approved at launch via `--config` or `--endpoint` can use `SPORE_API_KEY`. HTTP loopback never inherits the environment key.

Use only on a trusted single-user machine. Do not forward the port. Projects, non-secret model settings and up to 32 conversations of 32 turns each persist in local unencrypted SQLite at `~/.local/share/spore/workbench.sqlite3`. Set `SPORE_DATA_DIR` to choose another private directory (mode 700, one instance per directory). Closing a tab does not stop execution. Restarting restores history without resending messages. **设置 → 数据与隐私** can clear chats.

To manage data without any approved endpoints, run `cargo run --locked --features console --example console`. The web server and assets are separate from the `spore` binary and the Docker image.

## Development

Run `cargo test --locked --all-targets` for the local suite. The design notes and CLI diagnostics are currently in Chinese.

- [Developer guide](docs/DEVELOPMENT.md) · [Implementation status](docs/PROGRESS.md) · [Resource measurements](docs/RESOURCES.md)
- **Runtime:** [Resource budgets](docs/decisions/0001-runtime.md) · [Agent assembly](docs/decisions/0002-agent-assembly.md) · [Session baseline](docs/decisions/0009-session-baseline.md)
- **Execution:** [Model gateway](docs/decisions/0005-model-gateway.md) · [Tools](docs/decisions/0006-tools.md) · [Agent loop](docs/decisions/0007-react-loop.md)
- **Extensions:** [Contest scheduling](docs/decisions/0003-competition.md) · [Skills](docs/decisions/0004-agent-skills.md) · [Delegation](docs/decisions/0008-agent-delegation.md)

## License

[GNU Affero General Public License v3.0](LICENSE)
