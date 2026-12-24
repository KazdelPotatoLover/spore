//! 任务内接力。事实仍保留在原生工具轮次里；摘要只记已注册的名称和计数。
use super::Agent;
use crate::tool::{ToolError, ToolSpec};
use std::{collections::BTreeMap, num::NonZeroUsize};

#[derive(Default)]
pub(super) struct Progress {
    wave_size: Option<NonZeroUsize>,
    wave: usize,
    tools: BTreeMap<&'static str, (usize, usize)>,
    pub(super) truncations: usize,
    exec_timeouts: usize,
    denials: usize,
}

impl Agent<'_> {
    /// None 只采集摘要，交给外部调度器安排下一波。指定波长时在原任务内接力，
    /// 共用请求、时限和判重计数，并为最终回答留出最后一次请求。
    pub fn track_progress(&mut self, wave_size: Option<NonZeroUsize>) {
        self.progress = Some(Box::new(Progress {
            wave_size,
            ..Default::default()
        }));
    }

    pub fn progress_summary(&self) -> Option<String> {
        self.progress.as_ref().map(|p| p.summary())
    }

    pub(super) fn record_tools(&mut self, definitions: &[ToolSpec]) {
        let Some(progress) = &mut self.progress else {
            return;
        };
        for pair in &self.latest.exchanges {
            let name = pair.call.registered_name(definitions);
            let counts = progress.tools.entry(name).or_default();
            match &pair.result.outcome {
                Ok(_) => counts.0 += 1,
                Err(e) => {
                    counts.1 += 1;
                    progress.exec_timeouts +=
                        usize::from(name == "exec" && *e == ToolError::Timeout);
                    progress.denials += usize::from(*e == ToolError::Denied);
                }
            }
        }
    }
}

pub(super) struct Handoff {
    pub feedback: String,
    pub final_only: bool,
}

impl Progress {
    pub(super) fn reserves_answer(&self) -> bool {
        self.wave_size.is_some()
    }

    fn summary(&self) -> String {
        let tools = if self.tools.is_empty() {
            "无".to_owned()
        } else {
            self.tools
                .iter()
                .map(|(name, (ok, err))| {
                    if *err > 0 {
                        format!("{name}:{ok}成功/{err}失败")
                    } else {
                        format!("{name}:{ok}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut summary = format!("工具统计=[{tools}]");
        for (label, count) in [
            ("输出截断", self.truncations),
            ("命令超时", self.exec_timeouts),
            ("工具被拒", self.denials),
        ] {
            if count > 0 {
                summary.push_str(&format!("；{label}{count}次"));
            }
        }
        summary
    }

    // 在完整批次之间换波，不重建会话、不回放工具。网关重试也占总额度。
    pub(super) fn handoff(
        &mut self,
        calls: usize,
        limit: usize,
        previous: Option<&str>,
    ) -> Option<Handoff> {
        let wave = calls / self.wave_size?.get();
        let remaining = limit - calls;
        let final_only = remaining == 1;
        if calls == 0 || (!final_only && wave <= self.wave) {
            return None;
        }
        self.wave = wave;
        let instruction = if final_only {
            "这是最后一次请求。直接根据已有证据回答，说明未核实之处，不再调用工具。"
        } else {
            "沿用已核实的证据，优先补齐缺口；若上一步没有新信息，换一种方法，不要重复相同调用。"
        };
        let mut feedback = format!(
            "[任务接力] 已请求 {calls} 次，剩余 {remaining} 次。{}。",
            self.summary()
        );
        if let Some(note) = previous {
            feedback.push_str(note);
        }
        feedback.push_str(instruction);
        Some(Handoff {
            feedback,
            final_only,
        })
    }
}
