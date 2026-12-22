# spore

## 离线单题

在仓库根目录执行：

```sh
cargo run --locked --quiet -- run --fixture tests/fixtures/sum_once.json
```

本地假模型请求两次，测试工具执行一次。标准输出为 `42`，状态和次数写入标准错误。运行不需要模型密钥。首次构建需备好 Cargo 依赖；缓存齐全时可在 `--locked` 后加 `--offline`。该夹具验证执行协议，不代表真实比赛表现。
