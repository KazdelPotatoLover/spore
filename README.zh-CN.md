# Spore（孢子）

**面向内存受限环境的 Rust 多 Agent 运行时。**

[English](README.md) · **简体中文**　|　[快速开始](#快速开始) · [工作原理](#工作原理) · [内存实测](#内存实测) · [接入模型](#接入模型) · [离线模拟赛](#离线模拟赛)

在 Spore 的[并发对账测试](tests/openai/research.rs)里，50 个 Agent 读取同一个路径 `archive/1.log`，看到的却是 50 笔不同的金额。它们在一个进程里共用 `find` 和 `read_text` 的定义，每个任务有自己的工作目录、权限和对话历史。

Spore 最初为限时 Agent 竞赛设计。你可以用真实模型跑一道题，在本机验证多轮并发，或暂停并恢复一场模拟赛。**目前还没有真实比赛平台适配器或 MCP 客户端。**

## 快速开始

在 Linux 或 WSL 中安装支持 Rust 2024 的稳定版工具链，以及编译内置 SQLite 所需的 C 编译器。首次构建可能需要下载依赖。**无需模型或 API 密钥。**

```sh
git clone https://github.com/KazdelPotatoLover/spore.git
cd spore
cargo run --locked --quiet --example ledger
```

[对账样例](examples/ledger.rs)在临时目录生成 7 份文件。程序先用 `find` 找出 5 份有效账单，再用 `read_text` 读取每笔计入额，翻到下一页找出退款额。共读取 **10 次**，净额为 **879**：

```text
离线资料自检通过：7 份文件、5 份有效、10 次读取，净额 879，模型请求 0
```

这一步直接检验真实文件工具。想让模型自己决定如何查找、翻页，并核对它实际读到了哪些证据，可以试试[在线对账](#在线对账)。

<details>
<summary>不接模型服务，如何验证 Agent 执行循环？</summary>

```sh
cargo run --locked --quiet -- run --fixture tests/fixtures/sum_once.json
```

[脚本化模型](tests/fixtures/sum_once.json)请求求和，收到工具结果后回答 `42`。标准输出只打印答案，标准错误中包含 `model_calls=2 tool_calls=1 reason=accepted`。

</details>

## 工作原理

```mermaid
flowchart TD
    Sim["模拟赛"] --- DB[(SQLite)]
    Sim --> Runtime["共享运行时"]
    Runtime --> Agent["Agent 执行循环"]
    CLI["单题命令行"] --> Agent
    Agent <--> Model["模型"]
    Agent <--> Tools["已授权工具"]
    Agent --> Check["本地验收"]
```

- **共享定义，按任务授权。** 每个[工具注册表](src/tool/registry.rs)只引用本题获准使用的工具定义。文件访问范围、读取计数按任务隔离。调用模型时，仍需随每次请求发送获准的工具定义。
- **等待时让出执行名额。** 等待模型或工具返回期间，[调度器](src/kernel/scheduler.rs)允许其他任务继续推进。[运行时](src/kernel/runtime.rs)分别限制存续 Agent、正在推进的任务、在途模型请求和工具作业的数量。
- **限制对话历史大小。** [上下文管理器](src/agent/context.rs)成对保留工具调用和结果。超出预算时，先压缩大结果，再按整轮移除历史。默认预算是内部 JSON 的 64 KiB，不是 Token 数。

换一场比赛时，可以复用 [Agent 执行循环](src/agent/executor.rs)，为任务提供模型、获准工具和验收函数。选题、计分与提交回执归[竞赛层](src/competition)负责。目前模拟赛使用本地假平台，不能只改地址就接入正式比赛。

## 内存实测

本地 HTTP 模拟服务每轮都要等到 **50 个不同任务的请求同时在途**才回复。测试给运行时分配 50 个 Agent 名额、4 个执行名额、50 个模型请求名额和 8 个工具名额。这组参数仅用于测试，不是命令行默认值。

| 负载 | 批次 × Agent 数 × 轮数 | 整个容器的内存峰值 |
| --- | ---: | ---: |
| [多文件对账](tests/openai/research.rs) | 1 × 50 × 12 | 13.65 MiB |
| [网格最低费用路径](tests/openai/sessions.rs) | 3 × 50 × 17 | 16.05 MiB |
| 同一组路径题，长上下文，末轮每份响应填充至 1 MiB | 3 × 50 × 17 | 115.40 MiB |

数据来自 WSL2 上静态编译的 release 测试程序，容器限额 4 GB，禁用交换。cgroup v2 的 `memory.peak` 统计**整个容器**，包含本地模拟服务、套接字、缓存和临时文件，不含外部模型推理，也不代表整场比赛的峰值。

无需密钥，在本机验证两组并发任务：

```sh
cargo test --locked --test openai fifty_ -- --nocapture
```

这条命令只验证答案和并发行为。容器限额、内存采样和高压参数见[资源实测报告](docs/RESOURCES.md)。整机 6 GB 内存、10 GB 可用磁盘和不超过 100 MB 的镜像是部署目标，仍需完整赛程验收。

## 接入模型

> [!WARNING]
> 在线任务会将目标和工具结果发送给模型服务，可能产生费用。请先核对[端点与模型名](examples/live.toml)及[样例工作区](examples/live)。使用独立目录，只放允许外发的资料。

Spore 支持兼容 OpenAI 的 Responses 和 Chat Completions 接口。样例通过 Responses 调用 `deepseek-flash`。可预先设置环境变量 `SPORE_API_KEY`，或按脚本提示在终端输入不含 `Bearer` 前缀的密钥，输入时不回显。不要把密钥写入命令参数、配置文件或工作区。

```sh
cargo build --locked --release
bash examples/check-live.sh
```

模型先读 `entry.txt`，再根据其中的文件名读取第二笔费用，计算 39 + 74。[验收脚本](examples/check-live.sh)要求答案为 **113**、成功读取两次、请求模型三到四次，且 `reason=accepted`。每次最多输出 512 Token。

### 在线对账

让模型处理快速开始中的 7 份文件。[对账脚本](examples/check-ledger.sh)采用离线构建，若缺少依赖，先执行 `cargo fetch --locked`。不加 `--live` 时只运行离线自检。

```sh
bash examples/check-ledger.sh --live --max-output-tokens 2048
```

在线对账仅复用 `examples/live.toml` 的端点和模型，另建临时工作区。整题限时 120 秒，最多请求 12 次（含重试）。这条命令把每次输出上限从默认的 512 Token 调到 2048 Token。

模型必须查到匹配文件、按续页偏移读到五份账单的退款额（`complete_bills=5/5`），并算对净额（`answer=879 reason=accepted`），脚本才会以退出码 0 结束。`find_evidence` 统计回填给模型的非空查找结果，重试时可能重复计数。

<details>
<summary>自定义任务、配置字段与文件工具</summary>

构建 release 后在仓库根目录执行。命令行程序从环境变量 `SPORE_API_KEY` 读取密钥，只有辅助脚本支持交互输入。

```text
target/release/spore run --config <FILE> --goal <GOAL> [--expect <ANSWER>]
```

| TOML 字段 | 行为 |
| --- | --- |
| `endpoint`、`model` | 使用可信的完整 HTTPS 地址。路径以 `/responses` 结尾时请求流式 Responses，只处理完整终态；其他路径走非流式 Chat Completions。不自动切换协议或模型。 |
| `workspace` | 相对路径从配置文件所在目录解析。运行中不要改动目录，也不要指定用户主目录或整个仓库。 |
| `tools` | 省略时只开放 `read_text`。设为 `[]` 禁用工具，设为 `["read_text", "find"]` 同时开放两项。重复或未知名称会在联网前报错。 |
| `max_calls`、`max_output_tokens` | 整题请求 1–24 次（含重试），每次输出上限 1–2048 Token。单次请求限时 30 秒，整题限时 120 秒。 |

- `find` 默认列出一层目录。提供文件名 `pattern` 或正文 `content` 后，按区分大小写的子串递归查找，每个筛选条件为 1–128 字节。查正文还需要 `read_text` 权限。工具跳过符号链接，返回路径和正文首次命中的字节偏移，不返回正文。
- 每次查找最多深入 4 层子目录、检查 256 项、扫描 1 MiB 正文。默认返回 8 项，最多 16 项，路径合计最多 1024 字节。遇到 `truncated=true` 时请缩小范围。
- `read_text` 每页读取 1–1024 字节，默认 1024 字节。从命中的 `offset` 或文件开头读起，起点须为 UTF-8 字符边界，页长至少能容纳一个完整字符。用 `next_offset` 续页，不要自行累加页长。`reads` 只统计成功读取的页数，不含查找。
- `--expect` 在本地去除首尾空白后精确比对，不把标准答案发给模型。候选未通过时模型可在预算内纠正。最终失败不输出答案；省略该参数仍会返回答案，并在标准错误中标明 `reason=unverified`。
- `confirmed_tokens` 汇总已报告的输入和输出 Token，`unreported_calls` 统计缺少用量的请求数。缺少回执不代表免费，这些限制也不是金额上限。

</details>

## 离线模拟赛

模拟器把任务检查点写入 SQLite。可以在首题结束后暂停，再从另一个进程恢复：

```sh
cargo build --locked --quiet
d=$(mktemp -d)
cp target/debug/spore examples/simulation.toml "$d/"
(cd "$d" && ./spore simulate --config simulation.toml --pause-after 1)
(cd "$d" && ./spore resume --config simulation.toml)
```

[示例场次](examples/simulation.toml)的状态从 `paused` 变为 `completed`，最终净分 **300**。数据库的相对路径按进程工作目录解析。恢复已完成的场次会直接返回报告。要对比 `dynamic` 和 `ordered`，修改 `strategy` 并换一个 `run_id`。这些检查点不恢复在线模型的对话。

<details>
<summary>使用 Docker Compose 打包和运行离线模拟赛</summary>

在 Linux x86-64 上安装静态 glibc 开发库。[Dockerfile](Dockerfile) 直接复制预编译的程序，修改源码后需要重新编译再构建镜像。

```sh
RUSTFLAGS=-Ctarget-feature=+crt-static cargo build --locked --release --target x86_64-unknown-linux-gnu
docker build -t spore:local .
docker compose config --quiet
docker compose run --rm spore simulate --config /etc/spore.toml --pause-after 1
docker compose run --rm spore resume --config /etc/spore.toml
```

[Compose](compose.yaml) 默认禁网、使用只读根目录和非 root 用户，内存上限为 256 MiB。删除容器后，挂载到 `/data` 的命名卷仍保留。数据库写入需要超过 2 GB 的可用空间。再次演示时，为两条运行命令指定同一个新项目名。镜像默认启动模拟赛，不提供正式比赛提交服务。

</details>

## 参与开发

运行 `cargo test --locked --all-targets` 执行本地测试。以下文档和命令行诊断目前使用中文。

- [开发手册](docs/DEVELOPMENT.md) · [实现进度](docs/PROGRESS.md) · [资源实测](docs/RESOURCES.md)
- **运行时**：[资源预算](docs/decisions/0001-runtime.md) · [Agent 装配](docs/decisions/0002-agent-assembly.md) · [连续会话基线](docs/decisions/0009-session-baseline.md)
- **执行过程**：[模型网关](docs/decisions/0005-model-gateway.md) · [工具系统](docs/decisions/0006-tools.md) · [Agent 执行循环](docs/decisions/0007-react-loop.md)
- **扩展能力**：[竞赛调度](docs/decisions/0003-competition.md) · [技能包](docs/decisions/0004-agent-skills.md) · [子 Agent 委派](docs/decisions/0008-agent-delegation.md)

## 许可证

[GNU Affero 通用公共许可证第 3 版（AGPL-3.0）](LICENSE)
