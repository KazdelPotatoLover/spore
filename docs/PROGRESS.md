# Spore 开发进度

## 2026-12-22 · P1.1 离线单题

基线：`main`，`251deff`。接手时 `README.md` 已修改，`docs/DEVELOPMENT.md` 和 ADR-001 至 ADR-008 尚未跟踪。本次保留这些文件，不纳入实现提交。范围以开发手册 §03、§14、§16.3 为准。

### 受限求和工具已通过单元测试

- ADR-006、A04 的参数与未知工具子场景：在单个 Cargo 库中建立 `tool::Tools` 接口。只有显式使用 `FixtureTools` 才能调用 `fixture_sum`。成功与错误都带原调用 ID。非整数、字段不符和未知名称不执行，整数溢出返回错误。
- 文件：`Cargo.toml`、`Cargo.lock`、`.gitignore`、`src/lib.rs`、`src/tool.rs`。仅引入 serde 和 serde_json 处理夹具协议。每个测试注册表仅保存一份工具定义和执行计数；没有后台任务、子进程或运行数据写入。
- 验证环境：WSL Ubuntu 26.04，Rust/Cargo 1.98.0，`x86_64-unknown-linux-gnu`。离线执行 `cargo test --locked --offline --lib tool::tests`，2 个测试通过。格式、全目标检查、回归和 release 库构建通过。

### 假模型只在收到匹配的结果后返回答案

- ADR-005、ADR-007，A02 的协议部分。`src/llm.rs` 通过 `Model` 接口接收目标、获准工具定义和上一次交互。`FakeModel` 借用固定脚本，仅复制当前响应。每个工具轮只接受一个调用，不截取多调用批次。
- `tests/single_agent.rs` 从 `tests/fixtures/sum_once.json` 编译期载入 §03 夹具。目标或工具定义不符、遗漏回填、替换参数、调用 ID 或值错误都不能取走下一轮响应；脚本耗尽返回明确错误。
- `cargo test --locked --offline --test single_agent fake_requires` 通过，全部 3 个测试通过，格式、检查、Clippy 和 release 构建通过。尚待接通单 Agent 的执行、验收和停止。
