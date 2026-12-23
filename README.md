# Spore（孢子）

Spore 是一个面向资源受限环境的 Rust 多 Agent 并发运行时。首版只做**目标驱动**：用户给出目标和约束，Spore 按任务装配 Agent、调度执行并验收结果。Agent 根据需要制定或调整计划。

**接手开发**：先读[50 路连续会话计划与验收标准](docs/decisions/0009-session-baseline.md)，再看[当前断点](docs/PROGRESS.md)。50 路指模型请求同时在途，已用[本地 HTTP 夹具验证](docs/RESOURCES.md)。在线入口只运行一道独立任务，不接入比赛平台。

## 从哪里开始

首次使用先在仓库根目录执行 `cargo run --locked -- run --fixture tests/fixtures/sum_once.json`，应输出 `42`。依赖就绪后，运行 `bash examples/check-ledger.sh` 验证真实文件查找与分页读取，预期净额 `879`。两项均不请求模型。

| 路径 | 已接通的组件 | 验证范围 |
| --- | --- | --- |
| [离线单题](src/main.rs) | 脚本化模型、测试工具 → Agent → 本地验收 | 工具调用与回填，不衡量模型能力 |
| [在线单题](src/live.rs) | 指定模型、任务工具清单 → Agent → 可选答案比对 | 单题，不走比赛选题或提交 |
| [模拟赛与恢复](src/competition/simulation.rs) | 假平台、假模型、单槽运行时、SQLite | 按题暂停与恢复，不恢复在线会话 |
| [并发回归](tests/openai/sessions.rs) | 共享运行时、本地 HTTP 模型夹具 | 50 路同时在途、跨轮证据、许可回收 |

**跨比赛复用边界**：[Agent 循环](src/agent/executor.rs)只依赖模型、工具和验收函数等输入；[竞赛层](src/competition)负责题目、策略、计分和回执。当前模拟赛直接使用 `FakeCompetition`，不能只换一个地址就参加另一场比赛。技能、委派和环境租约已有库级测试，未默认接入在线单题。当前不提供 MCP 客户端或真实赛题提交入口。

## 在线单题：deepseek-flash

**会外发题面和工具结果，可能计费。** 在 Linux 或 WSL 仓库根目录，先核对[完整端点和模型名](examples/live.toml)，确认 [样例目录](examples/live) 中只有可外发的资料，再执行：

```sh
cargo build --locked --release
bash examples/check-live.sh
```

[验收脚本](examples/check-live.sh)使用 `SPORE_API_KEY`。未配置时，可在本地交互终端输入不带 `Bearer` 前缀的密钥，输入不回显，脚本退出后不保留。不要把密钥写入配置、命令参数或工作目录。

模型先读 `entry.txt`，再根据其中的文件名读第二笔费用。脚本要求退出码为 0、答案为 `113`（39 + 74）、`reads=2`、`model_calls=3` 或 `4` 且 `reason=accepted`。只猜对答案不能通过样例。样例每次最多输出 512 Token，最多请求 4 次（含重试）。

自定义任务使用 `target/release/spore run --config <文件> --goal <目标> [--expect <答案>]`，需事先配置环境变量。只使用可信配置：

- `endpoint` 是完整 HTTPS 地址。路径以 `/responses` 结尾时请求流式 Responses，收齐后按完整终态处理；其他路径使用非流式 Chat Completions。不自动切换协议或 `model`。
- `workspace` 的相对路径按配置文件所在目录解析。只放可外发的资料，运行中不要改动目录，不要指向整个仓库或用户主目录。
- `tools` 可选。省略时仍只开放 `read_text`；`tools = []` 不向模型提供工具；确需查找资料时设 `tools = ["read_text", "find"]`。重复或未知名称会在联网前报错。目录和权限按任务隔离，工具定义进程内共享。
- `max_calls` 为 1–24，`max_output_tokens` 为 1–2048。每次请求限时 30 秒，整个任务 120 秒。标准错误报告请求数、成功读取数、已确认的输入和输出 Token 合计（`confirmed_tokens`）和缺少用量的请求数（`unreported_calls`）。缺回执不代表免费，这些限制不是金额上限。
- `--expect` 仅在本地去除首尾空白后精确比对，不发送标准答案。候选未通过时可在预算内纠正，最终失败不输出答案。省略时，标准输出仍给出模型答案，但诊断标为 `reason=unverified`。

### 查找与分页读取

- `read_text(path, offset?, limit?)`：从 UTF-8 字符边界开始，字节偏移默认 0，单页 1–1024 字节，默认 1024。若 `truncated=true`，用返回的 `next_offset` 续读，不要自行累加页长。页首切进字符或页长放不下一个完整字符时会拒绝。
- `find(path?, pattern?, content?, limit?)`：不带筛选时列一层目录，默认从工作区根开始；带筛选时递归查找。文件名和正文均按区分大小写的非空子串匹配，各最多 128 字节，不解释为正则或通配符。只授权 `find` 时可以列目录和查文件名；查正文还需 `read_text`。只返回相对路径、类型和正文首次命中的字节偏移，可直接传给 `read_text`。
- 每次查找最多深入 4 层子目录、检查 256 个目录项、扫描共 1 MiB 正文。遍历时跳过符号链接。默认返回 8 项，最多 16 项，路径合计最多 1024 字节。`truncated=true` 表示结果可能不全，先缩小目录或筛选范围。`reads` 只统计成功的 `read_text` 调用，包含续页，不含搜索。

不使用密钥即可验证：[50 路离线对账题](tests/openai/research.rs)使用本地 HTTP 夹具，每题一次查找、十次读取、一次最终回答。运行 `cargo test --locked --offline --test openai research:: -- --nocapture`，资源数据见[内存复测](docs/RESOURCES.md)。

### 独立对账样例

在 Linux / WSL 仓库根目录运行 [验收脚本](examples/check-ledger.sh)。脚本用 Cargo 离线构建[对账程序](examples/ledger.rs)；首次使用如缺少依赖，先运行一次 `cargo fetch --locked`。无参数或传入 `--self-check` 都不会调用模型：

```sh
bash examples/check-ledger.sh
```

程序在临时目录生成 5 份有效账单和 2 份干扰文件，调用真实的 `find` 和 `read_text`，按命中偏移读取、按下一页偏移续读，共 10 次读取，净额应为 **879**。这是资料和工具自检，不测试模型推理。

**可选，联网且可能计费**：确认 [live.toml](examples/live.toml) 中的端点和模型可信后，运行 `bash examples/check-ledger.sh --live --max-output-tokens 2048`。认证方式同在线单题。只复用该配置的端点和模型，向模型发送本题目标和临时资料的工具结果。最多 12 次请求（含重试）、120 秒；单次输出默认 512 Token，可显式指定 1–2048。验收同时要求答案为 879、查找有命中、五份账单均按续页偏移读到退款额。`find_evidence` 统计回填的非空命中证据，重试时可能重复，不等于执行次数。只有 `complete_bills=5/5`、`reason=accepted` 且退出码为 0 才通过。

## 离线单题

在仓库根目录执行：

```sh
cargo run --locked --quiet -- run --fixture tests/fixtures/sum_once.json
```

本地假模型请求两次，测试工具执行一次。标准输出为 `42`，状态和次数写入标准错误。运行不需要模型密钥。首次构建需备好 Cargo 依赖；缓存齐全时可在 `--locked` 后加 `--offline`。该夹具验证执行协议，不代表真实比赛表现。

## 离线模拟赛与恢复

模拟赛只用内置算术题和假模型，不访问外部平台。以下命令在 Linux x86_64 仓库根目录执行。构建机需要 Rust、C 编译器和静态 glibc 开发库；已缓存 Cargo 依赖时可加 `--offline`。

```sh
RUSTFLAGS=-Ctarget-feature=+crt-static cargo build --locked --release --target x86_64-unknown-linux-gnu
d=$(mktemp -d)
cp target/x86_64-unknown-linux-gnu/release/spore examples/simulation.toml "$d/"
(cd "$d" && ./spore simulate --config simulation.toml --pause-after 1)
(cd "$d" && ./spore resume --config simulation.toml)
```

首题后输出 `paused`，恢复后输出 `completed`。固定样例 `arithmetic-1` 的 `dynamic` 策略净分为 300，时间为模拟毫秒。相对数据库路径按进程工作目录解析，保留该目录即可恢复。同库同名场次不能重建；再次恢复只返回已完成的报告。对照题序策略时，另取 `run_id` 并将 `strategy` 改为 `ordered`。

### Alpine 容器

先执行上面的静态构建。镜像直接打包同一程序，每次源码变动都要重新编译再构建镜像。演示宿主只需镜像和 Compose 文件，不需要 Cargo 或源码。默认命令运行离线模拟赛，并非正式参赛镜像入口。

```sh
docker build -t spore:local .
docker compose config --quiet
docker compose run --rm spore simulate --config /etc/spore.toml --pause-after 1
docker compose run --rm spore resume --config /etc/spore.toml
```

Compose 默认禁网、非特权、只读根目录。数据库保存在项目命名卷 `/data`，删除容器不会删除该卷。换一场演示可给两条运行命令指定同一个新项目名（`docker compose -p spore-demo2 run …`）。数据卷需要给数据库写入留出超过 2 GB 的可用空间；命名卷本身不限制磁盘容量。

## 运行目标与部署方式

按项目讨论确认的预算，Spore 要在 **6 GB 内存、10 GB 可用磁盘**的环境中长期稳定运行数十个 Agent。模型推理默认走外部 API。首选 Docker / OCI 镜像部署，保留单二进制部署，镜像目标不超过 100 MB。

运行时采用 Rust、Tokio 和内嵌 SQLite。Agent 是带状态的数据，不是独立进程。所有 Agent 共享执行内核，按需加载不同的技能、工具和上下文。

## 设计文档

**开发入口：[Spore 开发与交接手册](docs/DEVELOPMENT.md)**。首次接手从第 01–03 节的离线单题样例开始；实现具体模块查第 04–13 节；排期、验收与跨模型交接见第 14–16 节。手册区分已采纳的决策、建议实现和待核实的赛事条件。

| 文档 | 开发时查阅的内容 |
| --- | --- |
| [ADR-001 运行时与资源基线](docs/decisions/0001-runtime.md) | 调度边界、背压、持久化、磁盘预算和部署验收 |
| [ADR-002 动态装配型 Agent](docs/decisions/0002-agent-assembly.md) | 能力组成、装配过程、权限、状态恢复和委派边界 |
| [ADR-003 竞赛调度与题目环境](docs/decisions/0003-competition.md) | 计分规则、选题依据、环境租约、待核实条件 |
| [ADR-004 技能包兼容与按需加载](docs/decisions/0004-agent-skills.md) | Agent Skills 标准入口、可选的 Spore 扩展、脚本执行边界 |
| [ADR-005 统一模型接口](docs/decisions/0005-model-gateway.md) | 单模型与多模型配置、协议适配、共享调用额度 |
| [ADR-006 工具系统](docs/decisions/0006-tools.md) | 内置工具、脚本依赖、执行限制与 MCP 接入边界 |
| [ADR-007 Agent 执行循环](docs/decisions/0007-react-loop.md) | ReAct、并行工具调用、停止条件与中断恢复 |
| [ADR-008 受控子 Agent 委派](docs/decisions/0008-agent-delegation.md) | 首版允许主 Agent 按需创建一层子 Agent，共享任务预算 |
| [ADR-009 连续会话基线](docs/decisions/0009-session-baseline.md) | 50 路在途、跨轮证据、内存与正式环境验收口径 |

首个应用场景是限时 Agent 竞赛。竞赛层决定优先推进哪道题，通用内核负责执行和资源上限。以首场比赛的设计假设为例，**同时最多开启三个题目容器，不等于只能推进三道题。** 不依赖环境的题目可以继续离线分析。换赛时应重新核对环境名额、计分规则和授权范围。

后续新增功能时，先核对常驻内存、磁盘增长、外部依赖、并发影响和回收方式。若与基线冲突，记录取舍后再调整；不要默认放宽预算。
