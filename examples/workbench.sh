#!/usr/bin/env bash
# 构建时移除模型凭证。可在网页填写密钥，也可为启动时授权的地址设置环境变量。
set +x
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
if (( $# == 0 )); then
    set -- --config examples/live.toml
fi
env -u SPORE_API_KEY cargo build --locked --quiet --features console --example console
exec "${CARGO_TARGET_DIR:-target}/debug/examples/console" "$@"
