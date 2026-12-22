//! Unix 可信脚本执行边界，不是未知代码沙箱。宿主保证解释器与脚本不可被任务改写。
use super::ToolError;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::{OwnedSemaphorePermit, oneshot},
    time::{sleep, timeout},
};

pub struct Script {
    pub interpreter: PathBuf,
    pub path: PathBuf,
    pub timeout: Duration,
}

// 预留 JSON 转义空间，达到上限后只排空，不缓存剩余内容。
async fn drain(mut pipe: impl AsyncRead + Unpin) -> std::io::Result<(String, bool)> {
    const KEEP: usize = 640;
    let mut preview = Vec::with_capacity(KEEP);
    let mut truncated = false;
    let mut buf = [0u8; 4096];
    loop {
        let n = pipe.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let keep = n.min(KEEP - preview.len());
        preview.extend_from_slice(&buf[..keep]);
        truncated |= keep < n;
    }
    Ok((String::from_utf8_lossy(&preview).into_owned(), truncated))
}

impl Script {
    pub(super) async fn run(
        &self,
        root: &Path,
        input: &str,
        permit: Option<OwnedSemaphorePermit>,
    ) -> Result<Value, ToolError> {
        let mut child = Command::new(&self.interpreter)
            .arg(&self.path)
            .arg(input)
            .current_dir(root)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| ToolError::Dependency)?;
        let group = child
            .id()
            .and_then(|id| Pid::from_raw(id as i32))
            .ok_or(ToolError::Io)?;
        let stdout = child.stdout.take().expect("已配置 stdout 管道");
        let stderr = child.stderr.take().expect("已配置 stderr 管道");
        let limit = self.timeout;
        // 调用方 future 被丢弃时关闭发送端，监督任务仍负责回收并持有许可。
        let (_guard, cancel) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let result=tokio::select! {
                _=cancel=> Err(ToolError::ProcessFailed),
                _=sleep(limit)=> Err(ToolError::Timeout),
                outcome=async {tokio::try_join!(child.wait(),drain(stdout),drain(stderr))} => match outcome {
                    Ok((status,(out,a),(err,b))) if status.success()=>Ok(json!({"stdout":out,"stderr":err,"truncated":a||b,"saved":false})),
                    _=>Err(ToolError::ProcessFailed),
                }
            };
            if test_kill_process_group(group).is_ok() {
                let _=kill_process_group(group,Signal::TERM);
                sleep(Duration::from_millis(50)).await;
                let _=kill_process_group(group,Signal::KILL);
            }
            let reaped=matches!(timeout(Duration::from_secs(1),child.wait()).await,Ok(Ok(_)));
            if !reaped || test_kill_process_group(group)!=Err(rustix::io::Errno::SRCH) {
                if let Some(slot)=permit {slot.forget();}
                return Err(ToolError::CleanupPending);
            }
            result
        }).await.map_err(|_|ToolError::ProcessFailed)?
    }
}
