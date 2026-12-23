#!/usr/bin/env bash
# 构建时移除模型凭证。密钥只交给本机工作台，不放进参数、配置或页面。
set +x
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
if (( $# == 0 )); then
    set -- --config examples/live.toml
fi
env -u SPORE_API_KEY cargo build --locked --quiet --features console --example console
if [[ -t 0 && -z ${SPORE_API_KEY:-} ]]; then
    IFS= read -rs -p '模型密钥（不回显，不含 Bearer；直接回车跳过，仍可管理项目与模型）：' SPORE_API_KEY
    printf '\n' >&2
    export SPORE_API_KEY
fi
exec "${CARGO_TARGET_DIR:-target}/debug/examples/console" "$@"
