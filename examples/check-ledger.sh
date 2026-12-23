#!/usr/bin/env bash
# 默认离线。先构建，再将认证信息只交给显式选择的在线测试进程。
set +x
set -euo pipefail
cd -- "$(dirname -- "$0")/.."
env -u SPORE_API_KEY cargo build --quiet --locked --offline --release --example ledger
bin=${CARGO_TARGET_DIR:-target}/release/examples/ledger
if [[ ${1:-} != --live ]]; then
    unset SPORE_API_KEY
    exec "$bin" "$@"
fi
if (( $# != 1 )) && [[ $# != 3 || $2 != --max-output-tokens || ! ${3:-} =~ ^[1-9][0-9]{0,3}$ || ${3:-} -gt 2048 ]]; then
    printf '用法：bash examples/check-ledger.sh --live [--max-output-tokens 1–2048]\n' >&2
    exit 2
fi
printf '在线对账：使用 examples/live.toml 的端点及模型，最多 12 次请求，每次输出上限 %s Token，可能计费。\n' "${3:-512}" >&2
if [[ -t 0 && -z ${SPORE_API_KEY:-} ]]; then
    IFS= read -rs -p '单次测试密钥（不含 Bearer，不回显）：' SPORE_API_KEY
    printf '\n' >&2
    export SPORE_API_KEY
fi
exec "$bin" "$@"
