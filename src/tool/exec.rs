//! Unix 受控命令执行器：显式策略授权、白名单环境变量、进程组回收与大输出自动落盘。
//! 仅适合在已有操作系统/容器隔离边界内由宿主显式启用，默认不随 `Registry::new` 开放。
use super::{ToolDefinition, ToolError, ToolSpec};
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use tokio::time::{sleep, timeout};

const MAX_COMMAND_BYTES: usize = 16 * 1024;
const OUTPUT_DIR: &str = ".spore_outputs";

pub(crate) static SPEC: LazyLock<ToolSpec> = LazyLock::new(|| {
    ToolSpec::new(ToolDefinition {
        name: "exec",
        description: "在任务工作目录内执行受控命令（非交互）。返回退出码与输出预览；输出过长时自动落盘到 .spore_outputs/ 并返回相对路径，可用 read_text 或 find 进一步查看。",
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "minLength": 1, "maxLength": 16384},
                "timeout_sec": {"type": "integer", "minimum": 1, "maximum": 300},
                "workdir": {"type": "string", "minLength": 1, "maxLength": 256}
            },
            "required": ["command"],
            "additionalProperties": false
        }),
    })
});

#[derive(Debug, Clone)]
pub struct ExecPolicy {
    /// 用于执行命令的 Shell 可执行文件绝对路径（如 `/bin/sh` 或 `/bin/bash`）。
    pub shell: PathBuf,
    /// 未指定 timeout_sec 时的默认超时。
    pub default_timeout: Duration,
    /// 允许模型申请的单次最大超时。
    pub max_timeout: Duration,
    /// 返回给模型的 stdout 最大预览字节（stderr 为其一半）。
    pub preview_bytes: usize,
    /// 落盘保存的单流最大捕获字节，超出部分排空不缓存。
    pub max_capture_bytes: usize,
    /// 显式注入子进程的环境变量白名单，绝不继承宿主密钥。
    pub env_allowlist: Vec<(String, String)>,
    /// 超时终止进程组后，是否返回已捕获的部分 stdout/stderr 预览（默认 false 保持 `Err(Timeout)`）。
    pub return_partial_on_timeout: bool,
}

impl Default for ExecPolicy {
    fn default() -> Self {
        Self {
            shell: PathBuf::from("/bin/sh"),
            default_timeout: Duration::from_secs(30),
            max_timeout: Duration::from_secs(120),
            preview_bytes: 2048,
            max_capture_bytes: 1024 * 1024,
            env_allowlist: vec![
                (
                    "PATH".into(),
                    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(),
                ),
                ("LANG".into(), "C.UTF-8".into()),
                ("TERM".into(), "dumb".into()),
            ],
            return_partial_on_timeout: false,
        }
    }
}

impl ExecPolicy {
    pub(crate) fn valid(&self) -> bool {
        self.shell.is_absolute()
            && !self.default_timeout.is_zero()
            && self.default_timeout <= self.max_timeout
            && (256..=8192).contains(&self.preview_bytes)
            && self.max_capture_bytes >= self.preview_bytes
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecArgs {
    command: String,
    #[serde(default)]
    timeout_sec: Option<u64>,
    #[serde(default)]
    workdir: Option<PathBuf>,
}

pub(crate) struct ExecRunner {
    policy: ExecPolicy,
    seq: AtomicU64,
}

impl ExecRunner {
    pub(crate) fn new(policy: ExecPolicy) -> Result<Self, ToolError> {
        if !policy.valid() {
            return Err(ToolError::InvalidArguments);
        }
        Ok(Self {
            policy,
            seq: AtomicU64::new(0),
        })
    }

    pub(crate) async fn run(
        &self,
        root: &Path,
        args: ExecArgs,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<Value, ToolError> {
        if args.command.trim().is_empty() || args.command.len() > MAX_COMMAND_BYTES {
            return Err(ToolError::InvalidArguments);
        }
        let limit = match args.timeout_sec {
            None => self.policy.default_timeout,
            Some(0) => return Err(ToolError::InvalidArguments),
            Some(sec) => Duration::from_secs(sec).min(self.policy.max_timeout),
        };
        let workdir = resolve_workdir(root, args.workdir.as_deref())?;
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let max_capture = self.policy.max_capture_bytes;
        let preview_out = self.policy.preview_bytes;
        let preview_err = (self.policy.preview_bytes / 2).max(256);

        let mut cmd = Command::new(&self.policy.shell);
        cmd.arg("-c")
            .arg(&args.command)
            .current_dir(&workdir)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true);
        for (k, v) in &self.policy.env_allowlist {
            cmd.env(k, v);
        }
        // 给子进程提供受限于任务工作区的 HOME，避免写入宿主目录。
        if !self.policy.env_allowlist.iter().any(|(k, _)| k == "HOME") {
            cmd.env("HOME", root);
        }

        let started = Instant::now();
        let mut child = cmd.spawn().map_err(|_| ToolError::Dependency)?;
        let group = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .ok_or(ToolError::Io)?;
        let stdout = child.stdout.take().expect("已配置 stdout 管道");
        let stderr = child.stderr.take().expect("已配置 stderr 管道");
        let root_owned = root.to_path_buf();
        let partial_on_timeout = self.policy.return_partial_on_timeout;

        let (_guard, cancel) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let out_task = tokio::spawn(capture(stdout, max_capture));
            let err_task = tokio::spawn(capture(stderr, max_capture));
            let wait_outcome = tokio::select! {
                _ = cancel => Err(ToolError::ProcessFailed),
                _ = sleep(limit) => Err(ToolError::Timeout),
                status = child.wait() => status
                    .map(|s| s.code().unwrap_or(-1))
                    .map_err(|_| ToolError::ProcessFailed),
            };
            if test_kill_process_group(group).is_ok() {
                let _ = kill_process_group(group, Signal::TERM);
                sleep(Duration::from_millis(50)).await;
                let _ = kill_process_group(group, Signal::KILL);
            }
            let reaped = if wait_outcome.is_ok() {
                true
            } else {
                matches!(
                    timeout(Duration::from_secs(1), child.wait()).await,
                    Ok(Ok(_))
                )
            };
            // 等待内核完成对进程组内活跃后代进程的终止；容器无 reaper 时仅剩僵尸态不算活跃泄漏。
            let mut alive = process_group_alive(group);
            if reaped && alive {
                for _ in 0..50 {
                    sleep(Duration::from_millis(10)).await;
                    if !process_group_alive(group) {
                        alive = false;
                        break;
                    }
                }
            }
            if !reaped || alive {
                out_task.abort();
                err_task.abort();
                if let Some(slot) = permit {
                    slot.forget();
                }
                return Err(ToolError::CleanupPending);
            }
            let out = timeout(Duration::from_secs(1), out_task)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(Result::ok)
                .unwrap_or_default();
            let err = timeout(Duration::from_secs(1), err_task)
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(Result::ok)
                .unwrap_or_default();
            let (exit_code, timed_out) = match wait_outcome {
                Ok(code) => (Some(code), false),
                Err(ToolError::Timeout) if partial_on_timeout => (None, true),
                Err(e) => return Err(e),
            };
            let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            let (out_preview, out_trunc, out_path) =
                materialize(&root_owned, seq, "out", &out, preview_out);
            let (err_preview, err_trunc, err_path) =
                materialize(&root_owned, seq, "err", &err, preview_err);
            let saved = out_path.is_some() || err_path.is_some();
            let mut body = json!({
                "exit_code": exit_code,
                "timed_out": timed_out,
                "stdout": out_preview,
                "stderr": err_preview,
                "truncated": out_trunc || err_trunc || out.overflowed || err.overflowed,
                "saved": saved,
                "elapsed_ms": elapsed_ms,
            });
            if let Some(path) = out_path {
                body["stdout_path"] = Value::String(path);
                body["stdout_bytes"] = Value::from(out.total);
            }
            if let Some(path) = err_path {
                body["stderr_path"] = Value::String(path);
                body["stderr_bytes"] = Value::from(err.total);
            }
            Ok(body)
        })
        .await
        .map_err(|_| ToolError::ProcessFailed)?
    }
}

#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    total: u64,
    overflowed: bool,
}

async fn capture(mut pipe: impl AsyncRead + Unpin, limit: usize) -> std::io::Result<Captured> {
    let mut bytes = Vec::with_capacity(limit.min(4096));
    let mut total = 0u64;
    let mut overflowed = false;
    let mut buf = [0u8; 4096];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        let remain = limit.saturating_sub(bytes.len());
        let keep = n.min(remain);
        bytes.extend_from_slice(&buf[..keep]);
        overflowed |= keep < n;
    }
    Ok(Captured {
        bytes,
        total,
        overflowed,
    })
}

fn utf8_head(bytes: &[u8], limit: usize) -> String {
    let slice = &bytes[..limit.min(bytes.len())];
    match std::str::from_utf8(slice) {
        Ok(s) => s.to_owned(),
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&slice[..e.valid_up_to()]).into_owned()
        }
        Err(_) => String::from_utf8_lossy(slice).into_owned(),
    }
}

fn utf8_tail(bytes: &[u8], limit: usize) -> String {
    let start = bytes.len().saturating_sub(limit);
    let mut slice = &bytes[start..];
    // 跳过段首可能残留的 UTF-8 续字节（10xxxxxx），保证末尾片段边界干净。
    while let Some(&first) = slice.first() {
        if (first & 0b1100_0000) == 0b1000_0000 {
            slice = &slice[1..];
        } else {
            break;
        }
    }
    String::from_utf8_lossy(slice).into_owned()
}

fn utf8_preview(bytes: &[u8], limit: usize) -> (String, bool) {
    if bytes.len() <= limit {
        return (String::from_utf8_lossy(bytes).into_owned(), false);
    }
    let marker = "\n...[omitted]...\n";
    if limit <= marker.len() + 32 {
        return (utf8_head(bytes, limit), true);
    }
    let budget = limit - marker.len();
    let head_len = budget / 3;
    let tail_len = budget - head_len;
    let head = utf8_head(bytes, head_len);
    let tail = utf8_tail(bytes, tail_len);
    (format!("{head}{marker}{tail}"), true)
}

fn materialize(
    root: &Path,
    seq: u64,
    ext: &str,
    captured: &Captured,
    preview_limit: usize,
) -> (String, bool, Option<String>) {
    let (preview, truncated) = utf8_preview(&captured.bytes, preview_limit);
    if !truncated && !captured.overflowed {
        return (preview, false, None);
    }
    let dir = root.join(OUTPUT_DIR);
    let saved_rel = if fs::create_dir_all(&dir).is_ok() {
        let name = format!("cmd-{seq}.{ext}");
        let path = dir.join(&name);
        File::create(&path)
            .and_then(|mut f| f.write_all(&captured.bytes))
            .ok()
            .map(|()| format!("{OUTPUT_DIR}/{name}"))
    } else {
        None
    };
    (preview, true, saved_rel)
}

fn resolve_workdir(root: &Path, sub: Option<&Path>) -> Result<PathBuf, ToolError> {
    let Some(sub) = sub else {
        return Ok(root.to_path_buf());
    };
    if sub.is_absolute()
        || sub
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(ToolError::Denied);
    }
    let target = root.join(sub).canonicalize().map_err(|_| ToolError::Io)?;
    if !target.starts_with(root) || !target.is_dir() {
        return Err(ToolError::Denied);
    }
    Ok(target)
}

fn process_group_alive(group: Pid) -> bool {
    if test_kill_process_group(group) == Err(rustix::io::Errno::SRCH) {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let target_pgid = group.as_raw_nonzero().get();
        let Ok(entries) = fs::read_dir("/proc") else {
            return true;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let Some(state) = fields.next() else {
                continue;
            };
            let _ppid = fields.next();
            let Some(pgid) = fields.next().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            if pgid == target_pgid && !matches!(state, "Z" | "X" | "x") {
                return true;
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}
