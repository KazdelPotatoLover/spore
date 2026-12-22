# Spore 开发进度

## 2026-12-22 · P6 离线比赛

- P6.3（C01、C04、C05）：题序基线与动态策略共用截止和就绪过滤。优先简单、探索未知、再推进难题；同组比较分值、等待起点和 ID。直接扫描每题一个状态，万次重评不追加队列项。比赛 4 项及 §15.4 共 63 项通过。下一步：复用 Agent 和假工具跑完整算术赛，对照净分和官方时间。

- P6.3（C02、C03）：从假平台已判回执按题取首次正确提交，净分只扣一次已买提示。§09.3 排名测试为丙、甲、乙，重复读回执、再次答对及后续错误均不改首次得分时间。模拟规则不是赛事承诺。比赛 3 项与 §15.4 共 62 项通过。下一步：按就绪情况选题、重评和截止门控。

- **P6.2 通过。** E05 / t5：在假平台已记录开启、尚未回执时杀停测试子进程。重启后，未查询、查询失败、平台多出无法关联的实例均禁止开题。取得包含在途操作最终状态的完整清单后才复用原 epoch 1，无重复预留，外部峰值 3。租约 3 项及 §15.4 共 61 项通过。下一项 P6.3：选题、计分与可重启的策略对照。

- P6.2（E01–E04）单条写入跨场次检查三个名额并登记开启意图。超时不释放，关闭后代次不复用；旧库原地升级。运行 `cargo test --offline --locked --test environment -- --nocapture` 重放 §10.3 t0–t4，独立假平台观测峰值 3，本地占位 3，戊离线返回 42，甲的独立资料保留。§15.4 和 60 项回归通过。下一步 t5：进程被杀后先核对再开题。

- P6.1 基线 f4b58b4，ADR-003。新增三个算术题的固定题集和 FakeCompetition。一次发题、未知难度、不同分值、错误答案、延迟判题、截止前受理截止后得分、按场授权及核对已付提示均可模拟。`cargo test --locked --offline --test competition` 和 §15.4 共 58 项通过。无真实平台调用；下一项 P6.2，先实现三槽租约和代次。

## 2026-12-22 · P5 状态、空间与恢复

**P5.3 通过。** 本地委派用运行时分配的子任务 ID 防重，消费待派发意图和建子任务在同一事务中完成；恢复只列出可继续的子任务。两次重启仍为一个子任务、一份预留，结算后不再就绪。`cargo test --locked --offline --test recovery` 3 项和 §15.4 全部 56 项通过。这里验证的是存储边界，不保存进程内调用栈。下一项 P6.1：离线比赛适配器。

- P5.3 外部操作（R04、R05）。独占重开后只派发未发送操作；在途转待核对，回执与费用一次结算，过期仅退未发预留。`tests/recovery.rs` 在意图前、发送前后、收到回执后分别关闭重开，双启动被拒；结合迁移失败测试共 55 项及 §15.4 通过。这是连接重开测试，不等价于整机掉电。下一步：本地子任务恢复防重。

- P5.2 通过。M05：只在超限时对回填创建精简视图，保留原目标、调用、ID 和原结果。摘要不可用时改用限长预览；HTTP 413 或同类错误至多再试一次更短请求，无可缩短内容则暂停该路径。`tests/limits.rs` 验证本地超限与服务连续拒绝；53 项及 §15.4 通过。下一项 P5.3：派发后中断、重复恢复和过期任务。

- P5.2 R02、R03：`Store` 获取实例独占锁、按主库页数和安全预留准入。WAL 为写前检查阈值（允许最后一笔事务的增量），长读者阻止回收时拒绝新写。`tests/storage.rs` 用独立读事务和 65536 字节主库触发 WAL 背压及真实 SQLITE_FULL，进度和预留不前进，释放读者后检查点归零。52 项及 §15.4 通过。下一步 M05 上下文精简。

- P5.2 工作空间（R01、R03）：独占两级目录，先查逻辑字节和文件系统可用空间，再同目录无覆盖发布，仅回收可丢弃缓存。`tests/resources.rs` 模拟 10/12 字节逻辑配额与实际空间不足，验证原文件、重开记账和跨目录限制。§15.4 和 50 项回归通过。配额不含文件系统元数据，目录须由运行时独占。下一步验证 WAL 与写满。

- P5.1 基线 `b2af0db`，ADR-001。`storage/sqlite.rs` 使用内嵌 SQLite、外键、单连接写入与版本化事务迁移。`prepare` 将进度、业务键、意图及预留同事务提交。`cargo test --locked --offline --test storage` 验证空库、重开防重、预算拒绝回滚及人工冲突迁移不破坏旧表；§15.4 与 48 项回归通过。下一项 P5.2：工作空间配额、WAL、输入压缩与故障注入。

## 2026-12-22 · P4 一层受控委派

**P4 通过。** P4.2：子请求按内部 JSON 字节估算输入，向兼容协议传输出上限；确认用量按回执结算，取消或缺回执保留未决预留。等待超时不取消子任务，父退出禁止新建并通知回收。`cargo test --offline --locked --test delegation` 7 项覆盖 B01–B05，§15.4 和完整 46 项回归通过。仅模拟用量，不代表已核实真实计费。下一项 P5.1：内嵌 SQLite 的迁移、状态与操作账本。

- P4.1 工具接入。`Family` 给父任务添加 spawn/status/wait/cancel，工具入参不含可信身份；子任务独立装配，运行时再按父级批准清单过滤。`tests/delegation.rs` 的单执行槽、单模型、单工具场景中子任务请求嵌套委派被拒绝，父任务仍成功收取结果。账本按 §08.2 验证余额 5800，未知费用继续预留。44 项回归和 §15.4 通过。下一步补齐执行用量、等待超时与父任务取消竞态。

- P4.1 准入，基线 `84ce2d2`。ADR-008：`agent/delegation.rs` 通过父任务账本和全局存续许可分配子目标、输入引用、权限子集、时限和 Token，业务键为父任务内轮次和调用 ID。`cargo test --offline --locked --test delegation` 验证 §08.2 的预留、并发争用、重放、拒绝越权和存续名额不足。42 项回归及 §15.4 检查通过。下一步接入四个内置工具并验证等待和回收。

## 2026-12-22 · P3 能力装配

**P3 通过。** P3.3 M04 基线 `1fd2253`。统一入口每次模型请求含首次最多尝试 3 次，受轮次和任务时限约束。仅对限流、服务暂不可用、传输错误退避，解析秒数形式的 Retry-After，退避不持有许可。鉴权失败不重试，超时不假设未计费。`tests/gateway.rs` 5 项、完整 39 项回归及 §15.4 通过。未对真实服务、费用或外部平台做假设。下一项 P4.1：单层委派、身份与预算预留。

- P3.3 路由，基线 `8502e82`。ADR-005，`config::Models` 和 `llm/gateway.rs` 校验唯一模型、阶段映射、默认模型和额度组。未映射阶段才取默认值。`cargo test --locked --offline --test gateway` 验证同任务切换模型及共享组的有界排队与恢复（M02、M03）；37 项回归与 §15.4 检查通过。下一步 M04：区分限流、暂时失败与永久错误。

- P3.2 通过，基线 `7956696`。`tool/script.rs` 仅在 Unix 启用显式注册的可信脚本，固定解释器、脚本路径、任务目录和单个普通参数，清空继承环境。两路输出分别保留 640 字节，余下排空并标明未保存。超时和取消按进程组回收，无法确认回收时不归还许可。T04–T06：`cargo test --offline --locked --test tools` 5 项通过，包括双流各 160000 字节、缺解释器、超时和中途取消后查验 Linux 进程退出。§15.4 与 34 项回归通过。无不可信代码沙箱，脚本及解释器须由宿主保护。下一项 P3.3：配置路由、共享配额和有限重试。

- P3.2 原生部分，基线 `c5dd0fe`。ADR-006，`tool/registry.rs` 将任务内授权的 `read_text` 暴露给模型，执行前复核权限；只读稳定工作目录内的普通文件，最多返回 1024 字节预览和截断标志。阻塞读持有工具许可到实际结束，关停也等待工具许可。`cargo test --offline --locked --test tools` 与关停测试通过，§15.4 及 30 项回归通过。下一步：可信脚本的解释器、限长排空、超时和回收。

- P3.1 基线 `45e09b5`，ADR-002、004。`src/skill/loader.rs` 从只读受信目录按需发现、激活和读取资源，YAML 头和可选 TOML 各限 16 KiB，正文和单个资源各限 64 KiB。`permissions` 只收窄任务授权，使用时再查当前授权。`cargo test --offline --locked --test skills` 4 项覆盖 T01–T03，含损坏扩展、超限与越界链接；§15.4 与 28 项回归通过。首次联网下载依赖曾超时，按锁文件补齐后验证离线完成。仅适合运行时不可被替换的技能目录，不是执行沙箱。下一项 P3.2：原生工具和已注册的可信脚本。

## 2026-12-22 · P2 事件驱动执行

**P2 通过。** P2.3 基线 `fa4fafa`，ADR-001、007。`Runtime::shutdown` 禁止新准入、取消退避与在途任务、限时等待名额归还；超时返回 false。单个任务异常展开后停止，不重用被中断的执行状态。`cargo test --offline --locked --test scheduler` 5 项覆盖 K01–K04，完整回归 24 项和 §15.4 检查通过。当前只验证进程内任务和异步请求，不把取消信号等同于外部进程回收。下一步 P3.1：标准技能包及按需加载。

- P2.2 通过，基线 `11b5a46`。ADR-001，K03：`kernel/runtime.rs` 对存续名额做非阻塞准入；`scheduler.rs` 通过任务邮箱恢复，等待模型或工具前归还执行许可；`resource/budget.rs` 分开核算四项并发。暂停时钟的两个并发测试在单执行槽下分别验证慢模型和慢工具不阻塞其他题，过载拒绝后可重试。23 项回归及 §15.4 检查通过。下一项 P2.3：异常隔离、可取消退避和限时关停。

- P2.1 通过，基线 `38630b8`。ADR-001，K01、K02：`src/kernel/{event,mailbox}.rs` 只传定长操作标识与信号，普通容量按条数和字节折算取小值，另为完成、取消各保留一个位置。`src/task/manager.rs` 按代次、操作号和等待状态接受一次匹配信号。`cargo test --locked --offline --test scheduler` 验证过载和乱序，不依赖历史事件集合。§15.4 及 21 项回归通过。下一项 P2.2：接入执行和独立服务额度。

## 2026-12-22 · P1.3 单 Agent 执行边界

**P1 通过。** `src/agent/context.rs` 以内部 JSON 字节计输入（64 KiB），候选答案、工具调用批次和单个回填各限 8192 字节。相同参数和结果连续第 2 次提示改变策略，第 4 次停止，不以换 ID 视作进展。以上为本地运行上限，不是赛方额度。A01–A05、M01 由 `limits`、`parallel`、`single_agent`、`openai` 和单元测试覆盖。§15.4 全部通过，19 项测试；release 运行 `run --fixture tests/fixtures/sum_once.json` 得到 `42`，`state=completed model_calls=2 tool_calls=1 reason=accepted`。下一项 P2.1：有界邮箱和单写入者的事件去重。

- `src/agent/executor.rs` 接受取消信号并限制单请求 30 秒，任务截止更早时按任务截止。`cargo test --offline --locked --test limits` 用暂停时钟模拟永不返回的模型，取消和超时均只请求一次，结束后在途为零。§15.4 检查与 15 项回归通过。仅覆盖当前无子进程的执行路径。

- 基线 `9de9a28`。ADR-006、007，A03、A04：`src/tool/executor.rs` 一批最多 8 项，使用已有间接依赖 futures-util 的有序缓冲同时驱动至多 4 项明确独立的调用，其余串行。只有整批 ID 匹配才提交给下一轮。`cargo test --locked --offline --test parallel` 的暂停时钟测试验证失败先返回、原顺序回填与两次写入不重叠。全套 14 项及 §15.4 检查通过。下一步：时限、取消、无进展和输入输出上限。

## 2026-12-22 · P1.2 离线命令和模型协议

基线 `405892f`。先把 `tests/single_agent.rs` 的夹具读取移到 `src/config.rs`，让 `src/main.rs` 和测试共用同一条执行路径。输入最多 64 KiB，离线命令最多执行 24 轮，派发时限 5 秒。没有新增依赖。README 只提交运行示例，原有未提交的设计正文仍留在工作树。

- `cargo test --offline --locked --test cli` 验证正常输出、格式错误及脚本耗尽。WSL stable 已补齐 Clippy；同一 Linux 工具链完成 §15.4 的格式、检查、Clippy、11 项回归和 release 构建。`target/release/spore run --fixture tests/fixtures/sum_once.json` 返回 42，模型 2 次、工具 1 次。该步原生 Linux release 文件用 `stat -c %s` 测得 728200 字节，非镜像大小。
- P1.2 通过。ADR-005、007，M01：`src/llm/openai.rs` 使用 Tokio 和关闭默认特性的 reqwest（JSON、rustls），复用客户端；`src/error.rs` 只返回错误类别。`cargo test --locked --offline --test openai` 在回环端口核对两轮角色、定义、工具参数、ID、可选用量、认证/限流/服务故障、截断和 1 MiB 响应上限。初次生成锁文件时本地索引只有被撤回的间接依赖版本，刷新 Cargo 索引后测试全部离线。§15.4 全部通过，13 个测试；同口径 release 文件 1185528 字节。CLI 仍只用假模型，未测真实服务。
- 下一步 P1.3：按原次序回填有界并行调用，验证轮次、取消、超时和输入输出限制。

## 2026-12-22 · P1.1 离线单题

**P1.1 已通过，下一项是 P1.2。** 在仓库根目录执行 `cargo test --locked --test single_agent -- --nocapture` 可复现求和与失败路径。现有入口是 Rust 库和集成测试，尚无 CLI。

基线：`main`，`251deff`。接手时 `README.md` 已修改，`docs/DEVELOPMENT.md` 和 ADR-001 至 ADR-008 尚未跟踪。本次保留这些文件，不纳入实现提交。范围以开发手册 §03、§14、§16.3 为准。

### 受限求和工具已通过单元测试

- ADR-006、A04 的参数与未知工具子场景：在单个 Cargo 库中建立 `tool::Tools` 接口。只有显式使用 `FixtureTools` 才能调用 `fixture_sum`。成功与错误都带原调用 ID。非整数、字段不符和未知名称不执行，整数溢出返回错误。
- 文件：`Cargo.toml`、`Cargo.lock`、`.gitignore`、`src/lib.rs`、`src/tool.rs`。仅引入 serde 和 serde_json 处理夹具协议。每个测试注册表仅保存一份工具定义和执行计数；没有后台任务、子进程或运行数据写入。
- 验证环境：WSL Ubuntu 26.04，Rust/Cargo 1.98.0，`x86_64-unknown-linux-gnu`。离线执行 `cargo test --locked --offline --lib tool::tests`，2 个测试通过。格式、全目标检查、回归和 release 库构建通过。

### 假模型只在收到匹配的结果后返回答案

- ADR-005、ADR-007，A02 的协议部分。`src/llm.rs` 通过 `Model` 接口接收目标、获准工具定义和上一次交互。`FakeModel` 借用固定脚本，仅复制当前响应。每个工具轮只接受一个调用，不截取多调用批次。
- `tests/single_agent.rs` 从 `tests/fixtures/sum_once.json` 编译期载入 §03 夹具。目标或工具定义不符、遗漏回填、替换参数、调用 ID 或值错误都不能取走下一轮响应；脚本耗尽返回明确错误。
- `cargo test --locked --offline --test single_agent fake_requires` 通过，该步全部 3 个测试通过，格式、检查、Clippy 和 release 构建通过。

### 单 Agent 已能验收答案并拒绝迟到事件

- ADR-001、002、005、006、007；A02 通过，A04、A05 仅验证本项覆盖的子场景。`src/lib.rs` 导出 `src/agent.rs`。`Agent::run` 借用一份根任务，接收模型、工具、时钟和校验函数。工具回填须同时匹配本轮和调用 ID，候选文本通过本地校验才会完成。
- `tests/single_agent.rs` 的 `sum_once` 实测：`q-sum` 经 2 次假模型请求、1 次工具执行返回 `Completed("42")`。重放 `call-1` 后状态、回填和次数不变。另设 4 轮未知工具脚本，限制 3 轮，实测第 3 轮后以 `RoundLimit` 停止，保留 `UnknownTool` 错误，工具执行 0 次。
- 等待状态独占一个在途名额，初始和终止时占用均为 0。仅保留最近一组调用和结果，不积累历史；终态随内存对象释放。假时钟推进至截止点后不再派发工具。未引入异步 I/O、凭证读取、真实服务或脚本执行，没有新增运行配置或数据库迁移。

### 验证与限制

在上述 WSL 环境，使用本地缓存及锁文件执行以下命令，均通过。全目标回归共 3 个单元测试、5 个集成测试。另用 `env -i` 直接运行生成的集成测试二进制，5 个测试均通过。

```sh
cargo test --locked --offline --test single_agent -- --nocapture
cargo fmt --all -- --check
cargo check --locked --offline --all-targets
cargo test --locked --offline --all-targets
cargo build --locked --offline --release
```

WSL 缺少 Clippy，Windows 离线缓存版本不符，且 UNC 路径不支持增量编译锁。使用 WSL 的 `cargo vendor --offline --locked target/clippy-vendor > target/clippy-vendor.toml` 临时准备依赖，再用同版本 Windows 工具链（`x86_64-pc-windows-msvc`）在 PowerShell 执行以下检查，三个小点均通过。未修改全局配置或锁定版本。

```powershell
$env:CARGO_INCREMENTAL='0'
cargo clippy --offline --locked --config target/clippy-vendor.toml --target-dir target/windows --all-targets -- -D warnings
```

当前只验证固定本地脚本、单轮单工具和派发前的时限检查，不支持中断阻塞调用、崩溃恢复或并行执行。未进行网络系统调用跟踪、真实 API、镜像及资源压测。宿主 6 GB 内存、10 GB 可用磁盘和镜像不超过 100 MB 是 ADR-001 的目标，不能从本次测试推断已达标。

### 下一项 P1.2 以离线命令和本地 HTTP 夹具验收

保留现有回归，按手册 §14 增加 `src/main.rs`、`src/config.rs`、`src/error.rs` 和 `src/llm/openai.rs`。输入为同一份 `tests/fixtures/sum_once.json` 和本地 HTTP 夹具。验收条件：离线单题命令输出匹配的答案和调用次数；本地协议测试验证请求、原生工具调用及错误映射，无需真实端点或密钥。
