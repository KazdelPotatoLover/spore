#!/usr/bin/env bash
# 仅在本地终端提示输入；不要把凭证放在命令参数里。
set +x
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -t 0 && -z ${SPORE_API_KEY:-} ]]; then
    IFS= read -rs -p '单次测试密钥（不含 Bearer，不回显）：' SPORE_API_KEY
    printf '\n' >&2
    export SPORE_API_KEY
fi

# 标准输出仍交给调用方；只检查 CLI 写到标准错误的诊断。
exec 3>&1
if ! summary=$(target/release/spore run --config examples/live.toml \
    --goal '请调用 read_text 读取 entry.txt，再按其中给出的文件名读取第二份资料，计算两笔费用之和，只输出整数。' \
    --expect 113 2>&1 >&3); then
    printf '%s\n' "$summary" >&2
    exit 1
fi
printf '%s\n' "$summary" >&2
accepted='^state=completed model_calls=[34] reads=2 .* reason=accepted$'
if [[ ! $summary =~ $accepted ]]; then
    printf '样例未通过：需要本地答案验收通过、成功读取两次且有至少三次模型请求。\n' >&2
    exit 1
fi
