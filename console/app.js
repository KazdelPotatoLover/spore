'use strict';

const byId = id => document.getElementById(id);
const set = (id, value) => { byId(id).textContent = value; };
const pad = n => String(n).padStart(2, '0');
const clock = ms => pad(Math.floor(ms / 60000)) + ':' + pad(Math.floor(ms / 1000) % 60);
const phases = {
  ready: '就绪', running: '执行中', queued: '等模型名额', model: '请求在途',
  tool: '等待工具', child: '等子任务', backoff: '重试等待', closing: '清理中',
  cancelled: '已取消', done: '已完成', failed: '失败',
};

function append(parent, tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  parent.append(node);
  return node;
}

const memorySize = value => value == null ? '不可用' : value >= 2 ** 30 ?
  (value / 2 ** 30).toFixed(2) + ' GiB' : (value / 2 ** 20).toFixed(1) + ' MiB';
function showMemory(memory) {
  const cg = memory?.group;
  set('rss', memorySize(memory?.rss));
  set('rssPeak', '进程峰值 ' + memorySize(memory?.peak));
  set('cgCurrent', memorySize(cg?.current));
  set('cgLimit', '组峰值 ' + memorySize(cg?.peak) + ' · 上限 ' + (cg?.unlimited ? '无限制' : memorySize(cg?.limit)));
  set('oom', 'OOM ' + (cg?.oom ?? '不可用') + ' · OOM 终止 ' + (cg?.kills ?? '不可用'));
  set('available', memorySize(memory?.available));
  set('total', '系统总量 ' + memorySize(memory?.total));
  set('sampleTime', '当前读数，非单题占用 · ' + new Date().toLocaleTimeString('zh-CN'));
}
