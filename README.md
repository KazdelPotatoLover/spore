# spore

**接手开发**：先读[50 路连续会话计划与验收标准](docs/decisions/0009-session-baseline.md)，再看[当前断点](docs/PROGRESS.md)。50 路指模型请求同时在途，已用[本地 HTTP 夹具验证](docs/RESOURCES.md)；以下命令只演示离线运行。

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
