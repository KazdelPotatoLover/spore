# Spore Console · 执行清单

[方案与指标口径](plan.md) · 第一阶段和日常单题工作台已完成，见[验收记录](../docs/PROGRESS.md)。多题计划 T4 与资源对照仍是后续任务。

每项完成后做定向验证和对应构建，代码改变后按仓库约定回归，记录实测及未验证项。下列命令在仓库根目录运行，默认已缓存依赖。拟新增测试目标随对应任务建立。

## 阶段一：无需平台就能看见真实 Agent 状态

### T1 · 统一单题执行与主 Agent 计数

依赖：无。规模：中。主要范围：src/live.rs、src/kernel/runtime.rs、src/kernel/monitor.rs、src/agent/executor.rs、src/llm/gateway.rs。

- [x] 在线单题与模拟赛沿用各自的模型、工具和验收器，复用运行时解题入口。原有答案、读取证据、预算断言通过。
- [x] 每次实例创建与退出仅登记一次；重试、超时、取消后人数与剩余许可正确。
- [x] 验证：cargo test --locked --offline --all-targets 覆盖单题诊断、模拟赛、恢复和运行时上限。

### T2 · 并发演练里看见主、子 Agent

依赖：T1。规模：中。主要范围：src/agent/delegation/family.rs、src/kernel/scheduler.rs、console/drill.rs、tests/console.rs。

- [x] 用可控的本地模型和工具等待点跑 10 题，限制存活 4，能重现 3 主 1 子；总数、状态分组、当前模型在途和峰值有独立断言。
- [x] 预留子任务名额防止死锁，排队题目不计入，正常结束、父任务取消和异常路径均归还许可。
- [x] 验证：cargo test --locked --offline --features console --test console 核对阻塞点与结束后快照。

### T3 · 本地只读监控页

依赖：T2。规模：中。主要范围：Cargo.toml、console/main.rs、console/web.rs、console/index.html、console/app.js；样式与静态资源仅供本地示例使用。

- [x] 可选本地入口运行演练，浏览器展示人数、列表、父子关系和最近动作。页面从快照启动，丢失更新后恢复，慢连接不拖住任务。
- [x] 非本机来源和无效会话被拒绝。浏览器连接与演练生命周期分离，刷新不重跑；事件无敏感正文。
- [x] 验证：cargo test --locked --offline --features console --example console；浏览器在运行和结束后分别刷新，核对 T2 的快照与回看筛选。

**检查点 A**

- [x] 原有 CLI 与恢复回归通过；默认和启用控制台的 release 构建成功。实测 4 个存活、2 个在途请求，结束后存活为 0。无界面镜像禁网模拟通过，未打包网页与服务。

## 阶段二：提示词启动与内存验收

### 日常对话 · 与比赛计划独立

- [x] 新建、搜索、切换、删除会话；跟进上次回答，停止指定轮次。重启不保留内容。
- [x] 支持纯文本附件、Markdown 子集、代码复制控件、可折叠工具记录、按需复核及运行详情。模型和资料目录按会话隔离。

- [x] 共用命令行单题装配，以启动配置授权模型、工作目录和工具；页面可选择不读取资料。
- [x] 输入提示词，预览后确认，重复确认不重跑。关闭或刷新不会重新下发任务。无需密钥可试算两个整数之和。
- [x] 同页展示最终回答、真实工具活动、已确认 Token、缺失回执、进程 RSS、所在组和系统内存。浏览器回环、离线回归、镜像隔离已验证；非真实模型验收。

### T4 · 从提示词生成可编辑的运行计划

依赖：T3。规模：中。范围：console/plan.rs、console/main.rs、console/index.html、tests/console.rs。

- [ ] 方案中的中文示例生成 10 题、4 个总名额、每题 8 次上限的离线计划；来源、默认值、授权与硬限制可见，无法识别的约束要求补充。
- [ ] 未确认时无执行副作用；确认后只启动一次。超限、未知赛事、擅自提交、修改旧计划后重放均拒绝。
- [ ] 验证：运行 cargo test --locked --offline --features console --test console；在浏览器修改上限、重复点击、输入冲突指令，核对实际启动数与网络请求。

### T5 · 暂停、继续和停止本场

依赖：T4。规模：中。范围：console/main.rs、src/kernel/scheduler.rs、console/index.html、tests/console.rs。

- [ ] 暂停仅阻止新派发；继续不重做已完成题；停止后不再派发，并等待主、子任务退出才显示终态。
- [ ] 使用旧场次页面不能控制新场次。重复停止不产生第二次外部动作。
- [ ] 验证：运行 cargo test --locked --offline --features console --test console --test scheduler；在模型等待和工具等待时分别操作，并验证所有许可归还。

### T6 · 展示内存与测量控制台开销

依赖：T3；最终对照在 T5 后执行。规模：中。范围：console/metrics.rs、console/main.rs、console/index.html、tests/resources.rs、docs/RESOURCES.md。

- [x] 显示进程 RSS 和所在 cgroup 的当前、峰值、限制及 OOM 事件，标注来源。权限缺失、无限制、断线状态不伪装成 0。
- [ ] 相同负载复测无控制台、启用未连接和页面在线三组，记录峰值差、批后占用、耗时及 OOM；不把浏览器开销计入 Agent 进程。
- [ ] 验证：运行 cargo test --locked --offline --features console --test resources；对照 /proc 与 cgroup 原始读数，按资源报告复测本地 50 路多轮负载。

**检查点 B · 首版评审**

- [ ] 格式、Clippy、默认及 console 两种构建和全目标离线测试通过。运行示例无需密钥，能从提示词走到结果，取消和重连可复现；无 OOM、无许可泄漏，提交资源对照供评审。

## 阶段三：按真实赛事逐项解锁

### T7 · 只读对接第一场比赛

依赖：检查点 B、官方规则、协议、脱敏样例、测试地址与只读授权。规模：中。范围：src/competition/adapter.rs、赛事适配模块、console/plan.rs、tests/competition.rs。

- [ ] 根据实际协议实现一个只读来源；若提供 MCP，仅在获准的本地联调中使用。展示可读题目、规则、截止时间、环境状态和缺失能力。
- [ ] 验证：运行 cargo test --locked --offline --test competition 回放脱敏样例；在获准环境核对字段与调用清单，确认没有开题、提交或付费调用。

### T8 · 在授权范围内试跑一题

依赖：T7、执行与模型预算授权。规模：中。范围：赛事适配模块、src/competition/submission.rs、console/main.rs、tests/competition.rs、tests/recovery.rs。

- [ ] 经确认只运行一题，区分本地候选、平台未提交和真实回执。开题、提交只在另获许可时启用；回执未知不得自动重发。
- [ ] 验证：运行 cargo test --locked --offline --test competition --test recovery；先回放重复请求和断线，获准后再比对一题的调度、资源与回执。

### T9 · 无界面镜像复用同一配置

依赖：T8、正式运行与镜像规范。规模：中。范围：src/main.rs、比赛配置模块、Dockerfile、tests/cli.rs、docs/RESOURCES.md。

- [ ] 同一份不含凭证的配置在本地和无界面入口执行相同夹具，任务、权限、预算和结果一致。正式构建不带控制台页面、管理端口或 Node 服务。
- [ ] 验证：运行 cargo test --locked --offline --test cli 及默认 release 构建；按赛方规范核对镜像大小、网络和挂载，并记录资源实测。

**检查点 C · 参赛前评审**

- [ ] 完整回归、离线镜像冒烟和官方允许的联调通过。目标主机内存、磁盘、整场运行和恢复分别列出实测或未验证，不用回环数据代替。
