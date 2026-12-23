# Spore 在离线测试中支持 50 个 Agent 同时进行 17 轮对话

在 4 GB 限额内，50 个 Agent 能同时完成依赖多轮证据的路径题。每轮均有 50 个模型请求在途，不是让 50 个空闲任务排队使用少数连接。结论只适用于运行时和本地 HTTP 模型夹具，不能据此推断真实模型答题率或整场比赛的资源上限。

## 共享工具与按需装配：50 路复测

2026-12-22，基线 `4c64132` 与在此基础上实现共享定义、分页和检索的工作树对照。沿用下文的 WSL2、静态 release 测试、禁网容器和 50/4/50/8 许可配置。每个数据点是独立 cgroup 的 `memory.peak`，包含本地模拟服务、套接字、缓存和临时盘，不是工具本身的分配量。

| 4 GB 限额，无交换 | 之前峰值（字节） | 之后峰值（字节） | 之后测试时长 |
| --- | ---: | ---: | ---: |
| 常规路径题，3 批 × 50 路 × 17 轮 | 19,705,856 | 16,826,368 | 0.86 秒 |
| 高压路径题，同批数，末轮 1 MiB 响应 | 118,321,152 | 121,004,032 | 2.02 秒 |
| [双工具对账题](../tests/openai/research.rs)，1 批 × 50 路 × 12 轮 | 无此功能 | 14,315,520 | 0.14 秒 |

同题仍只给模型 `read_text`，分页参数和说明让每次 HTTP 请求多 174 字节。共享消除的是进程内重复的参数树，不是发往无状态模型的定义。两种协议都从授权切片直接序列化，不再为每轮创建临时工具数组。[共享测试](../tests/tools.rs)对并存的 50 个注册表逐一核对两份定义的地址。50 个任务是 100 个授权句柄，不是 100 份参数树；工作目录、读取计数和执行权限不共享。

首轮高压峰值上升，另按 256 MiB、零额外交换交替跑三组高压样本，每组每版独立容器连续 3 批。之前峰值依次为 119,570,432 / 119,967,744 / 119,205,888 字节，之后为 119,357,440 / 120,053,760 / 119,242,752 字节；中位数为 114.03 / 113.83 MiB。两组范围重叠，不能由此推断整体峰值稳定下降。新版测试进程退出后容器占用 5,296,128–5,681,152 字节。各组无 OOM 或强杀，所有任务通过独立验算，许可全部归还。

对账题的 50 个工作区使用同名但不同金额的账单。每题 5 份有效文件及 2 份干扰文件，模拟 Responses 服务仅从当前消息取出查找命中、偏移和分页回执，计算计入额减退款；本地用等差数列独立验算。每轮等齐 50 个不同题号，共 600 次请求、50 次检索、500 次读取。不代表真实模型解题率。复现时将下文静态测试的 `--exact` 目标改为 `research::fifty_scoped_ledgers_follow_search_hits_and_page_offsets`，去掉高压和批数变量；256 MiB 对照则将两个内存参数都设为 `256m`，保留原高压路径题。

## 连续会话只在需要时缩短历史

- 任务只借用原目标和获准工具定义。每个 Agent 按需保存已完成的工具批次、公开正文、错误、未通过的候选及其反馈。每个批次的调用与结果按原顺序成对传递。不同题目、父子任务不共享对话。
- 自定义模型读取 `Request.history` 后，再读最近一轮的 `assistant`、`previous` 和 `feedback`；构造请求可用 `..Default::default()`。Rust 构造 `Turn::ToolCalls` 时，无正文用 `text: None`。旧 JSON 夹具可省略该字段。
- [上下文控制](../src/agent/context.rs)按内部 JSON 字节计量，默认 64 KiB，确认目标模型允许的输入余量后可用 `Agent::context_window` 按题设置，最高 256 KiB。它不是预分配大小、HTTP 体积或 Token 数。响应体上限 1 MiB 也不等于可接受的答案长度。
- 超限才用调用方提供的本地摘要函数或带长度标记的预览替换大结果；仍不足时整轮移除，优先保留首轮和纠错。最近批次保留原件判重。摘要不能保证找回所有细节，关键字段需要由工具或摘要函数明确提取。服务端拒绝上下文时，最多再发一次更短的请求，不重做工具。终态释放早期历史，最近结果随 Agent 释放；没有将完整对话写入 SQLite，模拟赛恢复仍按任务检查点执行。

## 50 路会话的峰值与回收

2026-12-22，WSL2 Ubuntu 26.04、Linux 6.18.33.2 x86_64、Rust 1.98.0、cgroup v2。开发机 /proc/meminfo 采样总量 16,017,052 KiB、可用 11,430,360 KiB；df -B1 构建卷可用 476,241,580,032 字节。6 GB 整机预算中按 2 GB 留给系统等开销，容器实际 memory.max 为 3,999,997,952 字节，memory.swap.max 为 0。该限额不等于在 6 GB 实机上运行。

[会话测试](../tests/openai/sessions.rs)使用 `Runtime::new(50, 4, 50, 8)`，分别为存续、执行、模型和工具槽。每个工作区按题号生成不同的 4×4 费用表。每次请求从回送的读文件结果重新计算最低费用，不保留服务端历史；验收器独立枚举路径。每轮等齐 50 个不同题号后再等待 5 ms。每批共 850 次模型请求、800 次原生读取。固定公式，无随机采样。

下表来自各自独立容器的 memory.peak。每格同进程连续 3 批，包含测试进程、模拟服务、套接字、缓存和临时盘。优化前为 `242722f`，优化后为 `e7681c9`；运行时只有所测增量与相应测试差异，没有新增依赖。每批释放后额度均回到 50/4/50/8，无 OOM。

| 同一输入 | 优化前峰值（字节） | 优化后峰值（字节） | 优化后 3 批墙钟时间 |
| --- | ---: | ---: | ---: |
| 常规，末轮最大请求体 4,007 字节 | 21,155,840 | 15,212,544 | 0.95 秒 |
| 高压，末轮最大请求体 180,343 字节 | 149,491,712 | 118,824,960 | 1.83 秒 |

高压组在短题面上追加 60 KiB，每个工具轮追加 7 KiB 公开文字，窗口设为 256 KiB。末轮用空白将每份有效 JSON 响应补至 1 MiB，保留最后一个字节 100 ms 后统一放行。该负载测试传输和缓冲，不是 1 MiB 有效推理文本。优化后第一批第 1、9、17 次请求到齐时的 memory.current 分别为 15,192,064、25,452,544、34,717,696 字节，末轮等待最后一字节时为 105,463,808 字节。

另测两组高压输入，均用 `e7681c9`，全部验收通过，oom 和 oom_kill 均为 0：

- 4 GB 限额连续 100 批：57.93 秒，完成 5,000 个会话、85,000 次 HTTP 请求和 80,000 次读取。memory.peak 为 136,335,360 字节，pids.peak 为 44。每批工作区销毁后立即采样，memory.current 范围 22,720,512–76,029,952 字节，首末各 10 批均值 31,320,064 / 34,363,392 字节；末批为 34,508,800 字节，进程退出后为 6,172,672 字节。许可归还不等于系统立即回收全部缓存。
- 默认 Compose 256 MiB、零额外交换，静态测试程序只读挂载，3 批共 1.83 秒，memory.peak 为 120,221,696 字节，pids.peak 为 41，测试后 /tmp 占用 0 KiB。

## 复现连续会话与离线交付

在仓库根目录执行。常规回归不需要 Docker；限额复测使用本地镜像和独立测试程序，禁用外网。去掉 `-e SPORE_LONG_CONTEXT=1` 测常规输入，批数改为 100 可复测持续回收。

```sh
set -eu
cargo test --locked --test openai fifty_live_sessions -- --nocapture
RUSTFLAGS=-Ctarget-feature=+crt-static cargo test --locked --release --target x86_64-unknown-linux-gnu --test openai --no-run
# 若有多版产物，改用上一步 Cargo 输出的 Executable 路径。
bin=$(find target/x86_64-unknown-linux-gnu/release/deps -name 'openai-*' -type f -executable)
test -x "$bin"
docker run --rm --network none --read-only --memory=4000000000 --memory-swap=4000000000 --pids-limit=64 --cap-drop=ALL --security-opt no-new-privileges --tmpfs /tmp:rw,size=16m,mode=1777 -e TMPDIR=/tmp -e SPORE_SESSION_BATCHES=3 -e SPORE_LONG_CONTEXT=1 -v "$PWD/$bin:/sessions:ro" --entrypoint /bin/sh spore:local -ec '
  cd /sys/fs/cgroup; cat memory.max memory.swap.max memory.current
  /sessions --exact sessions::fifty_live_sessions_solve_separate_grids --nocapture
  cat memory.current memory.peak memory.events pids.peak; du -sk /tmp'
```

按 [README](../README.md) 在静态测试后重新构建发布版。版本 `e7681c9` 的静态程序为 4,530,000 字节（stat），镜像为 12,953,270 字节（docker image inspect），归档 `target/spore-linux-amd64-e7681c9.tar.gz` 为 5,898,027 字节（stat）。gzip 校验、docker load、单题与跨容器恢复均通过。镜像仍为离线 CLI，不含压测程序；50 路实测走库接口，并未把单题命令或按序模拟赛改成真实平台并发入口。真实模型的 Token 额度、HTTPS、外部工具进程、同机题目环境及完整赛程仍需另测。

## 原 P7 基线的测试范围

以下为原 P7 版本的独立样本。D01 通过。D02、D03 只完成开发环境验证，不能据此承诺 6 GB 宿主、10 GB 持久卷或整场比赛的容量。

- 2026-12-22，分支 `main`。发布程序 `e6dbb51`，镜像 `9c0933f`，Compose `d289975`，压力测试 `3b2e3a0`，恢复测试 `d8e35d1`。实测时各测试文件尚未提交，列出的版本为随后提交的同一内容。既有 README 设计正文、手册与 ADR 保留在工作树，不进镜像。
- WSL2 Ubuntu 26.04，Linux 6.18.33.2 x86_64，Ryzen 7 8845HS，16 个逻辑 CPU（uname、lscpu）。/proc/meminfo：总量 16,017,052 KiB，采样时可用 11,247,096 KiB。df -B1：构建目录所在卷可用 476,478,291,968 字节；不是专用比赛卷。
- Rust 1.98.0、Docker Engine 20.10.20、Compose v2.40.3、cgroup v2。Compose 设置 256 MiB 内存、零额外交换、64 个进程、16 MiB 临时盘；实测限制与配置一致。运行时只用固定脚本和本地文件，不接真实平台或付费模型，不采样随机题目。

## D01 同一静态文件在宿主和 Alpine 输出一致

| 采集方式 | 单个发布物的字节数 |
| --- | ---: |
| stat，普通 Linux GNU release，裁剪符号前 / 后 | 4,187,112 / 3,461,648 |
| stat，静态 PIE，file 和 ldd 确认无动态库依赖 | 4,506,992 |
| docker image inspect 的 .Size，含 Alpine 3.23.7 基础层 | 12,930,262 |
| docker save 经 gzip -n，已校验并重新载入本机 | 5,889,922 |

宿主空目录清空环境变量，容器 UID 10001、只读根目录、禁网。各执行一次 [README](../README.md) 的内置算术赛。两份完整报告一致：动态策略 300 分、最后正确提交 28 ms（假时钟）、4 次假模型、1 次工具、1 题未交。首题暂停后换容器恢复，重复恢复报告不变。SQLite 随程序编译。未测 HTTPS、其他架构或升级时多版本共存峰值。构建缓存不随镜像交付。

## D02 一分钟混合负载完成 18,496 个任务

数据来自 [pressure.rs](../tests/pressure.rs) 的一次静态 release 测试。只读挂载测试程序，不改运行镜像。当前线程 Tokio 运行时每批 32 个根 Agent，4 个执行槽、4 个模型许可、2 个工具许可。3 个模拟环境保持占用，每批拒绝第 4 个开启申请。模型实际等待 2 或 12 ms；每批半数直接回答，另半数调用原生工具读取同一份 1 MiB 文件，核验 1,024 字节预览及截断标记。

- 先跑一批冒烟。计时样本为自定 60 秒开发压测，达到时长后完成当批即停。共 60,022 ms、578 批、27,744 次模型、9,248 次读取，任务失败 0。准入前到首次进入模型的最长耗时为 64,746 µs，含调度和排队，不是纯网络延迟。
- 许可观测峰值：存续 32、模型 4、工具 2。每批结束后可用数均回到 32/4/4/2，关闭环境后占位为 0。执行槽只验证余额，不推断实际 CPU 并行度。父子等待由独立的 delegation 测试覆盖，未计入上述吞吐量。
- 容器 memory.current 前后为 1,929,216 / 2,551,808 字节，memory.peak 为 5,480,448 字节，pids.peak 为 6，oom 和 oom_kill 均为 0。含观测 shell、测试程序和缓存，不是宿主峰值或正式 CLI 多题性能。du -sk /data 前后均为 4 KiB。
- 另一个容器连续跑 5 轮 CLI 建场、暂停、跨进程恢复和删除本轮临时数据。每轮关库时目录 52 KiB，删除后均为 4 KiB。逐轮回收后 memory.current 为 3,092,480、3,403,776、3,510,272、3,928,064、3,674,112 字节；峰值 4,923,392 字节。短样本不能排除长期增长。

## D03 写压中断后，进度和预算与连续运行一致

单独挂载临时盘，stat -f 初始可用 2,005,000,192 字节，仅在 2 GB 安全预留附近写少量测试数据。该盘占用容器内存，不模拟持久介质的性能或掉电行为。

- [recovery.rs](../tests/recovery.rs)：两组各 128 笔，每笔更新 32 KiB，主库上限 2 MiB，WAL 写前检查阈值 1 MiB。按笔采样 WAL 最大 1,067,112 字节，超过阈值 18,536 字节；该阈值不是硬上限。连续组和杀停组最小可用空间分别为 2,003,783,680 和 2,003,668,992 字节。
- 最后一笔派发后对子进程发 SIGKILL。重开后只有 1 笔待核对，拒绝再派发；补记回执后两组进度一致，预算均为总额 640、预留 0、已用 384。检查点将 WAL 截为 0，随后可继续写入。
- 同一容器串行通过恢复 4 项、存储 4 项、工作区 2 项、环境 2 项、委派 7 项。包括 SQLITE_FULL 回滚、阻塞检查点、缓存回收、迁移失败和租约重启。结束后临时盘可用空间回到初始值。容器 memory.peak 为 5,177,344 字节，oom_kill 为 0。
- 另一空盘中首题暂停后写入 4,751,360 字节占位。剩余 2,000,195,584 字节，低于 Store 所需的 2 GB 加 256 KiB，恢复命令非零退出，主库 SHA-256 不变。删除占位后可用 2,004,951,040 字节，恢复至 300 分；容器 memory.peak 为 8,146,944 字节，oom_kill 为 0。

## 复现步骤与未验收项

只运行样例时，可在 Linux x86_64 上将镜像归档和 `compose.yaml` 放到同一目录，执行 `docker load -i spore-linux-amd64.tar.gz`，再按 README 启动 Compose。归档中的镜像标签为 `spore:local`，不含测试程序。

复现压力测试时，从仓库根目录按 README 构建镜像。以下命令使用独立 Compose 项目，仅清理该次测试卷。Cargo 依赖已缓存时可加 `--offline`。

```sh
set -eu
export RUSTFLAGS=-Ctarget-feature=+crt-static
cargo test --locked --release --target x86_64-unknown-linux-gnu --no-run --test pressure --test recovery
deps=target/x86_64-unknown-linux-gnu/release/deps
pressure=$(find "$deps" -type f -name 'pressure-*' -executable)
recovery=$(find "$deps" -type f -name 'recovery-*' -executable)
# 若有多版产物，改用上面 Cargo 输出的两个 Executable 路径。
test -x "$pressure"
test -x "$recovery"
export COMPOSE_PROJECT_NAME=spored02$$
docker compose run --rm -T -v "$PWD/$pressure:/pressure:ro" -e TMPDIR=/data -e SPORE_STRESS_SECONDS=60 --entrypoint /bin/sh spore -ec '
  cd /sys/fs/cgroup; cat memory.current memory.max memory.swap.max; du -sk /data
  /pressure --nocapture
  cat memory.current memory.peak memory.events pids.peak; du -sk /data'
docker compose down -v
```

仅在下面自动销毁的 Docker 临时盘中注入空间不足，不在宿主机上生成占位文件。

```sh
scratch() {
  docker run --rm --network none --read-only --memory=256m --memory-swap=256m --pids-limit=64 --cap-drop=ALL --security-opt no-new-privileges --tmpfs /data:rw,size=2005000000,uid=10001,gid=10001,mode=0700 -e TMPDIR=/data --entrypoint /bin/sh "$@"
}
scratch -v "$PWD/$recovery:/recovery:ro" spore:local -ec '/recovery --test-threads=1 --nocapture'
scratch spore:local -ec '
  spore simulate --config /etc/spore.toml --pause-after 1
  sha256sum spore.db > before
  dd if=/dev/zero of=pad bs=4096 count=1160
  stat -f -c %a:%S .
  if spore resume --config /etc/spore.toml; then exit 1; fi
  sha256sum -c before; rm pad before; stat -f -c %a:%S .
  spore resume --config /etc/spore.toml
  cat /sys/fs/cgroup/memory.peak /sys/fs/cgroup/memory.events'
```

正式验收还缺目标宿主、独立 10 GB 持久卷和官方赛程长度。复测时同时记录系统余量、容器峰值、镜像升级重叠、日志与工作区累计占用，核对中断恢复结果和安全预留。若题目容器共机，还要计入它们的资源。
