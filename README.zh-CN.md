# Spore（孢子）

**面向内存受限环境的 Rust 多 Agent 运行时。**

[English](README.md) · **简体中文**　|　[快速开始](#快速开始) · [本地工作台](#本地控制台) · [工作原理](#工作原理) · [内存实测](#内存实测) · [接入模型](#接入模型) · [离线模拟赛](#离线模拟赛)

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
    CLI["单题命令行 / 本地工作台"] --> Runtime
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

Spore 支持 OpenAI 兼容的 Responses、Chat Completions 和 Anthropic 兼容的 Messages 接口。样例通过 Responses 调用 `deepseek-flash`。可预先设置环境变量 `SPORE_API_KEY`，或按脚本提示在终端输入不含 `Bearer` 前缀的密钥，输入时不回显。不要把密钥写入命令参数、配置文件或工作区。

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
| `endpoint`、`model` | 使用可信的完整 HTTPS 地址。路径以 `/responses` 结尾时请求流式 Responses，只处理完整终态；`/messages` 走非流式 Messages，其他路径走非流式 Chat Completions。不自动切换协议或模型。 |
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
RUSTFLAGS=-Ctarget-feature=+crt-static cargo build --locked --release --no-default-features --bin spore --target x86_64-unknown-linux-gnu
docker build -t spore:local .
docker compose config --quiet
docker compose run --rm spore simulate --config /etc/spore.toml --pause-after 1
docker compose run --rm spore resume --config /etc/spore.toml
```

[Compose](compose.yaml) 默认禁网、使用只读根目录和非 root 用户，内存上限为 256 MiB。删除容器后，挂载到 `/data` 的命名卷仍保留。数据库写入需要超过 2 GB 的可用空间。再次演示时，为两条运行命令指定同一个新项目名。镜像默认启动模拟赛，不提供正式比赛提交服务。

</details>

## 本地控制台

在 Linux 或 WSL 的项目根目录启动 [Agent 工作台](console/main.rs)：

```sh
bash examples/workbench.sh
```

[启动脚本](examples/workbench.sh)默认导入 [deepseek-flash 示例配置](examples/live.toml)，不再等待终端输入。打开终端打印的地址，默认是 [127.0.0.1:7878](http://127.0.0.1:7878/)，端口被占用时会分配新端口。**打开、预览和刷新都不调用模型。**

1. **接入模型**：「设置 → 模型管理 → 添加模型」，填写 API 地址和 API Key，在主表单选择 Chat Completions（默认）、Responses 或 Messages（Anthropic）。完整接口地址会自动识别协议。点「获取模型」选择并保存，或手动填写模型 ID。新建模型默认每次最多输出 8192 Token，「高级设置」可调至 16384。已有配置不自动提额，启动配置的授权上限仍生效。
2. **发送**：在发送箭头左侧切换模型。日常纯文字按 Enter 或点箭头直接发送，Shift+Enter 换行，消息上限 8192 字节。消息和最近问答会发给所选模型，可能计费。附带文件、启用目录工具、深度任务或复核时会先预览确认。文本附件仅用于本轮，最多 3 个非空 UTF-8 文件、合计 16 KiB；回答中引用的内容仍可能进入历史。模型回答未经本地验算。
3. **继续追问**：同一会话发送最近完整、成功的问答对（内部编码合计最多 24 KiB），不重放工具原文。更换模型或端点时须明确确认历史转发；不愿转发请新建会话。更换项目必须新建会话。
4. **工具和运行详情**：可收紧只读工具、请求和输出上限，调整工具并发（1–4）。收紧后的设置沿用；复核子 Agent 每轮默认关闭，可显式允许 1–3 个，每个预留一次模型请求，不继承对话或工具，主任务至少保留三次。点右上角查看主子任务、回执和内存。工作台一次运行一轮，停止无法撤回已发出的请求。
5. **项目**：点左侧「项目 +」或输入框旁「+ → 添加项目目录」，从主目录、WSL 挂载的 Windows 盘符、临时目录或启动配置的快捷入口逐级打开文件夹。可筛选当前层，也可切换到「手动输入」。进入独立的资料目录后点「选择此文件夹」，核对只读权限并保存。仅浏览不会授权或上传文件；主目录、盘符根目录和含 `.git` 或 `.env` 的目录只能浏览。项目内按需查找、读取，仍须只放允许外发的文件。移除项目不删目录，原会话仅供回看。试用时可选启动配置提供的 `examples/live`，询问“请读 entry.txt，按线索核对两笔费用”。
6. **搜索与外观**：点击侧栏放大镜或按 Ctrl+K，搜索项目名、对话标题或问答内容；方向键选中后回车定位，Esc 关闭。最近 20 个搜索词仅存于当前浏览器来源，可单删或清空。首次打开跟随系统，点右上角月亮或太阳切换夜间和白天模式，浏览器记住选择。

在输入框旁打开 **工具 → 本轮运行模式**。两种模式共用本轮请求总数、单次输出上限和 120 秒时限。仅在服务明确报告长度截断时重新生成，不拼接残缺回答，也不执行残缺工具调用。

| 模式 | 适用场景与行为 |
| --- | --- |
| 日常对话（默认） | 简短问答、查资料。连续截断最多重试 1 次，不自动接力。 |
| 深度任务（仅本轮） | 多步核对。扣除复核预留后主任务至少需要 3 次请求。每阶段复用本轮证据和工具统计，提示更换无效策略；若用到最后一次请求，只允许回答。主任务初始输出上限为本轮上限的一半（至少 1024 Token，但不超过授权），连续截断最多重试 2 次，逐步放宽至本轮上限。 |

项目授权「读取文本」后，单页上限可选 1、2、4 KiB（默认 4 KiB）。「运行详情」显示接力和截断重试次数。接力不重置重复调用计数，也不在项目中写交接文件。停止或重启后不会自动续跑。

**连接测试**：点「测试」直接向该模型发送一条固定短消息，可能计费，在模型旁显示成功或失败。不新建会话、不发送历史或文件、不运行工具，不占用对话的请求和输出额度。旧版测试会话仍可查看，继续提问不再继承测试的 1 次请求、16 Token 限制。

**凭证和授权**：先核对服务地址。「获取模型」向该服务的 `/models` 接口发送本次输入的密钥，不发送对话或文件。保存、切换模型不发起模型请求。网页密钥只在本机服务内存中用于该条记录的完整地址和模型，不写入 SQLite 或浏览器存储。刷新页面仍可用，服务重启后需重新输入；可在「编辑 → 高级设置」清除。环境变量 `SPORE_API_KEY` 仍仅用于启动时通过 `--config` 或 `--endpoint` 明确授权的 HTTPS 地址。本机 HTTP 回环不继承终端密钥。

只在可信单用户机器使用，不转发端口。模型配置、项目和问答保存在 `~/.local/share/spore/workbench.sqlite3`（本地未加密，目录权限 700），可用 `SPORE_DATA_DIR` 指定独立目录。每份资料库同时仅一个实例，最多 32 个会话，每个 32 轮。关闭页面不停止任务；服务重启可恢复历史，不重发请求。可在「设置 → 数据与隐私」清除聊天。运行详情中的内存为进程或系统级读数。

无授权端点时也可运行 `cargo run --locked --features console --example console` 管理本机资料。工作台是独立示例，页面和 HTTP 服务不进入 `spore` 主程序或比赛镜像。

## 参与开发

运行 `cargo test --locked --all-targets` 执行本地测试。以下文档和命令行诊断目前使用中文。

- [开发手册](docs/DEVELOPMENT.md) · [实现进度](docs/PROGRESS.md) · [资源实测](docs/RESOURCES.md)
- **运行时**：[资源预算](docs/decisions/0001-runtime.md) · [Agent 装配](docs/decisions/0002-agent-assembly.md) · [连续会话基线](docs/decisions/0009-session-baseline.md)
- **执行过程**：[模型网关](docs/decisions/0005-model-gateway.md) · [工具系统](docs/decisions/0006-tools.md) · [Agent 执行循环](docs/decisions/0007-react-loop.md)
- **扩展能力**：[竞赛调度](docs/decisions/0003-competition.md) · [技能包](docs/decisions/0004-agent-skills.md) · [子 Agent 委派](docs/decisions/0008-agent-delegation.md)

## 许可证

[GNU Affero 通用公共许可证第 3 版（AGPL-3.0）](LICENSE)
