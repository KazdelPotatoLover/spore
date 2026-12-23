# spore

**接手开发**：先读[50 路连续会话计划与验收标准](docs/decisions/0009-session-baseline.md)，再看[当前断点](docs/PROGRESS.md)。50 路指模型请求同时在途，已用[本地 HTTP 夹具验证](docs/RESOURCES.md)。在线入口只运行一道独立任务，不接入比赛平台。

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

先执行上面的静态构建。镜像直接打包同一程序，每次源码变动都要重新编译再构建镜像。比赛宿主只需运行镜像和 Compose 文件，不需要 Cargo 或源码。

```sh
docker build -t spore:local .
docker compose config --quiet
docker compose run --rm spore simulate --config /etc/spore.toml --pause-after 1
docker compose run --rm spore resume --config /etc/spore.toml
```

Compose 默认禁网、非特权、只读根目录。数据库保存在项目命名卷 `/data`，删除容器不会删除该卷。换一场演示可给两条运行命令指定同一个新项目名（`docker compose -p spore-demo2 run …`）。数据卷需要给数据库写入留出超过 2 GB 的可用空间；命名卷本身不限制磁盘容量。
